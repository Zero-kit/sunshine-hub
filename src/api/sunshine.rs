use super::{ApiError, ApiResult, App, json_body, missing, ok};
use crate::{discovery::Discovery, management, stream_pages::CONFIRM_CLOSE_WAIT, web_stream};
use axum::{extract::Request, response::Response};
use hyper::{Method, StatusCode};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const START_MARKER_TIMEOUT: Duration = Duration::from_millis(750);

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
) -> ApiResult<Response> {
    let mutate = request.method() == Method::POST;
    let pairing = &app.pairing;
    let find_host = || {
        discovery
            .get(id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到这台主机"))
    };
    let body = match (mutate, endpoint) {
        (false, "web-stream/apps") => {
            let gateway = app.gateway.as_ref().ok_or_else(missing)?;
            gateway.apps(&find_host()?).await?
        }
        (true, "web-stream/pair") => {
            let id = id.to_owned();
            tokio::spawn(async move {
                let gateway = app
                    .gateway
                    .as_ref()
                    .ok_or_else(|| ApiError::conflict("请先在 Hub 部署机启用网页串流网关"))?;
                let _guard = app.host_lock(&id).lock_owned().await;
                let host = discovery.get(&id).ok_or_else(missing)?;
                gateway.pair_host(&app.pairing, &host).await
            })
            .await
            .map_err(ApiError::internal)??;
            json!({"ok": true})
        }
        (_, "automatic-mouse") => {
            let host = find_host()?;
            if !app
                .gateway
                .as_ref()
                .is_some_and(|gateway| gateway.available(&host.id))
            {
                return Err(missing());
            }
            if mutate {
                let body = json_body(request).await?;
                let enabled = body["enabled"]
                    .as_bool()
                    .ok_or_else(|| ApiError::bad("请选择开启或关闭自动鼠标"))?;
                let retry = body["retry"].as_bool() == Some(true);
                if retry && !enabled {
                    return Err(ApiError::bad("请先开启自动鼠标"));
                }
                let app = Arc::clone(&app);
                tokio::spawn(async move {
                    let _guard = app.host_lock(&host.id).lock_owned().await;
                    let host = discovery.get(&host.id).ok_or_else(missing)?;
                    if discovery.confirmed_state(&host).await.as_deref() != Some("free") {
                        return Err(ApiError::conflict(
                            "请先结束当前 Sunshine 会话，再更改自动鼠标设置",
                        ));
                    }
                    app.automatic_mouse
                        .configure(&app.pairing, &host, enabled, retry)
                        .await
                })
                .await
                .map_err(ApiError::internal)??
            } else {
                app.automatic_mouse
                    .checked_status(&app.pairing, &host)
                    .await
            }
        }
        (false, "stream-display") => {
            let host = find_host()?;
            if !app
                .gateway
                .as_ref()
                .is_some_and(|gateway| gateway.available(&host.id))
            {
                return Err(missing());
            }
            json!(web_stream::display_sample(pairing, &host).await?)
        }
        (false, "pairings") => pairing.pending(&find_host()?).await?,
        (true, "pairings") => {
            let body = json_body(request).await?;
            let _guard = app.host_lock(id).lock_owned().await;
            let host = find_host()?;
            pairing.submit(&host, body).await?
        }
        (_, "manage/apps" | "manage/streaming")
        | (true, "manage/restart" | "manage/restart/force" | "manage/session/end") => {
            let confirm_end = endpoint == "manage/session/end"
                && web_stream::query_value(request.uri().query(), "confirm") == Some("1");
            let id = id.to_owned();
            let endpoint = endpoint.to_owned();
            let change =
                if mutate && matches!(endpoint.as_str(), "manage/apps" | "manage/streaming") {
                    Some(json_body(request).await?)
                } else {
                    None
                };
            let lock = app.host_lock(&id);
            let _guard = if confirm_end {
                lock.try_lock_owned().map_err(|_| {
                    ApiError::conflict("正在处理这台 Sunshine 主机的操作，请稍后重试")
                })?
            } else {
                lock.lock_owned().await
            };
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
                        "manage/session/end" if confirm_end => {
                            let state = if state == "free" {
                                Some(state)
                            } else {
                                management::end_session(pairing, &host).await?;
                                discovery.wait_for_idle(&id, CONFIRM_CLOSE_WAIT).await
                            };
                            if state.as_deref() == Some("free") {
                                app.finish_idle_mouse_setup(&host).await;
                            }
                            json!({"ok": true, "state": state.as_deref().unwrap_or("unknown")})
                        }
                        "manage/session/end" => {
                            let result = management::end_session(pairing, &host).await?;
                            if discovery.refresh_host(&host).await.as_deref() == Some("free") {
                                app.finish_idle_mouse_setup(&host).await;
                            }
                            result
                        }
                        _ => {
                            let before = tokio::time::timeout(
                                START_MARKER_TIMEOUT,
                                management::sunshine_start_marker(pairing, &host),
                            )
                            .await
                            .ok()
                            .flatten();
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
                                    before,
                                ));
                            }
                            result?
                        }
                    }
                }
            }
        }
        (false, "pairing-settings") => pairing.metadata(&find_host()?).await,
        (true, "pairing-settings" | "pairing-settings/test" | "pairing-settings/initialize") => {
            let id = id.to_owned();
            let save = endpoint == "pairing-settings";
            let initialize = endpoint == "pairing-settings/initialize";
            let body = json_body(request).await?;
            if save || initialize {
                let app = app.clone();
                tokio::spawn(async move {
                    let _guard = app.host_lock(&id).lock_owned().await;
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
        before: Option<String>,
    ) {
        let started = Instant::now();
        let mut saw_disconnect = false;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let status = loop {
            let Some(host) = discovery.get(&id) else {
                break RestartStatus::Unavailable;
            };
            let reachable = discovery.confirmed_state(&host).await.is_some()
                && self
                    .pairing
                    .management_call(&host, Method::GET, "/api/config", None)
                    .await
                    .is_ok();
            let mut new_start = false;
            if let Some(before) = before.as_deref().filter(|_| reachable && !saw_disconnect) {
                new_start = tokio::time::timeout(
                    START_MARKER_TIMEOUT,
                    management::sunshine_start_marker(&self.pairing, &host),
                )
                .await
                .ok()
                .flatten()
                .is_some_and(|current| current.as_str() > before);
            }
            if reachable && (saw_disconnect || new_start) {
                discovery.refresh_host(&host).await;
                break RestartStatus::Recovered;
            }
            if started.elapsed() >= Duration::from_secs(25) {
                break if reachable {
                    RestartStatus::Reachable
                } else {
                    RestartStatus::Unavailable
                };
            }
            saw_disconnect |= !reachable;
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        self.restarts
            .lock()
            .await
            .insert(id, (status, Instant::now()));
    }
}
