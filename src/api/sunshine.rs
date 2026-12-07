use super::{ApiError, ApiResult, App, json_body, missing, ok};
use crate::{discovery::Discovery, management, web_stream};
use axum::{extract::Request, response::Response};
use hyper::{Method, StatusCode};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RestartStatus {
    Waiting,
    Recovered,
    Reachable,
    Unavailable,
}

pub(super) async fn route(
    app: Arc<App>,
    discovery: Arc<Discovery>,
    request: Request,
    id: &str,
    endpoint: &str,
    secure: bool,
) -> ApiResult<Response> {
    let mutate = request.method() == Method::POST;
    let pairing = &app.pairing;
    let find_host = || {
        discovery
            .get(id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到这台主机"))
    };
    let body = match (mutate, endpoint) {
        (_, "automatic-mouse") => {
            let host = find_host()?;
            if !secure
                || !app
                    .settings
                    .config
                    .web_stream
                    .as_ref()
                    .is_some_and(|gateway| gateway.available(&host.id))
            {
                return Err(missing());
            }
            if mutate {
                let enabled = json_body(request).await?["enabled"]
                    .as_bool()
                    .ok_or_else(|| ApiError::bad("请选择开启或关闭自动鼠标"))?;
                let app = Arc::clone(&app);
                tokio::spawn(async move {
                    let _guard = app.management_lock.lock().await;
                    if discovery.confirmed_state(&host).await.as_deref() != Some("free") {
                        return Err(ApiError::conflict(
                            "请先结束当前 Sunshine 会话，再更改自动鼠标设置",
                        ));
                    }
                    app.automatic_mouse
                        .configure(&app.pairing, &host, enabled)
                        .await
                })
                .await
                .map_err(ApiError::internal)??
            } else {
                app.automatic_mouse.status(&host.id)
            }
        }
        (false, "stream-display") => {
            let host = find_host()?;
            if !secure {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "请通过 HTTPS 或在 Hub 本机读取 Windows 显示记录",
                ));
            }
            if !app
                .settings
                .config
                .web_stream
                .as_ref()
                .is_some_and(|gateway| gateway.available(&host.id))
            {
                return Err(missing());
            }
            json!(web_stream::display_sample(pairing, &host).await?)
        }
        (false, "pairings") => pairing.pending(&find_host()?).await?,
        (true, "pairings") => {
            let host = discovery.get(id);
            let body = json_body(request).await?;
            let host =
                host.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到这台主机"))?;
            pairing.submit(&host, body).await?
        }
        (_, "manage/apps" | "manage/streaming")
        | (true, "manage/restart" | "manage/restart/force" | "manage/session/end") => {
            if !secure {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "请通过 HTTPS 或 Hub 本机管理 Sunshine",
                ));
            }
            let id = id.to_owned();
            let endpoint = endpoint.to_owned();
            let change =
                if mutate && matches!(endpoint.as_str(), "manage/apps" | "manage/streaming") {
                    Some(json_body(request).await?)
                } else {
                    None
                };
            let _guard = app.management_lock.lock().await;
            let host = discovery
                .get(&id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到这台主机"))?;
            if mutate
                && app
                    .restarts
                    .lock()
                    .await
                    .get(&id)
                    .is_some_and(|(status, _)| *status == RestartStatus::Waiting)
            {
                return Err(ApiError::conflict("正在等待 Sunshine 重新连接"));
            }
            match endpoint.as_str() {
                "manage/apps" => management::apps(pairing, &host, change).await?,
                "manage/streaming" => management::streaming(pairing, &host, change).await?,
                _ => {
                    let state = discovery.confirmed_state(&host).await.ok_or_else(|| {
                        ApiError::conflict("暂时无法确认这台 Sunshine 主机，请刷新后重试")
                    })?;
                    match endpoint.as_str() {
                        "manage/restart" if state != "free" => {
                            return Err(ApiError::conflict(if state == "busy" {
                                "Sunshine 仍保留着应用会话。可以先结束当前会话，再重启。"
                            } else {
                                "Sunshine 未确认空闲。"
                            })
                            .with_code("sunshine_not_idle"));
                        }
                        "manage/session/end" => {
                            let result = management::end_session(pairing, &host).await?;
                            discovery.refresh_host(&host).await;
                            result
                        }
                        _ => {
                            let result = management::restart(pairing, &host).await;
                            let acknowledged = result.is_ok();
                            if acknowledged
                                || result.as_ref().err().is_some_and(|error| {
                                    error.code == Some("sunshine_restart_unconfirmed")
                                })
                            {
                                app.restarts
                                    .lock()
                                    .await
                                    .insert(id.clone(), (RestartStatus::Waiting, Instant::now()));
                                tokio::spawn(app.clone().check_restart(
                                    discovery.clone(),
                                    id,
                                    acknowledged,
                                ));
                            }
                            result?
                        }
                    }
                }
            }
        }
        (false, "pairing-settings") => pairing.metadata(&find_host()?, secure).await,
        (true, "pairing-settings" | "pairing-settings/test" | "pairing-settings/initialize") => {
            if !secure {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "请通过 HTTPS 或 Hub 本机打开配对设置",
                ));
            }
            let id = id.to_owned();
            let save = endpoint == "pairing-settings";
            let initialize = endpoint == "pairing-settings/initialize";
            let body = json_body(request).await?;
            if save || initialize {
                let app = app.clone();
                tokio::spawn(async move {
                    let _guard = app.management_lock.lock().await;
                    let host = discovery.get(&id).ok_or_else(missing)?;
                    if initialize {
                        app.pairing.initialize(host, body).await
                    } else {
                        app.pairing.configure(host, body, true).await
                    }
                })
                .await
                .map_err(ApiError::internal)??
            } else {
                pairing
                    .configure(discovery.get(&id).ok_or_else(missing)?, body, false)
                    .await?
            }
        }
        _ => return Err(missing()),
    };
    Ok(ok(body))
}

impl App {
    async fn check_restart(
        self: Arc<Self>,
        discovery: Arc<Discovery>,
        id: String,
        acknowledged: bool,
    ) {
        let started = Instant::now();
        let mut saw_disconnect = false;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let status = loop {
            let Some(host) = discovery.get(&id) else {
                break RestartStatus::Unavailable;
            };
            if discovery.confirmed_state(&host).await.is_some()
                && self
                    .pairing
                    .management_call(&host, Method::GET, "/api/config", None)
                    .await
                    .is_ok()
            {
                discovery.refresh_host(&host).await;
                break if acknowledged || saw_disconnect {
                    RestartStatus::Recovered
                } else {
                    RestartStatus::Reachable
                };
            }
            saw_disconnect = true;
            if started.elapsed() >= Duration::from_secs(25) {
                break RestartStatus::Unavailable;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        self.restarts
            .lock()
            .await
            .insert(id, (status, Instant::now()));
    }
}
