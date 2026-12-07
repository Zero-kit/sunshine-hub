use super::{ApiError, ApiResult, App, CSS, JS, asset, header_value, json_body, missing, ok};
use crate::{
    access::SessionLease,
    discovery::Discovery,
    management,
    stream_pages::{CLOSE_GRACE, CleanupStatus, Target},
    web_stream,
};
use axum::{body::Body, extract::Request, response::Response};
use hyper::{Method, StatusCode, header};
use serde_json::json;
use std::sync::Arc;

pub(super) async fn stream_page(
    app: Arc<App>,
    discovery: Arc<Discovery>,
    request: Request,
    leave: bool,
) -> ApiResult<Response> {
    let body = json_body(request).await?;
    let page = body["page"]
        .as_str()
        .filter(|page| page.len() == 32 && page.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| ApiError::bad("网页串流会话标识无效"))?;
    if leave {
        if let Some(target) = app
            .stream_pages
            .leave(page, body["connected"].as_bool() == Some(true))
            .await
        {
            let page = page.to_owned();
            tokio::spawn(async move { app.end_closed_desktop(discovery, page, target).await });
        }
    } else {
        app.stream_pages.touch(page).await;
    }
    Ok(ok(json!({"ok": true})))
}

pub(super) async fn route(
    app: Arc<App>,
    discovery: Arc<Discovery>,
    request: Request,
    path: &str,
    lease: Option<SessionLease>,
) -> ApiResult<Response> {
    let gateway = app.gateway.as_ref().ok_or_else(missing)?;
    if !web_stream::browser_origin_ok(
        request.headers(),
        header_value(request.headers(), "host").unwrap_or_default(),
        request.method(),
        path == "/watch/api/host/stream/web_socket",
    ) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "请从同一个 Hub 地址打开网页串流",
        ));
    }
    if request.method() == Method::GET {
        match path {
            "/watch/" => {
                return Response::builder()
                    .status(StatusCode::SEE_OTHER)
                    .header(header::LOCATION, "/")
                    .body(Body::empty())
                    .map_err(ApiError::internal);
            }
            "/watch/stream.html" => {
                let query = request.uri().query();
                let host = web_stream::query_value(query, "hostId")
                    .and_then(|id| id.parse::<u32>().ok())
                    .and_then(|id| gateway.host_id(id));
                let app_id =
                    web_stream::query_value(query, "appId").and_then(|id| id.parse::<u32>().ok());
                let page = if let (Some(host), Some(app_id)) = (host, app_id) {
                    let target = Target { host, app: app_id };
                    let launch = web_stream::query_value(query, "hubLaunch");
                    Some(
                        app.stream_pages
                            .open(target, launch)
                            .await
                            .map_err(ApiError::internal)?,
                    )
                } else {
                    None
                };
                return Ok(web_stream::player_page(page.as_deref()));
            }
            "/watch/hub-player.css" => {
                return Ok(asset(CSS, include_str!("../../static/player.css")));
            }
            "/watch/hub-player.js" => {
                return Ok(asset(JS, include_str!("../../static/player.js")));
            }
            "/watch/hub-shortcuts.js" => {
                return Ok(asset(JS, include_str!("../../static/player-shortcuts.js")));
            }
            "/watch/hub-game-mouse.js" => {
                return Ok(asset(JS, include_str!("../../static/player-game-mouse.js")));
            }
            "/watch/hub-native-mouse.js" => {
                return Ok(asset(
                    JS,
                    include_str!("../../static/player-native-mouse.js"),
                ));
            }
            "/watch/hub-network.js" => {
                return Ok(asset(JS, include_str!("../../static/player-network.js")));
            }
            "/watch/context" => {
                let gateway_id = request
                    .uri()
                    .query()
                    .and_then(|query| query.strip_prefix("hostId="))
                    .and_then(|value| value.parse::<u32>().ok())
                    .ok_or_else(missing)?;
                let id = gateway.host_id(gateway_id).ok_or_else(missing)?;
                let host = discovery.get(&id).ok_or_else(missing)?;
                let platform = match app
                    .pairing
                    .management_call(&host, Method::GET, "/api/config", None)
                    .await
                {
                    Ok(settings) => web_stream::host_platform(settings["platform"].as_str()),
                    Err(_) => "unknown",
                };
                return Ok(ok(json!({"name": host.hostname, "platform": platform,
                        "automatic_mouse": app.automatic_mouse.status(&id)})));
            }
            "/watch/cursor-state" => {
                let id = web_stream::query_value(request.uri().query(), "hostId")
                    .and_then(|id| id.parse().ok())
                    .and_then(|id| gateway.host_id(id))
                    .ok_or_else(missing)?;
                let host = discovery.get(&id).ok_or_else(missing)?;
                return Ok(ok(app.automatic_mouse.poll(&app.pairing, &host).await));
            }
            _ => {}
        }
    }
    if let Some(id) = path.strip_prefix("/watch/desktop/") {
        if request.method() != Method::GET {
            return Err(missing());
        }
        let host = discovery.get(id).ok_or_else(missing)?;
        let mut options = web_stream::LaunchOptions::from_query(request.uri().query())?;
        if matches!(options.resolution, web_stream::StreamResolution::Detected) {
            options.resolution = web_stream::StreamResolution::detected(
                web_stream::display_sample(&app.pairing, &host).await?,
            );
        }
        let selected = gateway.select_app(&host, &options).await?;
        if app.automatic_mouse.enabled(&host.id) {
            let _guard = app.management_lock.lock().await;
            if discovery.confirmed_state(&host).await.as_deref() == Some("free") {
                if let Err(error) = app
                    .automatic_mouse
                    .prepare_app(&app.pairing, &host, &selected.title)
                    .await
                {
                    eprintln!("无法为网页串流准备自动鼠标：{error}");
                }
            }
        }
        return selected.redirect(&host, options, &app.stream_pages).await;
    }
    gateway.proxy(request, lease).await
}

impl App {
    async fn end_closed_desktop(&self, discovery: Arc<Discovery>, page: String, target: Target) {
        tokio::time::sleep(CLOSE_GRACE).await;
        let _management = self.management_lock.lock().await;
        let Some(cleanup) = self.stream_pages.claim_cleanup(&target.host, &page).await else {
            return;
        };
        let Some(host) = discovery.get(&target.host) else {
            self.stream_pages
                .set_cleanup_status(&target.host, CleanupStatus::Retained);
            return;
        };
        if !matches!(
            management::is_single_client(&self.pairing, &host).await,
            Ok(true)
        ) || discovery.running_app(&host).await != Some(u64::from(target.app))
        {
            self.stream_pages
                .set_cleanup_status(&target.host, CleanupStatus::Retained);
            drop(cleanup);
            discovery.refresh_host(&host).await;
            return;
        }
        let result = management::end_session(&self.pairing, &host).await;
        self.stream_pages.set_cleanup_status(
            &target.host,
            if result.is_ok() {
                CleanupStatus::Requested
            } else {
                CleanupStatus::Failed
            },
        );
        drop(cleanup);
        match result {
            Ok(_) => discovery.refresh_host(&host).await,
            Err(error) => eprintln!("关闭网页后无法结束 Sunshine 会话：{error}"),
        }
    }
}
