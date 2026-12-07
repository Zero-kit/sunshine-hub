use super::{IDENTITY, IO_TIMEOUT, WATCH, WebStreamConfig, gateway_unavailable};
use crate::{
    access::SessionLease,
    api::{ApiError, ApiResult},
    config,
    discovery::{PublicHost, valid_id},
    pairing::Pairing,
    stream_pages::StreamPages,
    web_stream::LaunchOptions,
    wire,
};
use anyhow::{Result, ensure};
use axum::{extract::Request, response::Response};
use futures_util::{StreamExt, stream};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, StatusCode, body::Incoming, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::RwLock,
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

pub struct Gateway {
    config: WebStreamConfig,
    paired: RwLock<BTreeMap<String, u32>>,
    path: PathBuf,
}

impl Gateway {
    pub fn load(config: WebStreamConfig, path: PathBuf) -> Result<Self> {
        let paired: BTreeMap<String, u32> = config::read_private_json(&path)?.unwrap_or_default();
        ensure!(
            paired.keys().all(|id| valid_id(id)),
            "网页串流配对文件包含无效的主机 ID"
        );
        Ok(Self {
            config,
            paired: RwLock::new(paired),
            path,
        })
    }

    fn gateway_id(&self, host: &str) -> Option<u32> {
        self.paired
            .read()
            .unwrap()
            .get(host)
            .or_else(|| self.config.hosts.get(host))
            .copied()
    }

    pub fn available(&self, host: &str) -> bool {
        self.gateway_id(host).is_some()
    }

    pub fn host_id(&self, gateway_id: u32) -> Option<String> {
        let paired = self.paired.read().unwrap();
        paired
            .iter()
            .find(|(_, id)| **id == gateway_id)
            .or_else(|| {
                self.config
                    .hosts
                    .iter()
                    .find(|(host, id)| **id == gateway_id && !paired.contains_key(*host))
            })
            .map(|(host, _)| host.clone())
    }

    pub async fn desktop(
        &self,
        host: &PublicHost,
        options: LaunchOptions,
        pages: &StreamPages,
    ) -> ApiResult<Response> {
        let id = self
            .gateway_id(&host.id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "这台主机尚未启用网页串流"))?;
        self.config.desktop(host, id, options, pages).await
    }

    pub async fn apps(&self, host: &PublicHost) -> ApiResult<Value> {
        let id = self
            .gateway_id(&host.id)
            .ok_or_else(|| ApiError::conflict("请先为这台主机启用网页串流"))?;
        self.config.apps(host, id).await
    }

    pub async fn proxy(
        &self,
        request: Request,
        lease: Option<SessionLease>,
    ) -> ApiResult<Response> {
        self.config.proxy(request, lease).await
    }

    pub async fn pair_host(&self, pairing: &Pairing, host: &PublicHost) -> ApiResult<()> {
        if !host.online {
            return Err(ApiError::conflict("Sunshine 主机已离线"));
        }
        // Check management access before asking the gateway to start a pairing request.
        let original = pairing.pending(host).await?;
        let detail = self.find_or_add(host).await?;
        let id = gateway_host_id(&detail).ok_or_else(gateway_unavailable)?;
        if detail["paired"] != "Paired" {
            self.approve_gateway_pin(pairing, host, id, &original)
                .await?;
        }
        let mut paired = self.paired.read().unwrap().clone();
        paired.retain(|other, gateway_id| other == &host.id || *gateway_id != id);
        paired.insert(host.id.clone(), id);
        self.save(paired).await
    }

    pub async fn forget(&self, id: &str) -> ApiResult<()> {
        let mut paired = self.paired.read().unwrap().clone();
        if paired.remove(id).is_none() {
            return Ok(());
        }
        self.save(paired).await
    }

    async fn save(&self, paired: BTreeMap<String, u32>) -> ApiResult<()> {
        let paired = config::persist(self.path.clone(), paired)
            .await
            .map_err(ApiError::internal)?;
        *self.paired.write().unwrap() = paired;
        Ok(())
    }

    async fn find_or_add(&self, host: &PublicHost) -> ApiResult<Value> {
        let mut list = self.open(Method::GET, "hosts", None).await?;
        let first = timeout(IO_TIMEOUT, list.read())
            .await
            .map_err(|_| gateway_unavailable())??;
        let ids = first["hosts"].as_array().ok_or_else(gateway_unavailable)?;
        let preferred = self.gateway_id(&host.id);
        let mut ids: Vec<_> = ids.iter().filter_map(gateway_host_id).collect();
        ids.sort_by_key(|id| Some(*id) != preferred);
        let mut candidates = stream::iter(ids)
            .map(|id| async move {
                self.config
                    .get_json(&format!("{WATCH}/api/host?host_id={id}"))
                    .await
            })
            .buffer_unordered(8);
        let mut unpaired = None;
        while let Some(row) = candidates.next().await {
            if let Ok(row) = row {
                let detail = &row["host"];
                if same_host(detail, host) {
                    if detail["paired"] == "Paired" {
                        return Ok(detail.clone());
                    }
                    unpaired = Some(detail.clone());
                }
            }
        }
        if let Some(detail) = unpaired {
            return Ok(detail);
        }
        let path = format!("{WATCH}/api/host");
        let body = json!({"address": host.ip.to_string(), "http_port": host.http_port});
        let request = self.request(Method::POST, &path, Some(body))?;
        let (status, bytes) =
            wire::exchange(self.config.connect().await?, request, IO_TIMEOUT, 65_536)
                .await
                .map_err(|_| gateway_unavailable())?;
        if status != StatusCode::OK {
            return Err(ApiError::upstream("网页串流网关无法添加这台 Sunshine 主机"));
        }
        let added: Value = serde_json::from_slice(&bytes).map_err(|_| gateway_unavailable())?;
        let detail = &added["host"];
        if !same_host(detail, host) {
            return Err(ApiError::conflict("网关识别到的主机与当前 Sunshine 不一致"));
        }
        Ok(detail.clone())
    }

    async fn approve_gateway_pin(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        id: u32,
        original: &Value,
    ) -> ApiResult<()> {
        let device = self.config.pair_device_name.as_deref().unwrap_or("roth");
        let original: HashSet<_> = pending_rows(original)
            .filter_map(|row| row["id"].as_str())
            .collect();
        let mut events = self
            .open(Method::POST, "pair", Some(json!({"host_id": id})))
            .await?;
        let first = timeout(IO_TIMEOUT, events.read())
            .await
            .map_err(|_| gateway_unavailable())??;
        let pin = first["Pin"]
            .as_str()
            .filter(|pin| pin.len() == 4 && pin.bytes().all(|digit| digit.is_ascii_digit()))
            .ok_or_else(|| ApiError::upstream("网页串流网关未返回有效的 PIN"))?;

        let approve = async {
            loop {
                let pending = pairing.pending(host).await?;
                let mut matches = pending_rows(&pending)
                    .filter(|row| row["name"] == device)
                    .filter_map(|row| row["id"].as_str())
                    .filter(|id| !original.contains(id));
                if let Some(request_id) = matches.next() {
                    if matches.next().is_some() {
                        return Err(ApiError::conflict("出现多个串流网关配对请求，请稍后重试"));
                    }
                    return pairing
                        .submit(
                            host,
                            json!({
                                "pairing_id": request_id, "pin": pin, "name": "Hub 网页串流"
                            }),
                        )
                        .await
                        .map(|_| ());
                }
                sleep(Duration::from_millis(250)).await;
            }
        };
        timeout(Duration::from_secs(12), approve)
            .await
            .map_err(|_| {
                ApiError::upstream("Sunshine 未收到网关配对请求，请检查网关配对设备名称后重试")
            })??;

        let result = timeout(IO_TIMEOUT, events.read())
            .await
            .map_err(|_| gateway_unavailable())??;
        if result["Paired"]["paired"] != "Paired" || !same_host(&result["Paired"], host) {
            return Err(ApiError::conflict("网页串流网关配对未完成，请重试"));
        }
        Ok(())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> ApiResult<hyper::Request<wire::RequestBody>> {
        wire::request(self.config.address(), path)
            .method(method)
            .header(&self.config.auth_header, IDENTITY)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Full::default, |value| Full::new(value.to_string().into())))
            .map_err(ApiError::internal)
    }

    async fn open(&self, method: Method, api: &str, body: Option<Value>) -> ApiResult<Events> {
        let request = self.request(method, &format!("{WATCH}/api/{api}"), body)?;
        timeout(IO_TIMEOUT, async {
            let (mut sender, driver) = http1::handshake(TokioIo::new(self.config.connect().await?))
                .await
                .map_err(|_| gateway_unavailable())?;
            let mut connection = JoinSet::new();
            connection.spawn(driver);
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| gateway_unavailable())?;
            if response.status() != StatusCode::OK {
                return Err(ApiError::upstream(
                    "网页串流网关拒绝请求，请检查网关账号和权限",
                ));
            }
            Ok(Events {
                body: Limited::new(response.into_body(), 262_144),
                buffer: Vec::new(),
                _connection: connection,
            })
        })
        .await
        .map_err(|_| gateway_unavailable())?
    }
}

struct Events {
    body: Limited<Incoming>,
    buffer: Vec<u8>,
    _connection: JoinSet<Result<(), hyper::Error>>,
}

impl Events {
    async fn read(&mut self) -> ApiResult<Value> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<_> = self.buffer.drain(..=end).collect();
                return serde_json::from_slice(&line).map_err(|_| gateway_unavailable());
            }
            let frame = self
                .body
                .frame()
                .await
                .ok_or_else(gateway_unavailable)?
                .map_err(|_| gateway_unavailable())?;
            if let Ok(data) = frame.into_data() {
                self.buffer.extend_from_slice(&data);
            }
        }
    }
}

fn same_host(detail: &Value, host: &PublicHost) -> bool {
    detail["unique_id"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(&host.id))
}

fn gateway_host_id(detail: &Value) -> Option<u32> {
    detail["host_id"].as_u64().and_then(|id| id.try_into().ok())
}

fn pending_rows(data: &Value) -> impl Iterator<Item = &Value> {
    data["pairings"].as_array().into_iter().flatten()
}
