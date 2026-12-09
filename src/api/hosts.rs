use super::{ApiError, ApiResult, App, json_body, json_response, missing, ok, sunshine};
use crate::{
    config,
    discovery::{
        DEFAULT_PORT, Discovery, NetworkSettings, detected_networks, network, scan_interfaces,
        valid_id, valid_networks, valid_port,
    },
};
use axum::{extract::Request, response::Response};
use hyper::{Method, StatusCode};
use ipnet::Ipv4Net;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};

pub(super) async fn setup(
    app: Arc<App>,
    request: Request,
    configured: bool,
) -> ApiResult<Response> {
    let mutate = request.method() == Method::POST;
    if configured {
        return Err(ApiError::conflict("Hub 已完成首次设置，请刷新页面"));
    }
    if mutate {
        let body = json_body(request).await?;
        // Finish the write and publish the discovery instance even if the browser disconnects.
        return tokio::spawn(async move { app.finish_setup(body).await })
            .await
            .map_err(ApiError::internal)?;
    }
    let networks: Vec<_> = detected_networks()
        .into_iter()
        .map(|(network, address)| json!({"network": network.to_string(), "address": address}))
        .collect();
    Ok(ok(json!({"networks": networks})))
}

pub(super) async fn route(
    app: Arc<App>,
    discovery: Arc<Discovery>,
    request: Request,
    path: &str,
) -> ApiResult<Response> {
    let mutate = request.method() == Method::POST;
    match (mutate, path) {
        (false, "/api/discovery") => return Ok(ok(discovery_preferences(&discovery))),
        (true, "/api/discovery") => {
            let body = json_body(request).await?;
            let mdns = body["mdns"]
                .as_bool()
                .ok_or_else(|| ApiError::bad("请选择是否开启 mDNS 自动发现"))?;
            let scan = body["scan"]
                .as_bool()
                .ok_or_else(|| ApiError::bad("请选择是否开启定时扫描"))?;
            let networks = NetworkChanges {
                manual: body.get("networks").map(discovery_networks).transpose()?,
                automatic: automatic_networks(&body)?,
                interface: body.get("scan_interface").map(scan_interface).transpose()?,
            };
            let preferences =
                tokio::spawn(
                    async move { app.change_discovery(discovery, mdns, scan, networks).await },
                )
                .await
                .map_err(ApiError::internal)??;
            return Ok(ok(preferences));
        }
        (false, "/api/hosts") => {
            let gateway_status = match &app.gateway {
                Some(gateway) => gateway.readiness().await,
                None if app.gateway_requested => "unavailable",
                None => "not_configured",
            };
            let restarts = {
                let mut restarts = app.restarts.lock().await;
                restarts.retain(|_, (_, since)| since.elapsed() < Duration::from_secs(120));
                restarts.clone()
            };
            let hosts: Vec<_> = discovery
                .list()
                .into_iter()
                .map(|host| {
                    let id = host.id.clone();
                    let mut record = app.pairing.host_record(host);
                    if let Some(gateway) = &app.gateway {
                        record["web_stream_configured"] = json!(true);
                        if gateway.available(&id) {
                            record["web_stream"] = json!(true);
                            if !gateway.has_verified_client(&id) {
                                record["web_stream_pairing_unverified"] = json!(true);
                            }
                        }
                    }
                    if let Some((status, _)) = restarts.get(&id) {
                        record["restart_status"] = json!(status);
                    }
                    if record["online"] == true {
                        if let Some(cleanup) = app
                            .stream_pages
                            .cleanup_status(&id, record["state"] == "busy")
                        {
                            record["stream_cleanup"] = json!(cleanup.status);
                            if let Some(reason) = cleanup.reason {
                                record["stream_cleanup_reason"] = json!(reason);
                            }
                        }
                    }
                    record
                })
                .collect();
            let (_, auto_scan) = discovery.methods();
            return Ok(ok(
                json!({"hosts": hosts, "mdns": discovery.mdns_status(), "auto_scan": auto_scan,
                "scanning": discovery.scanning(), "last_scan": discovery.last_scan(), "gateway_status": gateway_status}),
            ));
        }
        (true, "/api/hosts") => {
            let body = json_body(request).await?;
            let address = body["address"]
                .as_str()
                .map(str::trim)
                .map(|address| {
                    address
                        .strip_prefix('[')
                        .and_then(|v| v.strip_suffix(']'))
                        .unwrap_or(address)
                })
                .filter(|address| {
                    address.parse::<std::net::IpAddr>().is_ok()
                        || ((1..=253).contains(&address.len())
                            && address.as_bytes()[0].is_ascii_alphanumeric()
                            && address
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c)))
                })
                .ok_or_else(|| {
                    ApiError::bad("请输入 IPv4、IPv6 地址或 DNS 主机名，端口请单独填写")
                })?;
            let port = body
                .get("port")
                .map_or(Some(u64::from(DEFAULT_PORT)), Value::as_u64)
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| valid_port(*port))
                .ok_or_else(|| ApiError::bad("GameStream HTTP 端口必须在 1029–65514 之间"))?;
            let alias = display_name(&body)?;
            let host = discovery
                .add(address, port, alias)
                .await
                .map_err(ApiError::internal)?
                .ok_or_else(|| {
                    ApiError::bad("此地址未响应 Sunshine，请检查地址、端口和 Hub 到主机的网络连接")
                })?;
            return Ok(ok(serde_json::to_value(host).map_err(ApiError::internal)?));
        }
        (true, "/api/scan") => {
            let started = discovery.scan();
            if !started
                && !discovery.scanning()
                && discovery.network_settings().effective.is_empty()
            {
                return Err(ApiError::bad(
                    "暂未识别到可扫描的局域网，请在发现设置中补充扫描范围",
                ));
            }
            return Ok(json_response(
                StatusCode::ACCEPTED,
                json!({"started": started}),
            ));
        }
        _ => {}
    }
    let Some((id, endpoint)) = path
        .strip_prefix("/api/hosts/")
        .and_then(|path| path.split_once('/'))
    else {
        return Err(missing());
    };
    if id.is_empty() {
        return Err(missing());
    }
    let body = match (mutate, endpoint) {
        (true, "rename") => {
            let id = id.to_owned();
            let body = json_body(request).await?;
            let alias = display_name(&body)?;
            let updated = discovery
                .rename(&id, alias)
                .await
                .map_err(ApiError::internal)?
                .ok_or_else(missing)?;
            json!(updated)
        }
        (true, "remove") => {
            if !valid_id(id) {
                return Err(missing());
            }
            let app = app.clone();
            let id = id.to_owned();
            tokio::spawn(async move {
                let _guard = app.host_lock(&id).lock_owned().await;
                app.automatic_mouse.forget(&id).await?;
                app.pairing
                    .forget(id.clone(), app.settings.config.sunshine.get(&id).cloned())
                    .await?;
                discovery.remove(&id).await.map_err(ApiError::internal)?;
                app.stream_pages.forget(&id).await;
                if let Some(gateway) = &app.gateway {
                    gateway.forget(&id).await?;
                }
                Ok::<_, ApiError>(())
            })
            .await
            .map_err(ApiError::internal)??;
            json!({"ok": true})
        }
        _ => return sunshine::route(app, discovery, request, id, endpoint).await,
    };
    Ok(ok(body))
}

impl App {
    async fn finish_setup(&self, body: Value) -> ApiResult<Response> {
        let mut slot = self.discovery.lock().await;
        if slot.is_some() {
            return Err(ApiError::conflict("Hub 已完成首次设置，请刷新页面"));
        }
        let bad_options = || ApiError::bad("请选择或填写 Sunshine 所在的网段");
        let bad_networks = || ApiError::bad("请输入有效的 IPv4 网段，合计最多 4096 个地址");
        let automatic = automatic_networks(&body)?.unwrap_or(false);
        let inputs = body
            .get("networks")
            .map(discovery_networks)
            .transpose()?
            .unwrap_or_default();
        if inputs.len() > 16 || (!automatic && inputs.is_empty()) {
            return Err(bad_options());
        }
        let scan = body
            .get("scan")
            .map_or(Some(true), Value::as_bool)
            .ok_or_else(bad_options)?;
        let mut config = self.settings.config.clone();
        config.scan = scan;
        config.auto_networks = automatic;
        config.networks = inputs.into_iter().map(|net| net.to_string()).collect();
        let path = self.settings.hosts_file();
        let (config, discovery) = tokio::task::spawn_blocking(move || {
            Discovery::load(&config, path).map(|discovery| (config, Arc::new(discovery)))
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(|_| bad_networks())?;
        config::persist(self.settings.path.clone(), config)
            .await
            .map_err(ApiError::internal)?;
        discovery.start();
        *slot = Some(discovery);
        Ok(ok(json!({"status": "ok"})))
    }

    async fn change_discovery(
        &self,
        discovery: Arc<Discovery>,
        mdns: bool,
        scan: bool,
        changes: NetworkChanges,
    ) -> ApiResult<Value> {
        let _guard = self.discovery_settings_lock.lock().await;
        let update_networks =
            changes.automatic.is_some() || changes.manual.is_some() || changes.interface.is_some();
        let current = discovery.network_settings();
        let automatic = changes.automatic.unwrap_or(current.automatic);
        let networks = changes.manual.unwrap_or(current.manual);
        let interface = changes.interface.unwrap_or(current.interface);
        if !automatic && networks.is_empty() && (scan || !discovery.ipv6_configured()) {
            return Err(ApiError::bad(
                "请填写至少一个扫描地址或网段，或启用自动识别局域网",
            ));
        }
        if update_networks && !discovery.covers_mappings(&networks) {
            return Err(ApiError::bad("扫描范围需要包含现有连接地址映射的原网段"));
        }
        let settings =
            update_networks.then(|| NetworkSettings::new(automatic, networks, interface));
        let configured_networks = settings.as_ref().map(|settings| {
            (
                settings.automatic,
                settings.interface.clone(),
                settings
                    .manual
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
            )
        });
        let path = self.settings.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut config = config::read_optional_json::<Value>(&path)?
                .ok_or_else(|| anyhow::anyhow!("找不到 Hub 配置"))?;
            let fields = config
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("Hub 配置格式无效"))?;
            fields.insert("mdns".into(), json!(mdns));
            fields.insert("scan".into(), json!(scan));
            if let Some((automatic, interface, networks)) = configured_networks {
                fields.insert("auto_networks".into(), json!(automatic));
                fields.insert("networks".into(), json!(networks));
                if let Some(interface) = interface {
                    fields.insert("scan_interface".into(), json!(interface));
                } else {
                    fields.remove("scan_interface");
                }
            }
            config::write_json(&path, &config)
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
        discovery.set_methods(mdns, scan, settings);
        Ok(discovery_preferences(&discovery))
    }
}

struct NetworkChanges {
    automatic: Option<bool>,
    manual: Option<Vec<Ipv4Net>>,
    interface: Option<Option<String>>,
}

fn discovery_preferences(discovery: &Discovery) -> Value {
    let (mdns, scan) = discovery.methods();
    let settings = discovery.network_settings();
    let networks: Vec<_> = settings.effective.iter().map(ToString::to_string).collect();
    let configured: Vec<_> = settings.manual.iter().map(ToString::to_string).collect();
    let interfaces: Vec<_> = scan_interfaces()
        .into_iter()
        .map(|(id, interface)| {
            let networks: Vec<_> = interface.networks.keys().map(ToString::to_string).collect();
            json!({"id": id, "name": interface.name, "networks": networks})
        })
        .collect();
    json!({"mdns": mdns, "scan": scan, "networks": networks, "mdns_status": discovery.mdns_status(),
        "auto_networks": settings.automatic, "configured_networks": configured,
        "ipv6_configured": discovery.ipv6_configured(),
        "scan_interface": settings.interface, "scan_interfaces": interfaces})
}

fn scan_interface(value: &Value) -> ApiResult<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_str()
        .filter(|id| (1..=256).contains(&id.len()) && !id.chars().any(char::is_control))
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| ApiError::bad("请选择有效的扫描网卡"))
}

fn automatic_networks(body: &Value) -> ApiResult<Option<bool>> {
    body.get("auto_networks")
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| ApiError::bad("请选择是否自动识别局域网"))
        })
        .transpose()
}

fn discovery_networks(value: &Value) -> ApiResult<Vec<Ipv4Net>> {
    let invalid = || ApiError::bad("请填写有效的 IPv4 地址或网段，每行一项");
    let mut seen = HashSet::new();
    let mut networks = Vec::new();
    for value in value.as_array().ok_or_else(invalid)? {
        let input = value
            .as_str()
            .map(str::trim)
            .filter(|input| input.len() <= 32)
            .ok_or_else(invalid)?;
        let net = network(input, false).map_err(|_| invalid())?;
        if seen.insert(net) {
            networks.push(net);
        }
    }
    if !networks.is_empty() && !valid_networks(&networks) {
        return Err(ApiError::bad("扫描范围合计最多 4096 个地址"));
    }
    Ok(networks)
}

fn display_name(body: &Value) -> ApiResult<&str> {
    body.get("alias")
        .map_or(Some(""), Value::as_str)
        .filter(|value| value.chars().count() <= 80 && config::valid_secret_chars(value))
        .ok_or_else(|| ApiError::bad("显示名称最多 80 个字符，且不能包含控制字符"))
}
