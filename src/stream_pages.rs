use anyhow::Result;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const CLOSE_GRACE: Duration = Duration::from_secs(5);
const PAGE_LIFETIME: Duration = Duration::from_secs(2 * 60);
const LAUNCH_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const RTC_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const RTC_LEAVE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
pub const CONFIRM_CLOSE_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStatus {
    Waiting,
    Ending,
    Requested,
    Retained,
    Failed,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetainedReason {
    MultipleClients,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub app: u32,
}

struct Page {
    target: Target,
    managed: bool,
    connected: bool,
    until: Instant,
    leaving: bool,
    transport: Arc<()>,
    rtc: Option<(u32, Instant)>,
}

impl Page {
    fn has_transport(&self) -> bool {
        Arc::strong_count(&self.transport) > 1 || self.rtc.is_some()
    }
}

struct WatchedSession {
    target: Target,
    close_after: Option<Instant>,
}

#[derive(Default)]
struct State {
    launches: HashMap<String, (Target, Instant)>,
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
            self.sessions.insert(
                page.target.host.clone(),
                WatchedSession {
                    target: page.target.clone(),
                    close_after: None,
                },
            );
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
        true
    }
}

#[derive(Default)]
pub struct StreamPages {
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
    pub fn cleanup_status(&self, host: &str, busy: bool) -> Option<Cleanup> {
        let mut statuses = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let &(cleanup, since) = statuses.get(host)?;
        match cleanup.status {
            CleanupStatus::Waiting | CleanupStatus::Ending => Some(cleanup),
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

    pub async fn issue(&self, host: &str, app: u32) -> Result<String> {
        let launch = token()?;
        let now = Instant::now();
        let mut state = self.state.lock().await;
        state.launches.retain(|_, (_, until)| *until > now);
        state.launches.insert(
            launch.clone(),
            (
                Target {
                    host: host.to_owned(),
                    app,
                },
                now + LAUNCH_LIFETIME,
            ),
        );
        Ok(launch)
    }

    pub async fn open(&self, target: Target, launch: Option<&str>) -> Result<String> {
        let id = token()?;
        let now = Instant::now();
        let mut state = self.state.lock().await;
        let managed = launch
            .and_then(|launch| state.launches.get(launch))
            .is_some_and(|(issued, until)| *until > now && *issued == target);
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
                connected: false,
                until: now + PAGE_LIFETIME,
                leaving: false,
                transport: Arc::new(()),
                rtc: None,
            },
        );
        Ok(id)
    }

    pub async fn touch(&self, id: &str, connected: bool) {
        let mut state = self.state.lock().await;
        if let Some(page) = state.pages.get_mut(id).filter(|page| !page.leaving) {
            page.until = Instant::now() + PAGE_LIFETIME;
            if connected {
                state.confirm_connection(id);
            }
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
        if let Some(page) = self.state.lock().await.pages.get_mut(id) {
            page.rtc = Some((stream, Instant::now()));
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
            return;
        }
        if let Some(page) = state.pages.remove(id) {
            if state.schedule_if_empty(&page.target.host, now) {
                self.set_cleanup_status(&page.target.host, CleanupStatus::Waiting);
            }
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
        for host in expired {
            if state.schedule_if_empty(&host, now) {
                self.set_cleanup_status(&host, CleanupStatus::Waiting);
            }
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
    pub async fn claim_cleanup(&self, host: &str, now: Instant) -> Option<Target> {
        let mut state = self.state.lock().await;
        let close_after = state.sessions.get(host)?.close_after?;
        if close_after > now {
            return None;
        }
        let session = state.sessions.remove(host)?;
        self.set_cleanup_status(host, CleanupStatus::Ending);
        Some(session.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_cleanup_reason_until_the_host_is_idle() {
        let pages = StreamPages::default();
        pages.retain_session("test-host", RetainedReason::MultipleClients);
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
                reason: Some(RetainedReason::MultipleClients),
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
        let launch = pages.issue(&target.host, target.app).await?;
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
        assert_eq!(finished, target);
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
        let launch = pages.issue(&target.host, target.app).await?;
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
    async fn expiry_preserves_a_live_page_and_reopening_cancels_pending_cleanup() -> Result<()> {
        let pages = StreamPages::default();
        let target = Target {
            host: "test-host".into(),
            app: 456,
        };
        let launch = pages.issue(&target.host, target.app).await?;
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
        let launch = pages.issue(&target.host, target.app).await?;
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
