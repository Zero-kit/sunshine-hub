use super::{ApiError, ApiResult, App, CSS, JS, asset, header_value, json_body, missing, ok};
use crate::{
    access::SessionLease,
    discovery::{Discovery, PublicHost},
    management::{self, StreamActivity},
    pairing::Pairing,
    stream_pages::{CONFIRM_CLOSE_WAIT, CleanupStatus, RetainedReason, Target, WatchedSession},
    web_stream,
};
use axum::{body::Body, extract::Request, response::Response};
use hyper::{Method, StatusCode, header};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::OwnedMutexGuard;

pub(super) async fn stream_page(app: &App, request: Request, leave: bool) -> ApiResult<Response> {
    let body = json_body(request).await?;
    let page = body["page"]
        .as_str()
        .filter(|page| page.len() == 32 && page.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| ApiError::bad("网页串流会话标识无效"))?;
    let connected = body["connected"].as_bool() == Some(true);
    if leave {
        app.stream_pages.leave(page, connected).await;
    } else {
        app.stream_pages.touch(page, connected).await;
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
    let socket_route = path == "/watch/api/host/stream/web_socket";
    if !web_stream::browser_origin_ok(
        request.headers(),
        header_value(request.headers(), "host").unwrap_or_default(),
        request.method(),
        socket_route,
    ) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "请从同一个 Hub 地址打开网页串流",
        ));
    }
    if request.method() == Method::GET {
        match path {
            "/watch/hub-player.css" => {
                return Ok(asset(CSS, include_str!("../../static/player.css")));
            }
            "/watch/hub-player-error.js" => {
                return Ok(asset(JS, include_str!("../../static/player-error.js")));
            }
            _ => {}
        }
        if let Some(id) = path.strip_prefix("/watch/desktop/") {
            let options = request.uri().query();
            let result = launch(&app, &discovery, id, options).await;
            if header_value(request.headers(), "accept")
                .is_some_and(|accept| accept.contains("text/html"))
            {
                return Ok(result.unwrap_or_else(|error| launch_error(id, error)));
            }
            return result;
        }
    }
    let gateway = app.gateway.as_ref().ok_or_else(missing)?;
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
                    let _guard = app.host_lock(&host).lock_owned().await;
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
            "/watch/hub-player.js" => {
                return Ok(asset(JS, include_str!("../../static/player.js")));
            }
            "/watch/hub-player-frame.js" => {
                return Ok(asset(JS, include_str!("../../static/player-frame.js")));
            }
            "/watch/hub-player-transport.js" => {
                return Ok(asset(JS, include_str!("../../static/player-transport.js")));
            }
            "/watch/hub-shortcuts.js" => {
                return Ok(asset(JS, include_str!("../../static/player-shortcuts.js")));
            }
            "/watch/hub-game-mouse.js" => {
                return Ok(asset(JS, include_str!("../../static/player-game-mouse.js")));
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
            "/watch/capture" => {
                let page = web_stream::query_value(request.uri().query(), "hubPage")
                    .ok_or_else(missing)?;
                let Some((id, checkpoint)) = app.stream_pages.capture_checkpoint(page).await else {
                    return Ok(ok(json!(null)));
                };
                let host = discovery.get(&id).ok_or_else(missing)?;
                let capture = web_stream::capture_size(&app.pairing, &host, &checkpoint).await;
                return Ok(ok(json!(capture)));
            }
            _ => {}
        }
    }
    let rtc_offer = path == "/watch/api/host/stream/webrtc" && request.method() == Method::POST;
    let socket_upgrade = socket_route
        && request.method() == Method::GET
        && header_value(request.headers(), header::UPGRADE.as_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if rtc_offer || socket_upgrade {
        if let Some(page) =
            web_stream::query_value(request.uri().query(), "hubPage").map(str::to_owned)
        {
            let host = app
                .stream_pages
                .transport_host(&page)
                .await
                .ok_or_else(missing)?;
            let guard = app.host_lock(&host).lock_owned().await;
            if let Err(error) = app.recover_desktop_probe(&discovery, &host, &page).await {
                eprintln!("恢复 Desktop 自动鼠标失败：{error}");
            }
            let transport = app
                .stream_pages
                .attach_transport(&page)
                .await
                .ok_or_else(missing)?;
            drop(guard);
            if rtc_offer {
                // Keep tracking the offer if the browser closes while the gateway is starting it.
                return tokio::spawn(async move {
                    let _transport = transport;
                    let gateway = app.gateway.as_ref().ok_or_else(missing)?;
                    if app.stream_pages.needs_transport_confirmation(&page).await {
                        if let Some(host) = discovery.get(&host) {
                            let checkpoint = transport_checkpoint(&app.pairing, &host).await;
                            let started_from_idle = checkpoint.is_some()
                                && tokio::time::timeout(
                                    Duration::from_millis(750),
                                    discovery.running_app(&host),
                                )
                                .await
                                .is_ok_and(|app_id| app_id == Some(0));
                            // Record the attempt before it can start Sunshine, even if the
                            // gateway fails before it creates a WebRTC stream ID.
                            app.stream_pages
                                .observe_stream_attempt(&page, checkpoint, started_from_idle)
                                .await;
                        }
                    }
                    let response = gateway.proxy(request, lease, None).await?;
                    if response.status() == StatusCode::CREATED {
                        if let Some(stream) = header_value(response.headers(), "location")
                            .and_then(|location| {
                                location.strip_prefix("/watch/api/host/stream/webrtc/")
                            })
                            .and_then(|id| id.parse::<u32>().ok())
                        {
                            app.stream_pages.attach_rtc(&page, stream).await;
                        }
                    }
                    Ok(response)
                })
                .await
                .map_err(ApiError::internal)?;
            }
            let response = gateway
                .proxy(request, lease, Some(transport.clone()))
                .await?;
            if response.status() == StatusCode::SWITCHING_PROTOCOLS
                && app.stream_pages.needs_transport_confirmation(&page).await
            {
                // The client cannot send its launch request until it receives this response.
                let checkpoint = if let Some(host) = discovery.get(&host) {
                    transport_checkpoint(&app.pairing, &host).await
                } else {
                    None
                };
                app.stream_pages
                    .observe_stream_attempt(&page, checkpoint, false)
                    .await;
            }
            return Ok(response);
        }
    }
    gateway.proxy(request, lease, None).await
}

async fn transport_checkpoint(pairing: &Pairing, host: &PublicHost) -> Option<String> {
    // Retry a transient log failure while the client still cannot launch Sunshine.
    for budget in [750, 400] {
        if let Ok(Some(checkpoint)) = tokio::time::timeout(
            Duration::from_millis(budget),
            management::stream_log_checkpoint(pairing, host),
        )
        .await
        {
            return Some(checkpoint);
        }
    }
    None
}

async fn launch(
    app: &App,
    discovery: &Discovery,
    id: &str,
    query: Option<&str>,
) -> ApiResult<Response> {
    let gateway = app
        .gateway
        .as_ref()
        .ok_or_else(|| ApiError::conflict("网页串流网关暂不可用"))?;
    let _guard = app.host_lock(id).lock_owned().await;
    let host = discovery
        .get(id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到这台主机"))?;
    let mut options = web_stream::LaunchOptions::from_query(query)?;
    if matches!(options.resolution, web_stream::StreamResolution::Detected) {
        options.resolution = web_stream::StreamResolution::detected(
            web_stream::display_sample(&app.pairing, &host).await?,
        );
    }
    let selected = gateway.select_app(&host, &options).await?;
    if app.automatic_mouse.enabled(&host.id)
        && discovery.confirmed_state(&host).await.as_deref() == Some("free")
    {
        if let Err(error) = app
            .automatic_mouse
            .prepare_app(&app.pairing, &host, &selected.title)
            .await
        {
            eprintln!("无法为网页串流准备自动鼠标：{error}");
        }
    }
    let log_checkpoint = tokio::time::timeout(
        Duration::from_secs(2),
        management::stream_log_checkpoint(&app.pairing, &host),
    )
    .await
    .ok()
    .flatten();
    selected
        .redirect(&host, options, &app.stream_pages, log_checkpoint)
        .await
}

fn launch_error(id: &str, error: ApiError) -> Response {
    let host = if crate::discovery::valid_id(id) {
        id
    } else {
        ""
    };
    let repair = !host.is_empty()
        && matches!(
            error.code,
            Some(
                "gateway_address_changed" | "gateway_host_unavailable" | "gateway_pairing_required"
            )
        );
    let choose_app = !host.is_empty() && error.code == Some("stream_app_not_found");
    let message = error
        .message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let page = include_str!("../../static/player-error.html")
        .replace("__HUB_HOST__", host)
        .replace("__HUB_REPAIR_HIDDEN__", if repair { "" } else { "hidden" })
        .replace(
            "__HUB_CHOOSE_APP_HIDDEN__",
            if choose_app { "" } else { "hidden" },
        )
        .replace(
            "__HUB_RETRY_HIDDEN__",
            if repair || choose_app { "hidden" } else { "" },
        )
        .replace("__HUB_LAUNCH_MESSAGE__", &message);
    super::response(error.status, super::HTML, Body::from(page))
}

enum CleanupDecision {
    Close(Option<String>),
    Retry(RetainedReason),
    Retain(RetainedReason),
}

impl App {
    async fn recover_desktop_probe(
        &self,
        discovery: &Arc<Discovery>,
        host_id: &str,
        page: &str,
    ) -> ApiResult<()> {
        if !self.automatic_mouse.enabled(host_id) {
            return Ok(());
        }
        let (Some(gateway), Some(host), Some(target)) = (
            self.gateway.as_ref(),
            discovery.get(host_id),
            self.stream_pages.take_mouse_recovery_target(page).await,
        ) else {
            return Ok(());
        };
        let app_id = target.app;
        let desktop = tokio::time::timeout(Duration::from_secs(3), async {
            let running = Some(u64::from(app_id));
            if app_id == 0 || discovery.running_app(&host).await != running {
                return Ok(None);
            }
            let desktop = gateway
                .select_app(&host, &web_stream::LaunchOptions::from_query(None)?)
                .await?;
            if desktop.app_id != app_id
                || !self
                    .automatic_mouse
                    .empty_desktop_missing_probe(&self.pairing, &host, &desktop.title)
                    .await?
                || !management::idle_desktop_session(&self.pairing, &host).await?
                || discovery.running_app(&host).await != running
            {
                return Ok(None);
            }
            Ok::<_, ApiError>(Some(desktop))
        })
        .await
        .unwrap_or(Ok(None))?;
        let Some(desktop) = desktop else {
            return Ok(());
        };
        // Sunshine has no conditional close API. Only recycle a blank Desktop
        // after checking that its latest streaming cycle has fully disconnected.
        management::end_session(&self.pairing, &host).await?;
        if discovery
            .wait_for_idle(&host.id, Duration::from_secs(3))
            .await
            .as_deref()
            == Some("free")
        {
            self.automatic_mouse
                .prepare_app(&self.pairing, &host, &desktop.title)
                .await?;
        }
        Ok(())
    }

    pub(super) fn start_stream_cleanup(self: &Arc<Self>) {
        let app = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(1));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let Some(app) = app.upgrade() else { break };
                for (page, stream, leaving) in app.stream_pages.expired_rtc(Instant::now()).await {
                    let app = app.clone();
                    tokio::spawn(async move {
                        if let Some(gateway) = &app.gateway {
                            if gateway.reap_rtc(stream, leaving).await {
                                app.stream_pages.finish_rtc(&page, stream).await;
                            }
                        }
                    });
                }
                let due = app.stream_pages.due_cleanup(Instant::now()).await;
                if !due.is_empty() {
                    let discovery = app.discovery.lock().await.clone();
                    if let Some(discovery) = discovery {
                        for host in due {
                            if let Ok(guard) = app.host_lock(&host).try_lock_owned() {
                                tokio::spawn(app.clone().end_closed_stream(
                                    discovery.clone(),
                                    host,
                                    guard,
                                ));
                            }
                        }
                    }
                }
            }
        });
    }

    async fn end_closed_stream(
        self: Arc<Self>,
        discovery: Arc<Discovery>,
        host_id: String,
        management_guard: OwnedMutexGuard<()>,
    ) {
        let Some(session) = self
            .stream_pages
            .claim_cleanup(&host_id, Instant::now())
            .await
        else {
            return;
        };
        let target = &session.target;
        let Some(host) = discovery.get(&target.host) else {
            self.stream_pages.finish_cleanup(&target.host).await;
            self.stream_pages
                .retain_session(&target.host, RetainedReason::SessionUnconfirmed);
            return;
        };
        let decision = self.cleanup_decision(&discovery, &host, &session).await;
        if matches!(decision, CleanupDecision::Retry(_))
            && self.stream_pages.retry_cleanup(&target.host).await
        {
            return;
        }
        let latest_event = match decision {
            CleanupDecision::Close(latest_event) => latest_event,
            CleanupDecision::Retry(reason) | CleanupDecision::Retain(reason) => {
                self.stream_pages.finish_cleanup(&target.host).await;
                // Refresh first so an old "free" record cannot clear the retention reason.
                if discovery.refresh_host(&host).await.as_deref() == Some("free") {
                    self.finish_idle_mouse_setup(&host).await;
                }
                self.stream_pages.retain_session(&target.host, reason);
                return;
            }
        };
        if !self
            .stream_pages
            .begin_close(&target.host, latest_event)
            .await
        {
            self.stream_pages
                .set_cleanup_status(&target.host, CleanupStatus::Failed);
            return;
        }
        if let Err(error) = management::end_session(&self.pairing, &host).await {
            eprintln!("关闭网页后无法结束 Sunshine 会话：{error}");
            if !self.stream_pages.retry_cleanup(&target.host).await {
                self.stream_pages.finish_cleanup(&target.host).await;
                discovery.refresh_host(&host).await;
                self.stream_pages
                    .set_cleanup_status(&target.host, CleanupStatus::Failed);
            }
            return;
        }
        self.stream_pages.finish_cleanup(&target.host).await;
        self.stream_pages
            .set_cleanup_status(&target.host, CleanupStatus::Requested);
        drop(management_guard);
        // Sunshine can accept the close before its serverinfo changes to free.
        let host_id = target.host.clone();
        tokio::spawn(async move {
            if discovery
                .wait_for_idle(&host_id, CONFIRM_CLOSE_WAIT)
                .await
                .as_deref()
                == Some("free")
            {
                self.finish_mouse_setup(&discovery, &host).await;
            }
        });
    }

    async fn finish_mouse_setup(&self, discovery: &Discovery, host: &PublicHost) {
        if !self.automatic_mouse.setup_pending(&host.id) {
            return;
        }
        let _guard = self.host_lock(&host.id).lock_owned().await;
        // Older Sunshine builds reload their active session when saving app commands.
        if discovery.confirmed_state(host).await.as_deref() != Some("free") {
            return;
        }
        self.finish_idle_mouse_setup(host).await;
    }

    // The caller holds the host lock and has confirmed that Sunshine is idle.
    pub(super) async fn finish_idle_mouse_setup(&self, host: &PublicHost) {
        if let Err(error) = self.automatic_mouse.finish_setup(&self.pairing, host).await {
            eprintln!("切换到无窗口自动鼠标失败：{error}");
        }
    }

    async fn cleanup_decision(
        &self,
        discovery: &Discovery,
        host: &PublicHost,
        session: &WatchedSession,
    ) -> CleanupDecision {
        use CleanupDecision::*;
        let Ok(clients) = management::paired_clients(&self.pairing, host).await else {
            return Retry(RetainedReason::ClientsUnconfirmed);
        };
        let enabled_count = clients.iter().filter(|client| client.enabled).count();
        if enabled_count == 0 {
            return Retain(RetainedReason::ClientsUnconfirmed);
        }
        let Some(gateway) = &self.gateway else {
            return Retain(RetainedReason::ClientUnverified);
        };
        match gateway.verify_client(&host.id, &clients).await {
            Ok(true) => {}
            Ok(false) => return Retain(RetainedReason::ClientUnverified),
            Err(_) => return Retry(RetainedReason::ClientsUnconfirmed),
        }
        let Some(app_id) = discovery.running_app(host).await else {
            return Retry(RetainedReason::SessionUnconfirmed);
        };
        if app_id == 0 || app_id != u64::from(session.target.app) {
            return Retain(RetainedReason::SessionUnconfirmed);
        }
        if session.awaiting_confirmation && enabled_count != 1 {
            return Retain(RetainedReason::SessionUnconfirmed);
        }
        if let Some(attempt) = &session.close_attempt {
            // A lost response can mean Sunshine already acted. Any new stream or
            // application event makes it unsafe to repeat the request.
            let Some(baseline) = &attempt.latest_event else {
                return Retain(RetainedReason::ActivityUnconfirmed);
            };
            return match management::stream_log_checkpoint(&self.pairing, host).await {
                Some(latest) if latest == *baseline => Close(Some(latest)),
                Some(_) => Retain(RetainedReason::ActivityUnconfirmed),
                None => Retry(RetainedReason::ActivityUnconfirmed),
            };
        }
        if enabled_count == 1 && !session.recovered && !session.awaiting_confirmation {
            let latest_event = tokio::time::timeout(
                Duration::from_millis(750),
                management::stream_log_checkpoint(&self.pairing, host),
            )
            .await
            .ok()
            .flatten();
            return Close(latest_event);
        }
        // Read the latest log just before requesting close. Sunshine does not
        // provide an atomic check-and-close operation for idle applications.
        let Some(checkpoint) = session.log_checkpoint.as_deref() else {
            return Retain(RetainedReason::ActivityUnconfirmed);
        };
        match management::stream_log_evidence(
            &self.pairing,
            host,
            checkpoint,
            session.awaiting_confirmation && session.started_from_idle,
        )
        .await
        {
            Ok(log) => match log.activity {
                StreamActivity::Idle => Close(log.latest_event),
                StreamActivity::Active => Retain(RetainedReason::ClientsActive),
                StreamActivity::Unconfirmed => Retain(RetainedReason::ActivityUnconfirmed),
            },
            Err(_) => Retry(RetainedReason::ActivityUnconfirmed),
        }
    }
}
