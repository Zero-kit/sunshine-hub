mod hosts;
mod sunshine;
mod watch;

use crate::{
    access::{self, Access, AccountUpdate, SignIn},
    automatic_mouse::AutomaticMouse,
    config::{self, Settings},
    discovery::Discovery,
    pairing::Pairing,
    stream_pages::StreamPages,
    web_stream,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use hyper::{HeaderMap, Method, StatusCode, header};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use sunshine::RestartStatus;
use tokio::{sync::Mutex, time::timeout};

const HTML: &str = "text/html; charset=UTF-8";
const CSS: &str = "text/css; charset=UTF-8";
const JS: &str = "text/javascript; charset=UTF-8";
const JSON: &str = "application/json; charset=UTF-8";

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    code: Option<&'static str>,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            code: None,
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    pub fn internal(error: impl fmt::Display) -> Self {
        eprintln!("处理 Hub 请求失败：{error}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Hub 处理请求失败，请查看服务日志",
        )
    }

    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"error": self.message});
        if let Some(code) = self.code {
            body["code"] = json!(code);
        }
        json_response(self.status, body)
    }
}

pub struct App {
    settings: Settings,
    gateway: Option<web_stream::Gateway>,
    gateway_requested: bool,
    discovery: Mutex<Option<Arc<Discovery>>>,
    pairing: Arc<Pairing>,
    host_locks: std::sync::Mutex<HashMap<String, Weak<Mutex<()>>>>,
    discovery_settings_lock: Mutex<()>,
    stream_pages: StreamPages,
    restarts: Mutex<HashMap<String, (RestartStatus, Instant)>>,
    automatic_mouse: AutomaticMouse,
    access: Option<Access>,
    tls: bool,
}

impl App {
    fn host_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.host_locks.lock().unwrap();
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() != 0);
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub fn router(
        settings: Settings,
        tls: bool,
        managed_gateway: Option<web_stream::WebStreamConfig>,
    ) -> anyhow::Result<Router> {
        let access = settings.authorization()?;
        let gateway_requested = settings.config.web_stream.is_some()
            || std::env::var_os("HUB_WEB_STREAM_BIN").is_some_and(|path| !path.is_empty());
        let gateway = settings
            .config
            .web_stream
            .clone()
            .or(managed_gateway)
            .map(|config| web_stream::Gateway::load(config, settings.web_stream_file()))
            .transpose()?;
        let pairing = Arc::new(Pairing::load(&settings.config, settings.pairing_file())?);
        let automatic_mouse = AutomaticMouse::load(settings.automatic_mouse_file())?;
        let stream_pages = if gateway.is_some() {
            StreamPages::load(settings.stream_pages_file())
        } else {
            StreamPages::default()
        };
        let discovery = if settings.first_run {
            None
        } else {
            let discovery = Arc::new(Discovery::load(&settings.config, settings.hosts_file())?);
            discovery.start();
            Some(discovery)
        };
        let app = Arc::new(Self {
            settings,
            gateway,
            gateway_requested,
            discovery: Mutex::new(discovery),
            pairing,
            host_locks: Default::default(),
            discovery_settings_lock: Mutex::new(()),
            stream_pages,
            restarts: Mutex::default(),
            automatic_mouse,
            access,
            tls,
        });
        if app.gateway.is_some() {
            app.start_stream_cleanup();
        }
        Ok(Router::new().fallback(handle).with_state(app))
    }
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    route(app, request)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn route(app: Arc<App>, request: Request) -> ApiResult<Response> {
    let player_request = request.uri().path().starts_with("/watch/");
    let mutate = match *request.method() {
        Method::GET => false,
        Method::POST => true,
        _ if player_request => true,
        _ => {
            return Err(ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "请求方法无效",
            ));
        }
    };
    let path = percent_decode_str(request.uri().path())
        .decode_utf8()
        .map_err(|_| ApiError::bad("请求包含无效的文字"))?;
    if !mutate && path == "/healthz" {
        return Ok(ok(json!({"status": "ok"})));
    }
    let headers = request.headers();
    let authority = header_value(headers, "host").unwrap_or_default();
    let loopback_host = authority
        .parse::<hyper::http::uri::Authority>()
        .is_ok_and(|authority| {
            let host = authority.host();
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.to_canonical().is_loopback())
        });
    if app.access.is_none() && !loopback_host {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "本地模式仅接受 localhost 或回环地址",
        ));
    }
    let peer = request
        .extensions()
        .get::<SocketAddr>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |peer| peer.ip());
    let loopback_peer = peer.to_canonical().is_loopback();
    let https = app.tls
        || (loopback_peer
            && app.settings.config.trust_loopback_proxy
            && header_value(headers, "x-forwarded-proto") == Some("https"));

    if !mutate && path == "/style.css" {
        return Ok(asset(CSS, include_str!("../static/style.css")));
    }
    if !mutate && path == "/components.css" {
        return Ok(asset(CSS, include_str!("../static/components.css")));
    }
    if !mutate && path == "/hub-logo.png" {
        return Ok(response(
            StatusCode::OK,
            "image/png",
            Body::from(include_bytes!("../static/hub-logo.png").as_slice()),
        ));
    }
    if !mutate && path == "/favicon.ico" {
        return redirect("/hub-logo.png");
    }
    if !mutate && path == "/login.js" {
        return Ok(asset(JS, include_str!("../static/login.js")));
    }
    if let Some(access) = app.access.as_ref().filter(|access| access.pending()) {
        return match (mutate, path.as_ref()) {
            (false, "/") => Ok(asset(HTML, include_str!("../static/setup.html"))),
            (false, "/setup.js") => Ok(asset(JS, include_str!("../static/setup.js"))),
            (false, "/login") => redirect("/"),
            (_, "/api/account/setup") => {
                check_api_request(headers, authority)?;
                if !mutate {
                    return Ok(ok(json!({"code_required": false})));
                }
                let headers = headers.clone();
                let authority = authority.to_owned();
                let body = json_body(request).await?;
                let username = account_username(&body)?;
                let password = new_password(&body)?;
                let result = tokio::task::block_in_place(|| {
                    if !access.initialize(username.to_owned(), password)? {
                        return Ok(None);
                    }
                    access
                        .sign_in(
                            &crate::wire::basic_auth(username, password),
                            &headers,
                            &authority,
                            peer,
                        )
                        .map(Some)
                })
                .map_err(ApiError::internal)?;
                match result {
                    Some(SignIn::Accepted(token)) => cookie_response(Some(&token), https),
                    _ => Err(ApiError::conflict("Hub 账号已初始化，请重新打开登录页")),
                }
            }
            _ => Err(ApiError::conflict("请先创建 Hub 登录账号")),
        };
    }
    if !mutate && path == "/api/account/setup" {
        return Err(ApiError::conflict("Hub 账号已初始化"));
    }
    if !mutate && path == "/login" {
        return if app.access.is_some() {
            Ok(asset(HTML, include_str!("../static/login.html")))
        } else {
            redirect("/")
        };
    }
    if mutate && path == "/api/login" {
        check_api_request(headers, authority)?;
        let access = app.access.as_ref().ok_or_else(missing)?;
        let headers = headers.clone();
        let authority = authority.to_owned();
        let body = json_body(request).await?;
        let username = body["username"].as_str().unwrap_or_default();
        let password = body["password"].as_str().unwrap_or_default();
        // A colon in the username would change where Basic splits the credentials.
        let credentials = if config::valid_username(username) {
            crate::wire::basic_auth(username, password)
        } else {
            String::new()
        };
        return match tokio::task::block_in_place(|| {
            access.sign_in(&credentials, &headers, &authority, peer)
        })
        .map_err(ApiError::internal)?
        {
            SignIn::Accepted(token) => cookie_response(Some(&token), https),
            SignIn::Invalid => Err(ApiError::new(StatusCode::UNAUTHORIZED, "账号或密码不正确")),
            SignIn::Limited => {
                let mut response = json_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    json!({"error": "尝试次数过多，请稍后重试"}),
                );
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, header::HeaderValue::from_static("60"));
                Ok(response)
            }
        };
    }
    let mut lease = None;
    let mut mode = "local";
    if let Some(access) = &app.access {
        let authorization = headers.get(header::AUTHORIZATION);
        lease = access.session(headers, authority);
        if lease.is_some() {
            mode = "web";
        } else if authorization.is_some_and(|value| {
            tokio::task::block_in_place(|| access.accepts_basic(value.as_bytes(), peer))
        }) {
            mode = "basic";
        } else {
            let navigation = !mutate
                && authorization.is_none()
                && (header_value(headers, "sec-fetch-mode") == Some("navigate")
                    || header_value(headers, "accept")
                        .is_some_and(|value| value.contains("text/html")));
            if navigation && path == "/" {
                return redirect("/login");
            }
            if navigation && (path == "/watch/stream.html" || path.starts_with("/watch/desktop/")) {
                let next = request
                    .uri()
                    .path_and_query()
                    .map_or("/", |value| value.as_str());
                return redirect(&format!(
                    "/login?next={}",
                    utf8_percent_encode(next, NON_ALPHANUMERIC)
                ));
            }
            let mut response =
                json_response(StatusCode::UNAUTHORIZED, json!({"error":"请登录 Hub"}));
            if authorization.is_some() || !headers.contains_key("sec-fetch-mode") {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    header::HeaderValue::from_static(
                        "Basic realm=\"Moonlight Hub\", charset=\"UTF-8\"",
                    ),
                );
            }
            return Ok(response);
        }
    }
    let stream_leave = mutate && path == "/api/stream-pages/leave";
    // sendBeacon cannot add the custom API header. This one route also accepts
    // a same-origin browser POST with the unpredictable page ID in its body.
    let browser_leave = stream_leave && {
        let origin = header_value(headers, "origin");
        let from_hub = origin.is_some_and(|origin| same_hub_origin(origin, authority));
        match header_value(headers, "sec-fetch-site") {
            Some("same-origin") => matches!(origin, None | Some("null")) || from_hub,
            None => from_hub,
            _ => false,
        }
    };
    if path.starts_with("/api/") && !browser_leave {
        check_api_request(headers, authority)?;
    }
    if !mutate && path == "/api/session" {
        return Ok(ok(json!({"mode": mode})));
    }
    if mutate && path == "/api/logout" {
        let access = app.access.as_ref().ok_or_else(missing)?;
        access.sign_out(headers, authority);
        return cookie_response(None, https);
    }
    if !mutate && path == "/api/account" {
        let username = app
            .access
            .as_ref()
            .and_then(Access::username)
            .ok_or_else(missing)?;
        return Ok(ok(json!({"username": username})));
    }
    if mutate && (path == "/api/account/password" || path == "/api/account") {
        let access = app.access.as_ref().ok_or_else(missing)?;
        let password_only = path == "/api/account/password";
        let body = json_body(request).await?;
        let current = body["current_password"]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 4096)
            .ok_or_else(|| ApiError::bad("请输入当前密码"))?;
        let username = if password_only {
            None
        } else {
            Some(account_username(&body)?)
        };
        let no_password_change = ["password", "confirm_password"]
            .into_iter()
            .all(|key| body.get(key).is_none_or(|value| value.as_str() == Some("")));
        let password = if !password_only && no_password_change {
            None
        } else {
            Some(new_password(&body)?)
        };
        return match tokio::task::block_in_place(|| {
            access.change_account(current, username, password, peer)
        })
        .map_err(ApiError::internal)?
        {
            AccountUpdate::Invalid => Err(ApiError::bad("当前密码不正确，或尝试次数过多")),
            AccountUpdate::Unchanged => Ok(ok(json!({"ok": true, "changed": false}))),
            AccountUpdate::Updated => cookie_response(None, https),
        };
    }

    let discovery = app.discovery.lock().await.clone();
    if mutate
        && matches!(
            path.as_ref(),
            "/api/stream-pages/touch" | "/api/stream-pages/leave"
        )
    {
        discovery.as_ref().ok_or_else(missing)?;
        return watch::stream_page(&app, request, stream_leave).await;
    }
    if player_request {
        let path = path.into_owned();
        return watch::route(app, discovery.ok_or_else(missing)?, request, &path, lease).await;
    }
    if path == "/api/setup" {
        return hosts::setup(app, request, discovery.is_some()).await;
    }
    let Some(discovery) = discovery else {
        return match (mutate, path.as_ref()) {
            (false, "/") => Ok(asset(HTML, include_str!("../static/setup.html"))),
            (false, "/setup.js") => Ok(asset(JS, include_str!("../static/setup.js"))),
            (true, "/style.css") => Err(missing()),
            _ => Err(ApiError::conflict("请先完成 Hub 首次设置")),
        };
    };
    if !mutate {
        match path.as_ref() {
            "/" => return Ok(asset(HTML, include_str!("../static/index.html"))),
            "/app.js" => return Ok(asset(JS, include_str!("../static/app.js"))),
            "/dropdown.js" => return Ok(asset(JS, include_str!("../static/dropdown.js"))),
            "/setup.js" => return Ok(asset(JS, include_str!("../static/setup.js"))),
            "/panel/shared.js" => return Ok(asset(JS, include_str!("../static/panel/shared.js"))),
            "/panel/host-state.js" => {
                return Ok(asset(JS, include_str!("../static/panel/host-state.js")));
            }
            "/panel/discovery.js" => {
                return Ok(asset(JS, include_str!("../static/panel/discovery.js")));
            }
            "/panel/pairing.js" => {
                return Ok(asset(JS, include_str!("../static/panel/pairing.js")));
            }
            "/panel/sunshine.js" => {
                return Ok(asset(JS, include_str!("../static/panel/sunshine.js")));
            }
            _ => {}
        }
    }
    let path = path.into_owned();
    hosts::route(app, discovery, request, &path).await
}

fn account_username(body: &Value) -> ApiResult<&str> {
    let username = body["username"].as_str().unwrap_or_default().trim();
    if username.chars().count() > 128 || !config::valid_username(username) {
        return Err(ApiError::bad("请输入有效的登录账号，最多 128 字符"));
    }
    Ok(username)
}

fn new_password(body: &Value) -> ApiResult<&str> {
    let password = body["password"]
        .as_str()
        .filter(|value| {
            (8..=256).contains(&value.chars().count()) && config::valid_secret_chars(value)
        })
        .ok_or_else(|| ApiError::bad("密码需要 8–256 个字符，且不能包含控制字符"))?;
    if body["confirm_password"].as_str() != Some(password) {
        return Err(ApiError::bad("两次输入的密码不一致"));
    }
    Ok(password)
}

fn missing() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "页面或接口不存在")
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

pub(crate) fn same_hub_origin(origin: &str, authority: &str) -> bool {
    origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        == Some(authority)
}

fn check_api_request(headers: &HeaderMap, authority: &str) -> ApiResult<()> {
    let origin_ok = headers.get(header::ORIGIN).is_none_or(|origin| {
        origin.is_empty()
            || origin
                .to_str()
                .is_ok_and(|origin| same_hub_origin(origin, authority))
    });
    if header_value(headers, "x-hub-request") != Some("1")
        || header_value(headers, "sec-fetch-site") == Some("cross-site")
        || !origin_ok
    {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "请求须来自 Hub 页面"));
    }
    Ok(())
}

fn redirect(location: &str) -> ApiResult<Response> {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, location)
        .header(header::CACHE_CONTROL, "no-store")
        .header("Referrer-Policy", "no-referrer")
        .body(Body::empty())
        .map_err(ApiError::internal)
}

fn cookie_response(token: Option<&str>, secure: bool) -> ApiResult<Response> {
    let mut response = ok(json!({"status": "ok"}));
    response.headers_mut().insert(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&access::cookie(token, secure))
            .map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn json_body(request: Request) -> ApiResult<Value> {
    let kind = header_value(request.headers(), "content-type")
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim();
    if !kind.eq_ignore_ascii_case("application/json") {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "请求须为 JSON",
        ));
    }
    let invalid = || ApiError::bad("请求内容无效");
    if !header_value(request.headers(), "content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|len| (1..=8192).contains(&len))
    {
        return Err(invalid());
    }
    let bytes = timeout(Duration::from_secs(8), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(invalid)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !value.is_object() {
        return Err(invalid());
    }
    Ok(value)
}

fn ok(value: Value) -> Response {
    json_response(StatusCode::OK, value)
}

fn asset(kind: &'static str, content: &'static str) -> Response {
    response(StatusCode::OK, kind, Body::from(content))
}

fn json_response(status: StatusCode, value: Value) -> Response {
    response(status, JSON, Body::from(value.to_string()))
}

fn response(status: StatusCode, kind: &'static str, body: Body) -> Response {
    Response::builder().status(status)
        .header(header::CONTENT_TYPE, kind)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header("Content-Security-Policy",
            "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'")
        .body(body).expect("response headers are valid")
}
