use crate::{
    api::{ApiError, ApiResult},
    config::{self, Config},
    discovery::{PublicHost, valid_id},
    wire,
};
use anyhow::{Result, ensure};
use http_body_util::Full;
use hyper::{Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    net::SocketAddrV4,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpStream,
    time::{error::Elapsed, timeout},
};
use tokio_rustls::client::TlsStream;

const MANAGEMENT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct Credentials {
    username: String,
    password: String,
    certificate_sha256: Option<String>,
}

impl Credentials {
    fn parse(username: &str, password: &str, fingerprint: Option<&str>) -> ApiResult<Self> {
        if !config::valid_username(username) || username.chars().count() > 128 {
            return Err(ApiError::bad("请输入有效的 Sunshine 用户名"));
        }
        if !(1..=1024).contains(&password.chars().count()) || !config::valid_secret_chars(password)
        {
            return Err(ApiError::bad("请输入有效的 Sunshine 密码"));
        }
        let certificate_sha256 =
            fingerprint.map(|pin| pin.trim().replace(':', "").to_ascii_lowercase());
        if certificate_sha256
            .as_ref()
            .is_some_and(|pin| !is_hex(pin, 64))
        {
            return Err(ApiError::bad("Sunshine 主机身份记录无效"));
        }
        Ok(Self {
            username: username.into(),
            password: password.into(),
            certificate_sha256,
        })
    }
}

fn is_hex(s: &str, length: usize) -> bool {
    s.len() == length && s.bytes().all(|c| c.is_ascii_hexdigit())
}

struct Check {
    endpoint: SocketAddrV4,
    time: Instant,
    error: Option<String>,
}

struct SetupCheck {
    endpoint: SocketAddrV4,
    time: Instant,
    status: &'static str,
}

enum InitialStatus {
    Required(String),
    Initialized,
    Unknown,
}

struct State {
    saved: BTreeMap<String, Credentials>,
    targets: BTreeMap<String, Credentials>,
    checks: HashMap<String, Check>,
    setup_checks: HashMap<String, SetupCheck>,
}

pub struct Pairing {
    state: Mutex<State>,
    path: PathBuf,
    setup_lock: tokio::sync::Mutex<()>,
    setup_probes: Arc<tokio::sync::Semaphore>,
}

impl Pairing {
    pub fn load(config: &Config, path: PathBuf) -> Result<Self> {
        let stored: BTreeMap<String, Credentials> =
            config::read_private_json(&path)?.unwrap_or_default();
        let mut saved = BTreeMap::new();
        for (id, entry) in stored {
            ensure!(valid_id(&id), "配对设置文件包含无效的主机 ID");
            let pin = entry
                .certificate_sha256
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Sunshine 主机身份记录无效"))?;
            saved.insert(
                id,
                Credentials::parse(&entry.username, &entry.password, Some(pin))?,
            );
        }
        let mut targets = saved.clone();
        for (id, entry) in &config.sunshine {
            if !saved.contains_key(id) {
                ensure!(valid_id(id), "Sunshine 配对配置需要有效的主机 ID");
                let password = env::var(&entry.password_env).unwrap_or_default();
                let target = Credentials::parse(
                    &entry.username,
                    &password,
                    Some(&entry.certificate_sha256),
                )?;
                targets.insert(id.clone(), target);
            }
        }
        Ok(Self {
            state: Mutex::new(State {
                saved,
                targets,
                checks: HashMap::new(),
                setup_checks: HashMap::new(),
            }),
            path,
            setup_lock: tokio::sync::Mutex::new(()),
            setup_probes: Arc::new(tokio::sync::Semaphore::new(8)),
        })
    }

    fn target(&self, host: &PublicHost) -> Option<Credentials> {
        self.state.lock().unwrap().targets.get(&host.id).cloned()
    }

    pub async fn forget(
        self: &Arc<Self>,
        id: String,
        configured: Option<config::SunshineConfig>,
    ) -> ApiResult<()> {
        let pairing = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = pairing.state.lock().unwrap();
            if state.saved.contains_key(&id) {
                let fallback = configured
                    .map(|entry| {
                        let password = env::var(entry.password_env).unwrap_or_default();
                        Credentials::parse(
                            &entry.username,
                            &password,
                            Some(&entry.certificate_sha256),
                        )
                        .map_err(|_| ApiError::conflict("请先修正 hub.json 中这台主机的配对设置"))
                    })
                    .transpose()?;
                let mut next = state.saved.clone();
                next.remove(&id);
                config::write_json(&pairing.path, &next).map_err(ApiError::internal)?;
                state.saved = next;
                if let Some(fallback) = fallback {
                    state.targets.insert(id.clone(), fallback);
                } else {
                    state.targets.remove(&id);
                }
            }
            state.checks.remove(&id);
            state.setup_checks.remove(&id);
            Ok(())
        })
        .await
        .map_err(ApiError::internal)?
    }

    pub async fn metadata(&self, host: &PublicHost, editable: bool) -> Value {
        let target = self.target(host);
        let mut result = json!({"configured": target.is_some(), "editable": editable});
        if editable {
            if let Some(target) = target {
                result["username"] = json!(target.username);
            } else if host.online {
                if let Ok(InitialStatus::Required(pin)) = self.setup_identity(host).await {
                    result["initial_setup"] = json!(pin);
                }
            }
        }
        result
    }

    pub fn host_record(self: &Arc<Self>, host: PublicHost) -> Value {
        let mut state = self.state.lock().unwrap();
        let mut result = serde_json::to_value(&host).expect("public host is serializable");
        let configured = state.targets.contains_key(&host.id);
        result["pairing_configured"] = json!(configured);
        if host.online && !configured {
            let target_address = endpoint(&host);
            let cached = state
                .setup_checks
                .get(&host.id)
                .filter(|check| check.endpoint == target_address)
                .map(|check| (check.status, check.time.elapsed()));
            if let Some((status, _)) = cached {
                result["setup_status"] = json!(status);
            }
            let refresh = cached.is_none_or(|(_, age)| age >= Duration::from_secs(45));
            let permit = refresh
                .then(|| self.setup_probes.clone().try_acquire_owned().ok())
                .flatten();
            if let Some(permit) = permit {
                let current = cached.map_or("checking", |(status, _)| status);
                state.setup_checks.insert(
                    host.id.clone(),
                    SetupCheck {
                        endpoint: target_address,
                        time: Instant::now(),
                        status: current,
                    },
                );
                let pairing = self.clone();
                let probe_host = host.id.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let status = match Self::probe_setup(target_address).await {
                        Ok(InitialStatus::Required(_)) => "required",
                        Ok(InitialStatus::Initialized) => "initialized",
                        _ => "unknown",
                    };
                    let mut state = pairing.state.lock().unwrap();
                    if let Some(check) = state
                        .setup_checks
                        .get_mut(&probe_host)
                        .filter(|check| check.endpoint == target_address)
                    {
                        check.time = Instant::now();
                        check.status = status;
                    }
                });
                result["setup_status"] = json!(current);
            }
        }
        if let Some(check) = state.checks.get(&host.id).filter(|check| {
            host.online
                && check.endpoint == endpoint(&host)
                && check.time.elapsed() <= Duration::from_secs(900)
        }) {
            result["pairing_check"] = json!({"ok": check.error.is_none(), "error": check.error});
        }
        result
    }

    fn record(&self, host: &PublicHost, target: &Credentials, error: Option<String>) {
        let mut state = self.state.lock().unwrap();
        if state.targets.get(&host.id) == Some(target) {
            state.checks.insert(
                host.id.clone(),
                Check {
                    endpoint: endpoint(host),
                    time: Instant::now(),
                    error,
                },
            );
        }
    }

    pub async fn configure(
        self: &Arc<Self>,
        host: PublicHost,
        body: Value,
        save: bool,
    ) -> ApiResult<Value> {
        let existing = self.target(&host);
        let rebind = body
            .get("rebind")
            .map_or(Some(false), Value::as_bool)
            .ok_or_else(|| ApiError::bad("主机确认选项无效"))?;
        let password = body.get("password").map_or(Some(""), Value::as_str);
        if rebind && (existing.is_none() || password == Some("")) {
            return Err(ApiError::bad("重新确认主机时，请输入 Sunshine 管理密码"));
        }
        let password = match (password, &existing) {
            (Some(""), Some(target)) => &target.password,
            (Some(password), _) => password,
            (None, _) => "",
        };
        let fingerprint = existing
            .as_ref()
            .filter(|_| !rebind)
            .and_then(|target| target.certificate_sha256.as_deref());
        let username = body["username"].as_str().unwrap_or_default();
        let mut candidate = Credentials::parse(username, password, fingerprint)?;
        let (_, received) = self.read_pending(&host, Some(&candidate)).await?;
        if !save {
            return Ok(json!({"ok": true, "configured": existing.is_some()}));
        }
        candidate.certificate_sha256 = Some(received);
        self.save(host, existing, candidate).await
    }

    pub async fn initialize(self: &Arc<Self>, host: PublicHost, body: Value) -> ApiResult<Value> {
        let pin = body["initial_setup"]
            .as_str()
            .filter(|pin| is_hex(pin, 64))
            .ok_or_else(|| ApiError::bad("请重新打开设置确认要初始化的 Sunshine 主机"))?;
        let username = body["username"].as_str().unwrap_or_default();
        let password = body["password"].as_str().unwrap_or_default();
        let candidate = Credentials::parse(username, password, Some(pin))?;
        if body["confirm_password"].as_str() != Some(password) {
            return Err(ApiError::bad("两次输入的 Sunshine 密码不一致"));
        }

        let _guard = self.setup_lock.lock().await;
        if self.target(&host).is_some() {
            return Err(already_initialized());
        }
        let InitialStatus::Required(confirmed) = self.setup_identity(&host).await? else {
            return Err(already_initialized());
        };
        check_identity(pin, &confirmed)?;
        let address = endpoint(&host);
        let (stream, received) = connect_management(address, false).await?;
        check_identity(pin, &received)?;
        let payload = json!({
            "newUsername": candidate.username,
            "newPassword": candidate.password,
            "confirmNewPassword": candidate.password,
        });
        let request = wire::request(address, "/api/password")
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(
                serde_json::to_vec(&payload)
                    .map_err(ApiError::internal)?
                    .into(),
            ))
            .map_err(ApiError::internal)?;
        let (status, response) =
            wire::exchange(stream, request, MANAGEMENT_TIMEOUT, wire::MAX_RESPONSE)
                .await
                .map_err(|_| {
                    ApiError::upstream(
                        "Sunshine 设置结果未知。请重新打开设置，查看是否已创建账号。",
                    )
                    .with_code("sunshine_setup_retry")
                })?;
        if matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::TEMPORARY_REDIRECT
        ) {
            return Err(already_initialized());
        }
        if status != StatusCode::OK
            || serde_json::from_slice::<Value>(&response)
                .ok()
                .and_then(|result| result["status"].as_bool())
                != Some(true)
        {
            return Err(ApiError::upstream(
                "Sunshine 未确认创建账号，请检查管理接口的访问权限及主机状态",
            ));
        }
        if self.read_pending(&host, Some(&candidate)).await.is_err() {
            return Err(ApiError::upstream(
                "Sunshine 账号已创建，但配对接口验证失败。请用刚创建的账号重新测试连接。",
            )
            .with_code("sunshine_initialized"));
        }
        self.save(host, None, candidate)
            .await
            .map_err(|error| error.with_code("sunshine_initialized"))
    }

    async fn setup_identity(&self, host: &PublicHost) -> ApiResult<InitialStatus> {
        if !host.online {
            return Err(ApiError::conflict("Hub 尚未确认这台主机在线"));
        }
        Self::probe_setup(endpoint(host)).await
    }

    async fn probe_setup(address: SocketAddrV4) -> ApiResult<InitialStatus> {
        let (stream, received) = connect_management(address, false).await?;
        let request = wire::request(address, "/api/pin")
            .body(Full::default())
            .map_err(ApiError::internal)?;
        let (status, headers, _) =
            wire::exchange_with_headers(stream, request, MANAGEMENT_TIMEOUT, wire::MAX_RESPONSE)
                .await
                .map_err(|_| ApiError::upstream("无法确认 Sunshine 的首次设置状态"))?;
        Ok(match status {
            StatusCode::TEMPORARY_REDIRECT
                if headers
                    .get(header::LOCATION)
                    .is_some_and(|location| location == "/welcome") =>
            {
                InitialStatus::Required(received)
            }
            StatusCode::UNAUTHORIZED => InitialStatus::Initialized,
            _ => InitialStatus::Unknown,
        })
    }

    async fn save(
        self: &Arc<Self>,
        host: PublicHost,
        existing: Option<Credentials>,
        candidate: Credentials,
    ) -> ApiResult<Value> {
        let pairing = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = pairing.state.lock().unwrap();
            if state.targets.get(&host.id) != existing.as_ref() {
                return Err(ApiError::conflict("配对设置已更新，请重新打开设置"));
            }
            let mut saved = state.saved.clone();
            saved.insert(host.id.clone(), candidate.clone());
            config::write_json(&pairing.path, &saved).map_err(|error| {
                eprintln!("无法写入配对设置：{error}");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "配对设置无法保存，请检查 Hub 数据目录权限",
                )
            })?;
            state.saved = saved;
            state.targets.insert(host.id.clone(), candidate);
            state.checks.insert(
                host.id.clone(),
                Check {
                    endpoint: endpoint(&host),
                    time: Instant::now(),
                    error: None,
                },
            );
            Ok(json!({"ok": true, "configured": true}))
        })
        .await
        .map_err(ApiError::internal)?
    }

    async fn read_pending(
        &self,
        host: &PublicHost,
        target: Option<&Credentials>,
    ) -> ApiResult<(Vec<Value>, String)> {
        let result = match self.call(host, target, None).await {
            Ok((mut response, received)) => match response["pairings"].take() {
                Value::Array(rows) => Ok((rows, received)),
                _ => Err(ApiError::upstream(
                    "这台 Sunshine 未返回待配对请求列表，请检查版本",
                )),
            },
            Err(error) => Err(error),
        };
        if let Some(target) = target.filter(|_| host.online) {
            self.record(host, target, result.as_ref().err().map(ToString::to_string));
        }
        result
    }

    pub async fn pending(&self, host: &PublicHost) -> ApiResult<Value> {
        let (rows, _) = self.read_pending(host, self.target(host).as_ref()).await?;
        let pairings: Vec<_> = rows
            .into_iter()
            .filter_map(|row| {
                let id = row["id"].as_str().filter(|value| is_hex(value, 32))?;
                let name = row
                    .get("name")
                    .filter(|v| match v {
                        Value::Null | Value::Bool(false) => false,
                        Value::String(s) => !s.is_empty(),
                        Value::Number(n) => n.as_f64() != Some(0.0),
                        Value::Array(a) => !a.is_empty(),
                        Value::Object(o) => !o.is_empty(),
                        _ => true,
                    })
                    .map(display_value)
                    .unwrap_or_else(|| "Moonlight".into());
                let address = row.get("address").map(display_value).unwrap_or_default();
                Some(json!({"id": id, "name": name, "address": address}))
            })
            .collect();
        Ok(json!({"pairings": pairings}))
    }

    pub async fn submit(&self, host: &PublicHost, body: Value) -> ApiResult<Value> {
        let id = body["pairing_id"]
            .as_str()
            .filter(|value| is_hex(value, 32))
            .ok_or_else(|| ApiError::bad("请选择有效的待配对请求"))?;
        let pin = body["pin"]
            .as_str()
            .filter(|value| value.len() == 4 && value.bytes().all(|c| c.is_ascii_digit()))
            .ok_or_else(|| ApiError::bad("请输入四位数字 PIN"))?;
        let name = body["name"]
            .as_str()
            .map(str::trim)
            .filter(|value| (1..=128).contains(&value.len()))
            .ok_or_else(|| ApiError::bad("请输入设备名称，最多 128 字节"))?;
        let payload = json!({"pairing_id": id, "pin": pin, "name": name});
        let (result, _) = self
            .call(host, self.target(host).as_ref(), Some(payload))
            .await?;
        match result["status"].as_bool() {
            Some(true) => Ok(json!({"status": true})),
            Some(false) => Err(ApiError::conflict(
                "配对失败，请核对 PIN，或在 Moonlight 中重新发起配对",
            )),
            None => Err(ApiError::upstream("Sunshine 未返回配对结果")),
        }
    }

    async fn call(
        &self,
        host: &PublicHost,
        target: Option<&Credentials>,
        payload: Option<Value>,
    ) -> ApiResult<(Value, String)> {
        let target =
            target.ok_or_else(|| ApiError::conflict("这台主机尚未配置 Sunshine 管理凭据"))?;
        let method = if payload.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let (status, bytes, received) = self
            .request_authenticated(host, Some(target), method, "/api/pin", payload)
            .await?;
        match status {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => {
                return Err(ApiError::upstream("Sunshine 管理账号或密码验证失败"));
            }
            StatusCode::FORBIDDEN => {
                return Err(ApiError::upstream(
                    "Sunshine 拒绝 Hub 访问，请检查 Web UI 来源设置",
                ));
            }
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                return Err(ApiError::upstream(
                    "这台 Sunshine 未提供所需的待配对 API，请检查版本",
                ));
            }
            _ => {
                return Err(ApiError::upstream(format!(
                    "Sunshine 返回 HTTP {}，请刷新待配对请求",
                    status.as_u16()
                )));
            }
        }
        let response: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError::upstream("连接 Sunshine 配对接口失败"))?;
        if !response.is_object() {
            return Err(ApiError::upstream("Sunshine 返回了无法识别的配对结果"));
        }
        Ok((response, received))
    }

    pub async fn management_call(
        &self,
        host: &PublicHost,
        method: Method,
        path: &str,
        payload: Option<Value>,
    ) -> ApiResult<Value> {
        let bytes = self
            .management_response(host, method, path, payload)
            .await?;
        if path == "/api/restart" && bytes.is_empty() {
            return Ok(json!({"status": true}));
        }
        let result: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError::upstream("Sunshine 返回了无法识别的管理结果"))?;
        if !result.is_object() || result["status"].as_bool() == Some(false) {
            return Err(ApiError::upstream("Sunshine 未完成管理操作"));
        }
        Ok(result)
    }

    pub async fn management_log(&self, host: &PublicHost) -> ApiResult<axum::body::Bytes> {
        self.management_response(host, Method::GET, "/api/logs", None)
            .await
    }

    async fn management_response(
        &self,
        host: &PublicHost,
        method: Method,
        path: &str,
        payload: Option<Value>,
    ) -> ApiResult<axum::body::Bytes> {
        let target = self.target(host);
        let (status, bytes, _) = self
            .request_authenticated(host, target.as_ref(), method, path, payload)
            .await?;
        match status {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => {
                return Err(ApiError::upstream("Sunshine 管理账号或密码验证失败"));
            }
            StatusCode::FORBIDDEN => {
                return Err(ApiError::upstream(
                    "Sunshine 拒绝 Hub 访问，请检查 Web UI 来源设置",
                ));
            }
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                return Err(ApiError::upstream(
                    "这台 Sunshine 未提供所需的管理接口，请检查版本",
                ));
            }
            StatusCode::TEMPORARY_REDIRECT => {
                return Err(ApiError::conflict(
                    "Sunshine 管理状态已变化，请检查主机并重新连接",
                ));
            }
            _ => {
                return Err(ApiError::upstream(format!(
                    "Sunshine 管理接口返回 HTTP {}",
                    status.as_u16()
                )));
            }
        }
        Ok(bytes)
    }

    async fn request_authenticated(
        &self,
        host: &PublicHost,
        target: Option<&Credentials>,
        method: Method,
        path: &str,
        payload: Option<Value>,
    ) -> ApiResult<(StatusCode, axum::body::Bytes, String)> {
        let target = target.ok_or_else(|| ApiError::conflict("请先连接 Sunshine 管理账号"))?;
        if !host.online {
            return Err(ApiError::conflict("Hub 尚未确认这台主机在线"));
        }
        let submitting_pin = path == "/api/pin" && method == Method::POST;
        let address = endpoint(host);
        let (stream, received) = connect_management(address, submitting_pin).await?;
        if let Some(pin) = &target.certificate_sha256 {
            check_identity(pin, &received)?;
        }
        let mut request = wire::request(address, path)
            .method(method)
            .header(
                header::AUTHORIZATION,
                wire::basic_auth(&target.username, &target.password),
            )
            .header(header::ACCEPT, "application/json");
        let body = if let Some(payload) = payload {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Full::new(
                serde_json::to_vec(&payload)
                    .map_err(ApiError::internal)?
                    .into(),
            )
        } else {
            Full::default()
        };
        let request = request.body(body).map_err(ApiError::internal)?;
        let budget = if submitting_pin {
            Duration::from_secs(65)
        } else {
            MANAGEMENT_TIMEOUT
        };
        let limit = match path {
            "/api/pin" => wire::MAX_RESPONSE,
            "/api/logs" => 4 * 1024 * 1024,
            _ => 1_048_576,
        };
        let (status, bytes) = wire::exchange(stream, request, budget, limit)
            .await
            .map_err(|error| {
                if path == "/api/restart" {
                    ApiError::upstream("Sunshine 未返回完整的重启响应，Hub 正在确认连接")
                        .with_code("sunshine_restart_unconfirmed")
                } else if error.is::<Elapsed>() {
                    timeout_error(submitting_pin)
                } else {
                    ApiError::upstream("连接 Sunshine 管理接口失败")
                }
            })?;
        Ok((status, bytes, received))
    }
}

async fn connect_management(
    address: SocketAddrV4,
    posting: bool,
) -> ApiResult<(TlsStream<TcpStream>, String)> {
    timeout(MANAGEMENT_TIMEOUT, wire::connect_tls(address))
        .await
        .map_err(|_| timeout_error(posting))?
        .map_err(|error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::InvalidData)
            {
                ApiError::upstream("Sunshine 管理接口的 HTTPS 握手失败")
            } else {
                ApiError::upstream("连接 Sunshine 配对接口失败")
            }
        })
}

fn check_identity(expected: &str, received: &str) -> ApiResult<()> {
    if bool::from(expected.as_bytes().ct_eq(received.as_bytes())) {
        return Ok(());
    }
    Err(
        ApiError::conflict("Sunshine 主机身份已变更，请在配对设置中重新确认主机")
            .with_code("host_identity_changed"),
    )
}

fn already_initialized() -> ApiError {
    ApiError::conflict("Sunshine 已完成首次设置或当前未提供首次设置接口，请使用已有账号配置配对")
        .with_code("sunshine_initialized")
}

fn display_value(value: &Value) -> String {
    let value = match value {
        Value::String(value) => value.clone(),
        Value::Null => "None".into(),
        Value::Bool(value) => if *value { "True" } else { "False" }.into(),
        _ => value.to_string(),
    };
    value.chars().take(128).collect()
}

fn endpoint(host: &PublicHost) -> SocketAddrV4 {
    SocketAddrV4::new(host.ip, host.web_ui_port)
}

fn timeout_error(posting: bool) -> ApiError {
    let message = if posting {
        "等待 Sunshine 超时，请在 Moonlight 确认配对状态后重试"
    } else {
        "连接 Sunshine 管理接口超时，请检查端口和防火墙"
    };
    ApiError::new(StatusCode::GATEWAY_TIMEOUT, message)
}
