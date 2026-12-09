use crate::config;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::Mutex;

const CLOSE_GRACE: Duration = Duration::from_secs(5);
const PAGE_LIFETIME: Duration = Duration::from_secs(2 * 60);
const LAUNCH_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const RTC_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const RTC_LEAVE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const RECOVERY_WINDOW: Duration = Duration::from_secs(10 * 60);
const CLEANUP_RETRY_DELAY: Duration = Duration::from_secs(2);
const CLEANUP_RETRIES: u8 = 2;
pub const CONFIRM_CLOSE_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStatus {
    Waiting,
    Ending,
    Retrying,
    Requested,
    Retained,
    Failed,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetainedReason {
    ActivityUnconfirmed,
    ClientsActive,
    ClientsUnconfirmed,
    ClientUnverified,
    SessionUnconfirmed,
    StillBusy,
}

#[derive(Clone, Copy)]
pub struct Cleanup {
    pub status: CleanupStatus,
    pub reason: Option<RetainedReason>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Target {
    pub host: String,
    pub app: u32,
}

#[derive(Deserialize, Serialize)]
struct Page {
    target: Target,
    managed: bool,
    #[serde(skip)]
    recovered: bool,
    log_checkpoint: Option<String>,
    connected: bool,
    last_seen: SystemTime,
    #[serde(skip, default = "page_deadline")]
    until: Instant,
    leaving: bool,
    #[serde(skip)]
    transport: Arc<()>,
    #[serde(skip)]
    rtc: Option<(u32, Instant)>,
    #[serde(skip)]
    mouse_recovery_checked: bool,
}

fn page_deadline() -> Instant {
    Instant::now() + PAGE_LIFETIME
}

impl Page {
    fn has_transport(&self) -> bool {
        Arc::strong_count(&self.transport) > 1 || self.rtc.is_some()
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct WatchedSession {
    pub target: Target,
    pub log_checkpoint: Option<String>,
    pub recovered: bool,
    #[serde(default, alias = "awaiting_socket_confirmation")]
    pub awaiting_confirmation: bool,
    #[serde(default)]
    pub started_from_idle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_attempt: Option<CloseAttempt>,
    last_seen: SystemTime,
    retries: u8,
    #[serde(skip)]
    close_after: Option<Instant>,
}

impl WatchedSession {
    fn new(page: &Page, awaiting_confirmation: bool) -> Self {
        Self {
            target: page.target.clone(),
            log_checkpoint: page.log_checkpoint.clone(),
            recovered: page.recovered,
            awaiting_confirmation,
            started_from_idle: false,
            close_attempt: None,
            last_seen: SystemTime::now(),
            retries: 0,
            close_after: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct CloseAttempt {
    pub latest_event: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Launch {
    target: Target,
    log_checkpoint: Option<String>,
    expires: SystemTime,
    #[serde(skip)]
    recovered: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    launches: HashMap<String, Launch>,
    pages: HashMap<String, Page>,
    sessions: HashMap<String, WatchedSession>,
}

impl State {
    fn confirm_connection(&mut self, id: &str) {
        let Some(page) = self.pages.get_mut(id).filter(|page| !page.connected) else {
            return;
        };
        page.connected = true;
        if page.managed {
            let mut session = WatchedSession::new(page, false);
            session.recovered |= self
                .sessions
                .get(&page.target.host)
                .is_some_and(|previous| previous.recovered);
            self.sessions.insert(page.target.host.clone(), session);
        } else {
            self.sessions.remove(&page.target.host);
        }
    }

    fn schedule_if_empty(&mut self, host: &str, now: Instant) -> bool {
        if self.pages.values().any(|page| page.target.host == host) {
            return false;
        }
        let Some(session) = self
            .sessions
            .get_mut(host)
            .filter(|session| session.close_after.is_none())
        else {
            return false;
        };
        session.close_after = Some(now + CLOSE_GRACE);
        session.last_seen = SystemTime::now();
        true
    }
}

#[derive(Default)]
pub struct StreamPages {
    path: Option<PathBuf>,
    state: Mutex<State>,
    // Host listings can read the status while a cleanup holds the page lock.
    cleanup: std::sync::Mutex<HashMap<String, (Cleanup, Instant)>>,
}

fn token() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(hex::encode(bytes))
}

impl StreamPages {
    pub fn load(path: PathBuf) -> Self {
        let mut state: State = match config::read_private_json(&path) {
            Ok(state) => state.unwrap_or_default(),
            Err(error) => {
                eprintln!("无法恢复网页串流跟踪：{error}");
                State::default()
            }
        };
        let now = Instant::now();
        let wall_time = SystemTime::now();
        let recent = |seen| {
            wall_time
                .duration_since(seen)
                .is_ok_and(|age| age <= RECOVERY_WINDOW)
        };
        state.launches.retain(|_, launch| {
            launch.recovered = true;
            launch.expires > wall_time
        });
        state.pages.retain(|_, page| {
            page.recovered = true;
            !page.leaving && recent(page.last_seen)
        });
        state.sessions.retain(|host, session| {
            session.recovered = true;
            if !state.pages.values().any(|page| page.target.host == *host) {
                session.close_after = Some(now + CLOSE_GRACE);
            }
            recent(session.last_seen)
        });
        Self {
            path: Some(path),
            state: Mutex::new(state),
            ..Self::default()
        }
    }

    fn save(&self, state: &State) -> bool {
        if let Some(path) = &self.path {
            // Serialize updates under the state lock so older snapshots cannot win.
            if let Err(error) = config::write_json(path, state) {
                eprintln!("无法保存网页串流跟踪：{error}");
                return false;
            }
        }
        true
    }

    pub fn cleanup_status(&self, host: &str, busy: bool) -> Option<Cleanup> {
        let mut statuses = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let &(cleanup, since) = statuses.get(host)?;
        match cleanup.status {
            CleanupStatus::Waiting | CleanupStatus::Ending | CleanupStatus::Retrying => {
                Some(cleanup)
            }
            _ if !busy => {
                statuses.remove(host);
                None
            }
            CleanupStatus::Requested if since.elapsed() >= CONFIRM_CLOSE_WAIT => Some(Cleanup {
                status: CleanupStatus::Retained,
                reason: Some(RetainedReason::StillBusy),
            }),
            _ => Some(cleanup),
        }
    }

    pub fn set_cleanup_status(&self, host: &str, status: CleanupStatus) {
        self.set_cleanup(
            host,
            Cleanup {
                status,
                reason: None,
            },
        );
    }

    pub fn retain_session(&self, host: &str, reason: RetainedReason) {
        self.set_cleanup(
            host,
            Cleanup {
                status: CleanupStatus::Retained,
                reason: Some(reason),
            },
        );
    }

    fn set_cleanup(&self, host: &str, cleanup: Cleanup) {
        let mut statuses = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        statuses.insert(host.to_owned(), (cleanup, Instant::now()));
    }

    pub async fn issue(
        &self,
        host: &str,
        app: u32,
        log_checkpoint: Option<String>,
    ) -> Result<String> {
        let launch = token()?;
        let now = SystemTime::now();
        let mut state = self.state.lock().await;
        state.launches.retain(|_, launch| launch.expires > now);
        state.launches.insert(
            launch.clone(),
            Launch {
                target: Target {
                    host: host.to_owned(),
                    app,
                },
                log_checkpoint,
                expires: now + LAUNCH_LIFETIME,
                recovered: false,
            },
        );
        Ok(launch)
    }

    pub async fn open(&self, target: Target, launch: Option<&str>) -> Result<String> {
        let id = token()?;
        let now = Instant::now();
        let wall_time = SystemTime::now();
        let mut state = self.state.lock().await;
        let launch = launch
            .and_then(|launch| state.launches.get(launch))
            .filter(|launch| launch.expires > wall_time && launch.target == target);
        let managed = launch.is_some();
        let recovered = launch.is_some_and(|launch| launch.recovered);
        let log_checkpoint = launch.and_then(|launch| launch.log_checkpoint.clone());
        if let Some(session) = state.sessions.get_mut(&target.host) {
            session.close_after = None;
        }
        self.cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&target.host);
        state.pages.insert(
            id.clone(),
            Page {
                target,
                managed,
                recovered,
                log_checkpoint,
                connected: false,
                last_seen: wall_time,
                until: now + PAGE_LIFETIME,
                leaving: false,
                transport: Arc::new(()),
                rtc: None,
                mouse_recovery_checked: false,
            },
        );
        self.save(&state);
        Ok(id)
    }

    pub async fn touch(&self, id: &str, connected: bool) {
        let mut state = self.state.lock().await;
        if let Some(page) = state.pages.get_mut(id).filter(|page| !page.leaving) {
            page.until = Instant::now() + PAGE_LIFETIME;
            page.last_seen = SystemTime::now();
            let host = page.target.host.clone();
            if connected {
                state.confirm_connection(id);
            }
            if let Some(session) = state.sessions.get_mut(&host) {
                session.last_seen = SystemTime::now();
            }
            self.save(&state);
        }
    }

    pub async fn transport_host(&self, id: &str) -> Option<String> {
        self.state
            .lock()
            .await
            .pages
            .get(id)
            .map(|page| page.target.host.clone())
    }

    pub async fn capture_checkpoint(&self, id: &str) -> Option<(String, String)> {
        let state = self.state.lock().await;
        let page = state.pages.get(id)?;
        if page.leaving || !page.managed || !page.has_transport() {
            return None;
        }
        Some((page.target.host.clone(), page.log_checkpoint.clone()?))
    }

    pub async fn needs_transport_confirmation(&self, id: &str) -> bool {
        self.state
            .lock()
            .await
            .pages
            .get(id)
            .is_some_and(|page| page.managed && !page.connected)
    }

    // The caller holds the host lock through probe recovery and transport attachment.
    pub async fn take_mouse_recovery_target(&self, id: &str) -> Option<Target> {
        let mut state = self.state.lock().await;
        let page = state.pages.get_mut(id)?;
        if !page.managed
            || page.connected
            || page.leaving
            || page.has_transport()
            || page.mouse_recovery_checked
        {
            return None;
        }
        page.mouse_recovery_checked = true;
        let target = page.target.clone();
        let another_stream = state.pages.iter().any(|(key, page)| {
            key != id
                && page.target.host == target.host
                && (page.has_transport() || (page.connected && !page.leaving))
        });
        (!another_stream).then_some(target)
    }

    // Call under the corresponding host lock, as for registering a page or claiming cleanup.
    pub async fn attach_transport(&self, id: &str) -> Option<Arc<()>> {
        self.state
            .lock()
            .await
            .pages
            .get(id)
            .filter(|page| !page.leaving)
            .map(|page| Arc::clone(&page.transport))
    }

    pub async fn attach_rtc(&self, id: &str, stream: u32) {
        let mut state = self.state.lock().await;
        if let Some(page) = state.pages.get_mut(id) {
            page.rtc = Some((stream, Instant::now()));
            // The gateway starts the Sunshine stream before returning its answer.
            // The tab may close before the player reports its first frame.
            if page.managed && !page.connected {
                state.confirm_connection(id);
                self.save(&state);
            }
        }
    }

    pub async fn observe_stream_attempt(
        &self,
        id: &str,
        checkpoint: Option<String>,
        started_from_idle: bool,
    ) {
        let mut state = self.state.lock().await;
        let Some(page) = state
            .pages
            .get_mut(id)
            .filter(|page| page.managed && !page.connected)
        else {
            return;
        };
        // A page can close before its transport reports that Sunshine started.
        if checkpoint.is_some() {
            page.log_checkpoint.clone_from(&checkpoint);
        }
        let mut candidate = WatchedSession::new(page, true);
        candidate.log_checkpoint = checkpoint;
        candidate.started_from_idle = started_from_idle;
        let host = page.target.host.clone();
        if state
            .sessions
            .get(&host)
            .is_none_or(|session| session.awaiting_confirmation)
        {
            state.sessions.insert(host, candidate);
            self.save(&state);
        }
    }

    pub async fn expired_rtc(&self, now: Instant) -> Vec<(String, u32, bool)> {
        let mut state = self.state.lock().await;
        state
            .pages
            .iter_mut()
            .filter_map(|(id, page)| {
                let (stream, next_check) = page.rtc.as_mut()?;
                if page.until > now || *next_check > now {
                    return None;
                }
                *next_check = now
                    + if page.leaving {
                        RTC_LEAVE_CHECK_INTERVAL
                    } else {
                        RTC_CHECK_INTERVAL
                    };
                Some((id.clone(), *stream, page.leaving))
            })
            .collect()
    }

    pub async fn finish_rtc(&self, id: &str, stream: u32) {
        if let Some(page) = self.state.lock().await.pages.get_mut(id) {
            if page.rtc.is_some_and(|(current, _)| current == stream) {
                page.rtc = None;
            }
        }
    }

    pub async fn leave(&self, id: &str, connected: bool) {
        let mut state = self.state.lock().await;
        let now = Instant::now();
        if connected
            && state
                .pages
                .get(id)
                .is_some_and(|page| !page.leaving && (page.until > now || page.has_transport()))
        {
            state.confirm_connection(id);
        }
        if let Some(page) = state.pages.get_mut(id).filter(|page| page.has_transport()) {
            page.leaving = true;
            page.until = now;
            self.save(&state);
            return;
        }
        if let Some(page) = state.pages.remove(id) {
            if state.schedule_if_empty(&page.target.host, now) {
                self.set_cleanup_status(&page.target.host, CleanupStatus::Waiting);
            }
            self.save(&state);
        }
    }

    pub async fn due_cleanup(&self, now: Instant) -> Vec<String> {
        let mut state = self.state.lock().await;
        let mut expired = Vec::new();
        state.pages.retain(|_, page| {
            let live = page.until > now || page.has_transport();
            if !live {
                expired.push(page.target.host.clone());
            }
            live
        });
        for host in &expired {
            if state.schedule_if_empty(host, now) {
                self.set_cleanup_status(host, CleanupStatus::Waiting);
            }
        }
        if !expired.is_empty() {
            self.save(&state);
        }
        state
            .sessions
            .iter()
            .filter(|(_, session)| {
                session
                    .close_after
                    .is_some_and(|close_after| close_after <= now)
            })
            .map(|(host, _)| host.clone())
            .collect()
    }

    // Call under the host lock so a new page cannot open until the final close returns.
    pub async fn claim_cleanup(&self, host: &str, now: Instant) -> Option<WatchedSession> {
        let mut state = self.state.lock().await;
        let session = state.sessions.get_mut(host)?;
        let close_after = session.close_after?;
        if close_after > now {
            return None;
        }
        session.close_after = None;
        self.set_cleanup_status(host, CleanupStatus::Ending);
        Some(session.clone())
    }

    pub async fn retry_cleanup(&self, host: &str) -> bool {
        let mut state = self.state.lock().await;
        let Some(session) = state
            .sessions
            .get_mut(host)
            .filter(|session| session.retries < CLEANUP_RETRIES)
        else {
            return false;
        };
        session.retries += 1;
        session.close_after = Some(Instant::now() + CLEANUP_RETRY_DELAY);
        self.set_cleanup_status(host, CleanupStatus::Retrying);
        self.save(&state);
        true
    }

    pub async fn begin_close(&self, host: &str, latest_event: Option<String>) -> bool {
        let mut state = self.state.lock().await;
        let Some(session) = state.sessions.get_mut(host) else {
            return false;
        };
        if session.close_attempt.is_some() {
            return true;
        }
        // Keep the original baseline across retries and Hub restarts.
        session.close_attempt = Some(CloseAttempt { latest_event });
        if self.save(&state) {
            return true;
        }
        if let Some(session) = state.sessions.get_mut(host) {
            session.close_attempt = None;
        }
        false
    }

    pub async fn finish_cleanup(&self, host: &str) -> bool {
        let mut state = self.state.lock().await;
        state.sessions.remove(host);
        self.save(&state)
    }

    pub async fn forget(&self, host: &str) {
        let mut state = self.state.lock().await;
        state.sessions.remove(host);
        state
            .launches
            .retain(|_, launch| launch.target.host != host);
        state.pages.retain(|_, page| page.target.host != host);
        self.cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(host);
        self.save(&state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_cleanup_reason_until_the_host_is_idle() {
        let pages = StreamPages::default();
        pages.retain_session("test-host", RetainedReason::ActivityUnconfirmed);
        pages
            .cleanup
            .lock()
            .unwrap()
            .get_mut("test-host")
            .unwrap()
            .1 = Instant::now() - Duration::from_secs(120);
        assert!(matches!(
            pages.cleanup_status("test-host", true),
            Some(Cleanup {
                reason: Some(RetainedReason::ActivityUnconfirmed),
                ..
            })
        ));
        assert!(pages.cleanup_status("test-host", false).is_none());
        assert!(pages.cleanup_status("test-host", true).is_none());
    }

    #[tokio::test]
    async fn expired_game_page_triggers_cleanup_without_a_leave_request() -> Result<()> {
        let pages = StreamPages::default();
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages
            .issue(&target.host, target.app, Some("checkpoint".into()))
            .await?;
        let page = pages.open(target.clone(), Some(&launch)).await?;
        pages.touch(&page, true).await;
        let expires = Instant::now() + PAGE_LIFETIME;

        assert!(pages.due_cleanup(Instant::now()).await.is_empty());
        assert!(pages.due_cleanup(expires).await.is_empty());
        assert!(matches!(
            pages.cleanup_status(&target.host, true),
            Some(Cleanup {
                status: CleanupStatus::Waiting,
                ..
            })
        ));
        let due = expires + CLOSE_GRACE;
        assert_eq!(pages.due_cleanup(due).await, [target.host.clone()]);
        let finished = pages.claim_cleanup(&target.host, due).await.unwrap();
        assert_eq!(finished.target, target);
        assert_eq!(finished.log_checkpoint.as_deref(), Some("checkpoint"));
        assert!(pages.due_cleanup(due).await.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn live_transport_protects_a_page_even_after_its_heartbeat_expires() -> Result<()> {
        let pages = StreamPages::default();
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages.issue(&target.host, target.app, None).await?;
        let page = pages.open(target.clone(), Some(&launch)).await?;
        let transport = pages.attach_transport(&page).await.unwrap();
        pages.touch(&page, true).await;
        let expires = Instant::now() + PAGE_LIFETIME;
        assert!(pages.due_cleanup(expires).await.is_empty());
        pages.leave(&page, true).await;
        assert!(pages.due_cleanup(expires + CLOSE_GRACE).await.is_empty());
        drop(transport);
        assert!(pages.due_cleanup(expires).await.is_empty());
        assert_eq!(
            pages.due_cleanup(expires + CLOSE_GRACE).await,
            [target.host.clone()]
        );
        Ok(())
    }

    #[tokio::test]
    async fn restart_recovers_managed_pages_without_reusing_gateway_stream_ids() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("web-stream-sessions.json");
        let pages = StreamPages::load(path.clone());
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages
            .issue(&target.host, target.app, Some("checkpoint".into()))
            .await?;
        let page = pages.open(target.clone(), Some(&launch)).await?;
        pages.attach_rtc(&page, 42).await;
        drop(pages);

        let pages = StreamPages::load(path.clone());
        assert_eq!(
            pages.transport_host(&page).await.as_deref(),
            Some(target.host.as_str())
        );
        assert!(
            pages
                .expired_rtc(Instant::now() + PAGE_LIFETIME)
                .await
                .is_empty()
        );
        assert!(pages.due_cleanup(Instant::now()).await.is_empty());
        pages.leave(&page, false).await;
        drop(pages);

        let pages = StreamPages::load(path.clone());
        let due = Instant::now() + CLOSE_GRACE;
        let session = pages.claim_cleanup(&target.host, due).await.unwrap();
        assert!(session.recovered);
        assert_eq!(session.target, target);
        assert_eq!(session.log_checkpoint.as_deref(), Some("checkpoint"));
        assert!(pages.finish_cleanup(&target.host).await);
        let pages = StreamPages::load(path);
        assert!(
            pages
                .due_cleanup(Instant::now() + CLOSE_GRACE)
                .await
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn expiry_preserves_a_live_page_and_reopening_cancels_pending_cleanup() -> Result<()> {
        let pages = StreamPages::default();
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages.issue(&target.host, target.app, None).await?;
        let lost = pages.open(target.clone(), Some(&launch)).await?;
        pages.touch(&lost, true).await;
        let closing = pages.open(target.clone(), Some(&launch)).await?;
        let now = Instant::now();
        pages.state.lock().await.pages.get_mut(&lost).unwrap().until = now;
        pages.leave(&closing, false).await;
        pages.touch(&lost, true).await;
        assert!(pages.due_cleanup(now + CLOSE_GRACE).await.is_empty());
        assert!(pages.cleanup_status(&target.host, true).is_none());

        let other = pages.open(target.clone(), Some(&launch)).await?;
        pages.state.lock().await.pages.get_mut(&lost).unwrap().until = now;
        assert!(pages.due_cleanup(now).await.is_empty());
        assert!(pages.cleanup_status(&target.host, true).is_none());
        pages.leave(&other, false).await;
        let due = Instant::now() + CLOSE_GRACE;
        assert_eq!(pages.due_cleanup(due).await, [target.host.clone()]);
        pages.open(target.clone(), Some(&launch)).await?;
        assert!(pages.claim_cleanup(&target.host, due).await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn expiry_ignores_untracked_or_unconnected_pages() -> Result<()> {
        let pages = StreamPages::default();
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages.issue(&target.host, target.app, None).await?;
        pages.open(target.clone(), Some(&launch)).await?;
        let untracked = pages.open(target.clone(), None).await?;
        pages.touch(&untracked, true).await;

        let expires = Instant::now() + PAGE_LIFETIME;
        assert!(pages.due_cleanup(expires).await.is_empty());
        assert!(pages.due_cleanup(expires + CLOSE_GRACE).await.is_empty());
        assert!(pages.cleanup_status(&target.host, true).is_none());
        Ok(())
    }
}
