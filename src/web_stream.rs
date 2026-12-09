use crate::{
    access::SessionLease,
    api::{ApiError, ApiResult, same_hub_origin},
    discovery::{PublicHost, valid_id},
    management::{StreamLogEvent, stream_log_event},
    pairing::Pairing,
    stream_pages::StreamPages,
    wire,
};
use anyhow::{Result, ensure};
use axum::{body::Body, extract::Request, response::Response};
use http_body_util::Full;
use hyper::{Method, StatusCode, client::conn::http1, header, upgrade};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{io, net::TcpStream, time::timeout};

mod managed;
mod provision;
pub use managed::ManagedGateway;
pub use provision::Gateway;

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const IDENTITY: &str = "Hub-Web";
const WATCH: &str = "/watch";

pub fn query_value<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query?
        .split('&')
        .filter_map(|part| part.split_once('='))
        .find_map(|(name, value)| (name == key).then_some(value))
}

pub struct Resolution(u16, u16);

impl Resolution {
    fn parse(value: &str) -> Option<Self> {
        let (width, height) = value.split_once('x')?;
        let width: u16 = width.parse().ok()?;
        let height: u16 = height.parse().ok()?;
        ((320..=8192).contains(&width)
            && (320..=8192).contains(&height)
            && width % 2 == 0
            && height % 2 == 0
            && u32::from(width) * u32::from(height) <= 7680 * 4320)
            .then_some(Self(width, height))
    }
}

#[derive(Serialize)]
pub struct DisplaySample {
    width: u16,
    height: u16,
    observed_at: Option<String>,
}

fn last_display_sample(log: &str) -> Option<DisplaySample> {
    log.lines().rev().find_map(parse_display_sample)
}

fn parse_display_sample(line: &str) -> Option<DisplaySample> {
    let (date, rest) = line
        .strip_prefix('[')?
        .split_once("]: Info: Desktop resolution [")?;
    let (size, _) = rest.split_once(']')?;
    let Resolution(width, height) = Resolution::parse(size)?;
    // Sunshine timestamps are in the host's local time.
    let observed_at = date
        .get(..19)
        .filter(|date| {
            date.bytes().enumerate().all(|(index, byte)| match index {
                4 | 7 => byte == b'-',
                10 => byte == b' ',
                13 | 16 => byte == b':',
                _ => byte.is_ascii_digit(),
            })
        })
        .map(str::to_owned);
    Some(DisplaySample {
        width,
        height,
        observed_at,
    })
}

fn display_sample_since(log: &str, checkpoint: &str) -> Option<DisplaySample> {
    use StreamLogEvent::*;
    let mut sole_session = false;
    let mut display = None;
    for line in log.lines().skip_while(|line| *line != checkpoint).skip(1) {
        match stream_log_event(line) {
            Some(SessionStarted(count)) => {
                sole_session = count == Some(1);
                display = None;
            }
            Some(ServerStarted | Disconnected) => {
                sole_session = false;
                display = None;
            }
            _ if sole_session => {
                if let Some(sample) = parse_display_sample(line) {
                    display = Some(sample);
                }
            }
            _ => {}
        }
    }
    display
}

pub async fn capture_size(
    pairing: &Pairing,
    host: &PublicHost,
    checkpoint: &str,
) -> Option<DisplaySample> {
    let log = pairing.management_log(host).await.ok()?;
    let log = std::str::from_utf8(&log).ok()?;
    display_sample_since(log, checkpoint)
}

pub async fn display_sample(pairing: &Pairing, host: &PublicHost) -> ApiResult<DisplaySample> {
    let config = pairing
        .management_call(host, Method::GET, "/api/config", None)
        .await?;
    if host_platform(config["platform"].as_str()) != "windows" {
        return Err(ApiError::conflict("这台主机暂无 Windows 显示记录"));
    }
    let log = pairing.management_log(host).await?;
    last_display_sample(&String::from_utf8_lossy(&log))
        .ok_or_else(|| ApiError::conflict("Sunshine 日志里暂无可用的分辨率记录，请选择分辨率"))
}

pub enum StreamResolution {
    Preset(&'static str),
    Custom(Resolution),
    Detected,
}

pub struct LaunchOptions {
    pub resolution: StreamResolution,
    app: Option<u32>,
    fps: u16,
    bitrate: Option<u32>,
    hdr: bool,
    codec: Option<&'static str>,
    transport: Option<&'static str>,
}

impl LaunchOptions {
    pub fn from_query(query: Option<&str>) -> ApiResult<Self> {
        let app = query_value(query, "app")
            .map(|id| id.parse().map_err(|_| ApiError::bad("串流应用 ID 无效")))
            .transpose()?;
        let fps = query_value(query, "fps")
            .map(|value| {
                value
                    .parse()
                    .ok()
                    .filter(|fps| (1..=240).contains(fps))
                    .ok_or_else(|| ApiError::bad("串流帧率无效"))
            })
            .transpose()?
            .unwrap_or(60);
        let bitrate = query_value(query, "bitrate")
            .map(|value| {
                value
                    .parse()
                    .ok()
                    .filter(|rate| (1..=1_000_000).contains(rate))
                    .ok_or_else(|| ApiError::bad("串流码率无效"))
            })
            .transpose()?;
        let mut transport = match query_value(query, "transport") {
            None => None,
            Some("auto") => Some("auto"),
            Some("webrtc") => Some("webrtc"),
            Some("websocket") => Some("websocket"),
            Some(_) => return Err(ApiError::bad("串流传输方式无效")),
        };
        let codec = match query_value(query, "codec") {
            None => None,
            Some("auto") => Some("auto"),
            Some("h264") => Some("h264"),
            Some("h265") => Some("h265"),
            Some("av1") => Some("av1"),
            Some(_) => return Err(ApiError::bad("串流视频编码无效")),
        };
        let hdr = query_value(query, "hdr") == Some("true");
        if hdr && matches!(codec, Some("h264" | "av1")) {
            return Err(ApiError::bad("请求 HDR 时请选择 H.265 或自动协商"));
        }
        if codec == Some("av1") {
            if transport == Some("websocket") {
                return Err(ApiError::bad("AV1 串流需要 WebRTC"));
            }
            transport = Some("webrtc");
        }
        Ok(Self {
            resolution: StreamResolution::from_query(query)?,
            app,
            fps,
            bitrate,
            hdr,
            codec,
            transport,
        })
    }

    fn player_query(&self) -> String {
        let mut query = format!(
            "{}&fps={}&hdr={}",
            self.resolution.player_query(),
            self.fps,
            self.hdr
        );
        if let Some(bitrate) = self.bitrate {
            query.push_str(&format!("&bitrate={bitrate}"));
        }
        if let Some(transport) = self.transport {
            query.push_str(&format!("&dataTransport={transport}"));
        }
        if let Some(codec) = self.codec {
            query.push_str(&format!("&videoCodec={codec}"));
        }
        query
    }
}

pub struct StreamApp {
    gateway_host: u32,
    pub app_id: u32,
    pub title: String,
}

impl StreamApp {
    pub async fn redirect(
        self,
        host: &PublicHost,
        options: LaunchOptions,
        pages: &StreamPages,
        log_checkpoint: Option<String>,
    ) -> ApiResult<Response> {
        let Self {
            gateway_host,
            app_id,
            ..
        } = self;
        let launch = pages
            .issue(&host.id, app_id, log_checkpoint)
            .await
            .map_err(ApiError::internal)?;
        let url = format!(
            "{WATCH}/stream.html?hostId={gateway_host}&appId={app_id}&{}&language=zh-CN&hubLaunch={launch}",
            options.player_query()
        );
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, url)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::empty())
            .map_err(ApiError::internal)
    }
}

impl StreamResolution {
    pub fn from_query(query: Option<&str>) -> ApiResult<Self> {
        let value = query_value(query, "resolution");
        let resolution = match value {
            None | Some("1080p") => Self::Preset("1080p"),
            Some("720p") => Self::Preset("720p"),
            Some("1440p") => Self::Preset("1440p"),
            Some("4k") => Self::Preset("4k"),
            Some("detected") => Self::Detected,
            Some(value) => Self::Custom(
                Resolution::parse(value)
                    .ok_or_else(|| ApiError::bad("分辨率须填入有效的偶数宽高，例如 2560x1600"))?,
            ),
        };
        Ok(resolution)
    }

    pub fn detected(sample: DisplaySample) -> Self {
        Self::Custom(Resolution(sample.width, sample.height))
    }

    fn player_query(&self) -> String {
        match self {
            Self::Preset(preset) => format!("videoSize={preset}"),
            Self::Custom(Resolution(width, height)) => {
                format!(
                    "videoSize=custom&videoSizeCustom.width={width}&videoSizeCustom.height={height}"
                )
            }
            Self::Detected => unreachable!("display sample must be resolved before launching"),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct WebStreamConfig {
    pub port: u16,
    pub auth_header: String,
    #[serde(default)]
    pub hosts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_device_name: Option<String>,
}

impl WebStreamConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.port != 0, "Web 串流网关端口无效");
        let suffix = self.auth_header.strip_prefix("X-Hub-Stream-");
        ensure!(
            suffix.is_some_and(
                |secret| secret.len() == 48 && secret.bytes().all(|c| c.is_ascii_hexdigit())
            ),
            "Web 串流网关认证头无效"
        );
        ensure!(
            self.hosts.keys().all(|id| valid_id(id)),
            "Web 串流主机 ID 无效"
        );
        ensure!(
            self.pair_device_name.as_deref().is_none_or(|name| {
                !name.trim().is_empty()
                    && name.len() <= 128
                    && name.chars().all(|ch| !ch.is_control())
            }),
            "Web 串流配对设备名称无效"
        );
        Ok(())
    }

    fn address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port)
    }

    async fn select_app(
        &self,
        host: &PublicHost,
        gateway_host: u32,
        options: &LaunchOptions,
    ) -> ApiResult<StreamApp> {
        let apps = self.apps(host, gateway_host).await?;
        let app = apps["apps"]
            .as_array()
            .and_then(|apps| {
                apps.iter().find(|app| match options.app {
                    Some(id) => app["app_id"].as_u64() == Some(u64::from(id)),
                    None => is_desktop(app),
                })
            })
            .ok_or_else(|| {
                ApiError::conflict(if options.app.is_some() {
                    "Sunshine 应用列表中找不到所选应用。"
                } else {
                    "Sunshine 应用列表中找不到 Desktop。"
                })
                .with_code("stream_app_not_found")
            })?;
        let app_id = app["app_id"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .ok_or_else(gateway_unavailable)?;
        let title = app["title"]
            .as_str()
            .ok_or_else(gateway_unavailable)?
            .to_owned();
        Ok(StreamApp {
            gateway_host,
            app_id,
            title,
        })
    }

    async fn apps(&self, host: &PublicHost, gateway_host: u32) -> ApiResult<Value> {
        if !host.online {
            return Err(ApiError::conflict("Sunshine 主机已离线").with_code("sunshine_offline"));
        }
        let info = self
            .get_json(&format!("{WATCH}/api/host?host_id={gateway_host}"))
            .await?;
        if gateway_address_changed(&info["host"], host) {
            return Err(
                ApiError::conflict("Sunshine 地址已变化，请修复网页串流配对")
                    .with_code("gateway_address_changed"),
            );
        }
        if !info["host"]["unique_id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(&host.id))
        {
            return Err(ApiError::conflict("网关识别到的主机与当前 Sunshine 不一致")
                .with_code("gateway_host_unavailable"));
        }
        if info["host"]["paired"].as_str() != Some("Paired") {
            return Err(ApiError::conflict("网页串流需要重新与 Sunshine 配对")
                .with_code("gateway_host_unavailable"));
        }

        let data = self
            .get_json(&format!("{WATCH}/api/apps?host_id={gateway_host}"))
            .await?;
        let rows = data["apps"].as_array().ok_or_else(gateway_unavailable)?;
        let apps: Vec<_> = rows
            .iter()
            .filter_map(|app| {
                let id = u32::try_from(app["app_id"].as_u64()?).ok()?;
                let title = app["title"].as_str()?;
                Some(json!({"app_id": id, "title": title}))
            })
            .collect();
        Ok(json!({"apps": apps}))
    }

    async fn connect(&self) -> ApiResult<TcpStream> {
        timeout(Duration::from_secs(2), TcpStream::connect(self.address()))
            .await
            .map_err(|_| gateway_unavailable())?
            .map_err(|_| gateway_unavailable())
    }

    async fn get_json(&self, path: &str) -> ApiResult<Value> {
        let request = wire::request(self.address(), path)
            .header(&self.auth_header, IDENTITY)
            .body(Full::default())
            .map_err(ApiError::internal)?;
        let (status, bytes) = wire::exchange(self.connect().await?, request, IO_TIMEOUT, 262_144)
            .await
            .map_err(|_| gateway_unavailable())?;
        if status == StatusCode::CONFLICT
            && serde_json::from_slice::<Value>(&bytes)
                .is_ok_and(|error| error["code"] == "gateway_pairing_required")
        {
            return Err(
                ApiError::conflict("Sunshine 拒绝了网页串流的配对证书，请重新配对")
                    .with_code("gateway_pairing_required"),
            );
        }
        if status == StatusCode::NOT_FOUND && bytes.as_ref() == b"host not found" {
            return Err(
                ApiError::conflict("找不到这台主机的网页串流配对，请重新配对")
                    .with_code("gateway_host_unavailable"),
            );
        }
        if status != StatusCode::OK {
            return Err(ApiError::upstream("串流网关无法读取 Sunshine 主机或应用")
                .with_code("gateway_unavailable"));
        }
        serde_json::from_slice(&bytes).map_err(|_| gateway_unavailable())
    }

    async fn proxy(
        &self,
        mut request: Request,
        lease: Option<SessionLease>,
        transport: Option<std::sync::Arc<()>>,
    ) -> ApiResult<Response> {
        let path = request.uri().path();
        let method = request.method().clone();
        let web_socket = path == "/watch/api/host/stream/web_socket";
        let transport_entry =
            web_socket || (path == "/watch/api/host/stream/webrtc" && method == Method::POST);
        if !allowed(&method, path) {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "网页串流资源不存在"));
        }
        if web_socket
            && !request
                .headers()
                .get(header::UPGRADE)
                .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
        {
            return Err(ApiError::bad("网页串流需要 WebSocket 升级"));
        }
        let uri = request
            .uri()
            .path_and_query()
            .expect("web player URI has a path")
            .clone();
        let upgrading = web_socket.then(|| upgrade::on(&mut request));
        let mut target = hyper::Request::builder()
            .method(method)
            // hubPage is local to Hub. Both transport entry points are queryless upstream.
            .uri(if transport_entry {
                uri.path()
            } else {
                uri.as_str()
            })
            .header(header::HOST, self.address().to_string())
            .header(&self.auth_header, IDENTITY);
        for name in [header::ACCEPT, header::CONTENT_TYPE, header::IF_MATCH] {
            if let Some(value) = request.headers().get(&name) {
                target = target.header(name, value);
            }
        }
        if web_socket {
            target = target
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, "websocket");
            for name in [
                header::SEC_WEBSOCKET_KEY,
                header::SEC_WEBSOCKET_VERSION,
                header::SEC_WEBSOCKET_PROTOCOL,
            ] {
                if let Some(value) = request.headers().get(&name) {
                    target = target.header(name, value);
                }
            }
        }
        let outgoing = target
            .body(request.into_body())
            .map_err(ApiError::internal)?;
        let (mut sender, driver) = http1::handshake(TokioIo::new(self.connect().await?))
            .await
            .map_err(|_| gateway_unavailable())?;
        tokio::spawn(driver.with_upgrades());
        let mut upstream = timeout(IO_TIMEOUT, sender.send_request(outgoing))
            .await
            .map_err(|_| gateway_unavailable())?
            .map_err(|_| gateway_unavailable())?;

        let status = upstream.status();
        if status == StatusCode::SWITCHING_PROTOCOLS {
            let client = upgrading.ok_or_else(gateway_unavailable)?;
            let server = upgrade::on(&mut upstream);
            tokio::spawn(async move {
                let _transport = transport;
                if let Ok((client, server)) = tokio::try_join!(client, server) {
                    let (mut client_read, mut client_write) = io::split(TokioIo::new(client));
                    let (mut server_read, mut server_write) = io::split(TokioIo::new(server));
                    // Either peer ending the WebSocket ends the relay. The gateway
                    // may still be driving its native stream to finish disconnecting.
                    let lease_end = async {
                        match lease {
                            Some(lease) => lease.end().await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        _ = io::copy(&mut client_read, &mut server_write) => {}
                        _ = io::copy(&mut server_read, &mut client_write) => {}
                        _ = lease_end => {}
                    }
                }
            });
        }

        let mut response = Response::builder().status(status)
            .header(header::CACHE_CONTROL, "no-store")
            .header("Referrer-Policy", "no-referrer")
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy",
                "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'");
        for name in [
            header::CONTENT_TYPE,
            header::ETAG,
            header::LOCATION,
            header::LINK,
            header::ALLOW,
        ] {
            if let Some(value) = upstream.headers().get(&name) {
                response = response.header(name, value);
            }
        }
        if status == StatusCode::SWITCHING_PROTOCOLS {
            for name in [
                header::UPGRADE,
                header::CONNECTION,
                header::SEC_WEBSOCKET_ACCEPT,
                header::SEC_WEBSOCKET_PROTOCOL,
            ] {
                if let Some(value) = upstream.headers().get(&name) {
                    response = response.header(name, value);
                }
            }
        }
        response
            .body(Body::new(upstream.into_body()))
            .map_err(ApiError::internal)
    }
}

pub fn player_page(page: Option<&str>) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=UTF-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("Referrer-Policy", "no-referrer")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy",
            "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'")
        .body(Body::from(
            include_str!("../static/player.html").replacen("__HUB_STREAM_PAGE__", page.unwrap_or_default(), 1),
        ))
        .expect("fixed player response headers")
}

pub fn host_platform(value: Option<&str>) -> &'static str {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "windows" | "win32" | "win64" => "windows",
        "macos" | "mac" | "darwin" | "osx" => "macos",
        "linux" => "linux",
        _ => "unknown",
    }
}

pub fn browser_origin_ok(
    headers: &hyper::HeaderMap,
    authority: &str,
    method: &Method,
    upgrade: bool,
) -> bool {
    // Browser signaling and WebSocket requests must originate from the Hub page.
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site != "same-origin" && site != "none")
    {
        return false;
    }
    match headers.get(header::ORIGIN) {
        Some(origin) => origin
            .to_str()
            .is_ok_and(|origin| same_hub_origin(origin, authority)),
        None => !upgrade && (method == Method::GET || method == Method::HEAD),
    }
}

fn allowed(method: &Method, path: &str) -> bool {
    let Some(relative) = path.strip_prefix("/watch/") else {
        return false;
    };
    if relative.starts_with("api/host/stream/webrtc/") {
        let id = relative.trim_start_matches("api/host/stream/webrtc/");
        return !id.is_empty()
            && id.len() <= 96
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
            && matches!(
                *method,
                Method::GET | Method::PATCH | Method::DELETE | Method::OPTIONS
            );
    }
    if relative == "api/host/stream/webrtc" {
        return matches!(*method, Method::POST | Method::OPTIONS);
    }
    if matches!(
        relative,
        "api/authenticate" | "api/role" | "api/host/stream/web_socket"
    ) {
        return method == Method::GET;
    }
    // Release assets are flat files. Restrict types and ignore encoded or nested paths.
    matches!(*method, Method::GET | Method::HEAD)
        && relative
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && (relative == "stream.html"
            || relative.rsplit_once('.').is_some_and(|(_, ext)| {
                matches!(ext, "js" | "css" | "wasm" | "svg" | "png" | "woff2")
            }))
}

fn gateway_unavailable() -> ApiError {
    ApiError::upstream("无法连接本机 Web 串流网关，请确认 Moonlight Web 正在运行")
        .with_code("gateway_unavailable")
}

fn gateway_address_changed(detail: &Value, host: &PublicHost) -> bool {
    detail["address"]
        .as_str()
        .and_then(|address| {
            address
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .is_some_and(|address| address.to_canonical() != host.ip.to_canonical())
        || detail["http_port"]
            .as_u64()
            .is_some_and(|port| port != u64::from(host.http_port))
}

fn is_desktop(app: &Value) -> bool {
    app["title"]
        .as_str()
        .is_some_and(|title| title.eq_ignore_ascii_case("Desktop"))
}

#[cfg(test)]
mod tests {
    use super::{
        LaunchOptions, StreamResolution, allowed, browser_origin_ok, display_sample_since,
        last_display_sample,
    };
    use hyper::{HeaderMap, Method};

    #[test]
    fn exposes_player_and_signaling_without_gateway_administration() {
        assert!(allowed(&Method::GET, "/watch/stream.html"));
        assert!(allowed(&Method::GET, "/watch/common.js"));
        assert!(allowed(&Method::POST, "/watch/api/host/stream/webrtc"));
        assert!(allowed(
            &Method::PATCH,
            "/watch/api/host/stream/webrtc/stream-123"
        ));
        assert!(!allowed(&Method::POST, "/watch/api/host"));
        assert!(!allowed(&Method::GET, "/watch/admin.html"));
        assert!(!allowed(&Method::GET, "/watch/../stream.html"));
        assert!(!allowed(&Method::GET, "/watch/%2e%2e/config.js"));
    }

    #[test]
    fn websocket_and_mutations_require_hub_origin() {
        let mut headers = HeaderMap::new();
        assert!(!browser_origin_ok(
            &headers,
            "localhost:8788",
            &Method::POST,
            false
        ));
        headers.insert("Origin", "http://localhost:8788".parse().unwrap());
        assert!(browser_origin_ok(
            &headers,
            "localhost:8788",
            &Method::GET,
            true
        ));
        headers.insert("Sec-Fetch-Site", "cross-site".parse().unwrap());
        assert!(!browser_origin_ok(
            &headers,
            "localhost:8788",
            &Method::GET,
            true
        ));
    }

    #[test]
    fn preserves_default_and_passes_presets_and_custom_sizes_to_player() {
        assert_eq!(
            StreamResolution::from_query(None).unwrap().player_query(),
            "videoSize=1080p"
        );
        assert_eq!(
            StreamResolution::from_query(Some("resolution=1440p"))
                .unwrap()
                .player_query(),
            "videoSize=1440p"
        );
        assert_eq!(
            StreamResolution::from_query(Some("resolution=2560x1600"))
                .unwrap()
                .player_query(),
            "videoSize=custom&videoSizeCustom.width=2560&videoSizeCustom.height=1600"
        );
        for value in [
            "resolution=auto",
            "resolution=1921x1080",
            "resolution=8192x8192",
        ] {
            assert!(StreamResolution::from_query(Some(value)).is_err());
        }
    }

    #[test]
    fn forwards_the_selected_video_codec_independently_of_transport() {
        let options = LaunchOptions::from_query(Some("transport=webrtc&codec=h265")).unwrap();
        assert_eq!(
            options.player_query(),
            "videoSize=1080p&fps=60&hdr=false&dataTransport=webrtc&videoCodec=h265"
        );
        assert!(
            !LaunchOptions::from_query(None)
                .unwrap()
                .player_query()
                .contains("videoCodec=")
        );
        assert!(LaunchOptions::from_query(Some("codec=unknown")).is_err());
    }

    #[test]
    fn av1_launch_uses_webrtc_and_requires_sdr() {
        let options = LaunchOptions::from_query(Some("codec=av1")).unwrap();
        assert_eq!(
            options.player_query(),
            "videoSize=1080p&fps=60&hdr=false&dataTransport=webrtc&videoCodec=av1"
        );
        assert!(LaunchOptions::from_query(Some("codec=av1&transport=websocket")).is_err());
        assert!(LaunchOptions::from_query(Some("codec=av1&hdr=true")).is_err());
        assert!(LaunchOptions::from_query(Some("codec=auto&hdr=true")).is_ok());
    }

    #[test]
    fn extracts_only_the_latest_usable_display_record() {
        let log = concat!(
            "[2026-12-07 11:00:00.123]: Info: Desktop resolution [1920x1080]\n",
            "[2026-12-07 12:43:07.456]: Info: Desktop resolution [2560x1600]\n",
            "[2026-12-07 12:43:08.000]: Info: Desktop resolution [0x0]\n",
        );
        let sample = last_display_sample(log).unwrap();
        assert_eq!(sample.observed_at.as_deref(), Some("2026-12-07 12:43:07"));
        assert_eq!(
            StreamResolution::detected(sample).player_query(),
            "videoSize=custom&videoSizeCustom.width=2560&videoSizeCustom.height=1600"
        );
        assert!(last_display_sample("Video Encoder resolution [2560x1600]").is_none());
    }

    #[test]
    fn uses_capture_from_the_current_solo_stream() {
        let checkpoint = "[2026-12-08 18:37:56.123]: Info: CLIENT DISCONNECTED";
        let log = format!(
            "[2026-12-08 18:37:54.693]: Info: Desktop resolution [1920x1080]\n{checkpoint}\n\
             [2026-12-08 18:37:57.000]: Info: New streaming session started [active sessions: 1]\n\
             [2026-12-08 18:37:58.000]: Info: Desktop resolution [2560x1600]\n"
        );
        let capture = display_sample_since(&log, checkpoint).unwrap();
        assert_eq!((capture.width, capture.height), (2560, 1600));
        assert!(display_sample_since(&log, "missing checkpoint").is_none());
        assert!(
            display_sample_since(&log.replace("sessions: 1", "sessions: 2"), checkpoint).is_none()
        );
        let stopped = format!("{log}[2026-12-08 18:38:00.000]: Info: CLIENT DISCONNECTED\n");
        assert!(display_sample_since(&stopped, checkpoint).is_none());
    }
}
