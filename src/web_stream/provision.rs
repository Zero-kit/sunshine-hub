use super::{
    IDENTITY, IO_TIMEOUT, WATCH, WebStreamConfig, gateway_address_changed, gateway_unavailable,
};
use crate::{
    access::SessionLease,
    api::{ApiError, ApiResult},
    config,
    discovery::{PublicHost, valid_id},
    management,
    pairing::Pairing,
    web_stream::{LaunchOptions, StreamApp},
    wire,
};
use anyhow::{Result, ensure};
use axum::{extract::Request, response::Response};
use futures_util::{StreamExt, stream};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, StatusCode, body::Incoming, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

pub struct Gateway {
    config: WebStreamConfig,
    paired: RwLock<BTreeMap<String, GatewayPairing>>,
    path: PathBuf,
    save_lock: tokio::sync::Mutex<()>,
    readiness: tokio::sync::Mutex<Option<(Instant, bool)>>,
    created_at: Instant,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum GatewayPairing {
    Verified { gateway_id: u32, client_id: String },
    Legacy(u32),
}

impl GatewayPairing {
    fn gateway_id(&self) -> u32 {
        match self {
            Self::Verified { gateway_id, .. } | Self::Legacy(gateway_id) => *gateway_id,
        }
    }
}

impl Gateway {
    pub fn load(config: WebStreamConfig, path: PathBuf) -> Result<Self> {
        let paired: BTreeMap<String, GatewayPairing> =
            config::read_private_json(&path)?.unwrap_or_default();
        ensure!(
            paired.keys().all(|id| valid_id(id)),
            "网页串流配对文件包含无效的主机 ID"
        );
        Ok(Self {
            config,
            paired: RwLock::new(paired),
            path,
            save_lock: Default::default(),
            readiness: Default::default(),
            created_at: Instant::now(),
        })
    }

    fn gateway_id(&self, host: &str) -> Option<u32> {
        self.paired
            .read()
            .unwrap()
            .get(host)
            .map(GatewayPairing::gateway_id)
            .or_else(|| self.config.hosts.get(host).copied())
    }

    pub fn available(&self, host: &str) -> bool {
        self.gateway_id(host).is_some()
    }

    pub async fn readiness(&self) -> &'static str {
        let mut cached = self.readiness.lock().await;
        let ready = match *cached {
            Some((at, ready)) if at.elapsed() < Duration::from_secs(3) => ready,
            _ => {
                let ready = timeout(
                    Duration::from_millis(750),
                    self.config.get_json("/watch/api/role"),
                )
                .await
                .is_ok_and(|result| result.is_ok_and(|role| role.is_object()));
                *cached = Some((Instant::now(), ready));
                ready
            }
        };
        if ready {
            "ready"
        } else if self.created_at.elapsed() < Duration::from_secs(5) {
            "starting"
        } else {
            "unavailable"
        }
    }

    pub async fn reap_rtc(&self, stream: u32, leaving: bool) -> bool {
        let budget = Duration::from_secs(2);
        timeout(budget, async {
            let path = format!("{WATCH}/api/host/stream/webrtc/{stream}");
            let request = wire::request(self.config.address(), &path)
                .header(&self.config.auth_header, IDENTITY);
            // A leave event can stop its own gateway transport. A missed heartbeat
            // only permits a liveness check because the browser may still be playing.
            let request = if leaving {
                request.method(Method::DELETE)
            } else {
                request
                    .method(Method::PATCH)
                    .header(header::CONTENT_TYPE, "application/trickle-ice-sdpfrag")
            };
            let request = request.body(Full::default()).map_err(ApiError::internal)?;
            let (status, body) =
                wire::exchange(self.config.connect().await?, request, budget, 1024)
                    .await
                    .map_err(ApiError::internal)?;
            // Acceptance of DELETE does not mean the stream has finished closing.
            Ok::<_, ApiError>(
                status == StatusCode::NOT_FOUND && body.as_ref() == b"stream not found",
            )
        })
        .await
        .is_ok_and(|result| matches!(result, Ok(true)))
    }

    pub fn owns_client(&self, host: &str, client_id: &str) -> bool {
        matches!(self.paired.read().unwrap().get(host),
            Some(GatewayPairing::Verified { client_id: verified, .. }) if verified == client_id)
    }

    pub fn host_id(&self, gateway_id: u32) -> Option<String> {
        let paired = self.paired.read().unwrap();
        paired
            .iter()
            .find(|(_, entry)| entry.gateway_id() == gateway_id)
            .map(|(host, _)| host)
            .or_else(|| {
                self.config
                    .hosts
                    .iter()
                    .find(|(host, id)| **id == gateway_id && !paired.contains_key(*host))
                    .map(|(host, _)| host)
            })
            .cloned()
    }

    pub async fn select_app(
        &self,
        host: &PublicHost,
        options: &LaunchOptions,
    ) -> ApiResult<StreamApp> {
        let id = self.gateway_id(&host.id).ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "这台主机尚未启用网页串流")
                .with_code("gateway_pairing_required")
        })?;
        self.config.select_app(host, id, options).await
    }

    pub async fn apps(&self, host: &PublicHost) -> ApiResult<Value> {
        let id = self.gateway_id(&host.id).ok_or_else(|| {
            ApiError::conflict("这台主机尚未启用网页串流").with_code("gateway_pairing_required")
        })?;
        self.config.apps(host, id).await
    }

    pub async fn proxy(
        &self,
        request: Request,
        lease: Option<SessionLease>,
        transport: Option<Arc<()>>,
    ) -> ApiResult<Response> {
        self.config.proxy(request, lease, transport).await
    }

    pub async fn pair_host(&self, pairing: &Pairing, host: &PublicHost) -> ApiResult<()> {
        if !host.online {
            return Err(ApiError::conflict("Sunshine 主机已离线"));
        }
        // Check management access before asking the gateway to start a pairing request.
        let original = pairing.pending(host).await?;
        let detail = self.find_or_add(host).await?;
        let id = gateway_host_id(&detail).ok_or_else(gateway_unavailable)?;
        let entry = if detail["paired"] == "Paired" {
            self.paired
                .read()
                .unwrap()
                .get(&host.id)
                .filter(|entry| entry.gateway_id() == id)
                .cloned()
                .unwrap_or(GatewayPairing::Legacy(id))
        } else {
            let client_id = self
                .approve_gateway_pin(pairing, host, id, &original)
                .await?;
            client_id.map_or(GatewayPairing::Legacy(id), |client_id| {
                GatewayPairing::Verified {
                    gateway_id: id,
                    client_id,
                }
            })
        };
        let _guard = self.save_lock.lock().await;
        let mut paired = self.paired.read().unwrap().clone();
        paired.retain(|_, entry| entry.gateway_id() != id);
        paired.insert(host.id.clone(), entry);
        self.save(paired).await
    }

    pub async fn forget(&self, id: &str) -> ApiResult<()> {
        let _guard = self.save_lock.lock().await;
        let mut paired = self.paired.read().unwrap().clone();
        if paired.remove(id).is_none() {
            return Ok(());
        }
        self.save(paired).await
    }

    async fn save(&self, paired: BTreeMap<String, GatewayPairing>) -> ApiResult<()> {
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
                if same_host(detail, host) && !gateway_address_changed(detail, host) {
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
        if !same_host(detail, host) || gateway_address_changed(detail, host) {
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
    ) -> ApiResult<Option<String>> {
        let device = self.config.pair_device_name.as_deref().unwrap_or("roth");
        let mut identity = [0; 8];
        getrandom::fill(&mut identity).map_err(ApiError::internal)?;
        let client_name = format!("Hub 网页串流 ({})", hex::encode(identity));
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
                                "pairing_id": request_id, "pin": pin, "name": client_name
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
        // The name ties the new Sunshine UUID to the PIN request we approved.
        // A gateway can still stream if its Sunshine version does not expose the UUID.
        let Ok(clients) = management::paired_clients(pairing, host).await else {
            return Ok(None);
        };
        let mut matching = clients
            .into_iter()
            .filter(|client| client.name.as_deref() == Some(&client_name));
        let found = matching
            .next()
            .and_then(|client| client.uuid.filter(|id| !id.is_empty()));
        Ok(found.filter(|_| matching.next().is_none()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_gateway_ids_are_compatible_without_granting_unverified_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("web-stream-hosts.json");
        config::write_json(
            &path,
            &json!({
                "existing-host": 1,
                "new-host": {"gateway_id": 2, "client_id": "sunshine-client-id"}
            }),
        )
        .unwrap();
        let gateway = Gateway::load(
            WebStreamConfig {
                port: 8790,
                auth_header: format!("X-Hub-Stream-{}", "a".repeat(48)),
                hosts: BTreeMap::from([("configured-host".into(), 3)]),
                pair_device_name: None,
            },
            path,
        )
        .unwrap();

        assert_eq!(gateway.host_id(1).as_deref(), Some("existing-host"));
        assert!(gateway.available("existing-host"));
        assert!(!gateway.owns_client("existing-host", "sunshine-client-id"));
        assert!(gateway.owns_client("new-host", "sunshine-client-id"));
        assert!(!gateway.owns_client("new-host", "other-client-id"));
        assert_eq!(gateway.host_id(3).as_deref(), Some("configured-host"));
        assert!(!gateway.owns_client("configured-host", "sunshine-client-id"));
    }
}
