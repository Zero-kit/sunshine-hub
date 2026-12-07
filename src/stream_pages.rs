use anyhow::Result;
use serde::Serialize;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, MutexGuard};

pub const CLOSE_GRACE: Duration = Duration::from_secs(5);
const PAGE_LIFETIME: Duration = Duration::from_secs(5 * 60);
const LAUNCH_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const CLEANUP_LIFETIME: Duration = Duration::from_secs(90);
const CONFIRM_CLOSE_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStatus {
    Waiting,
    Ending,
    Requested,
    Retained,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub app: u32,
}

struct Page {
    target: Target,
    managed: bool,
    until: Instant,
}

#[derive(Default)]
struct State {
    launches: HashMap<String, (Target, Instant)>,
    pages: HashMap<String, Page>,
    pending: HashMap<String, String>,
}

#[derive(Default)]
pub struct StreamPages {
    state: Mutex<State>,
    // Host listings can read the status while a cleanup holds the page lock.
    cleanup: std::sync::Mutex<HashMap<String, (CleanupStatus, Instant)>>,
}

// Keep the final host operation and the registration of a new page ordered.
pub struct CleanupGuard<'a> {
    _state: MutexGuard<'a, State>,
}

fn token() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(hex::encode(bytes))
}

impl StreamPages {
    pub fn cleanup_status(&self, host: &str, busy: bool) -> Option<CleanupStatus> {
        let statuses = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let &(status, since) = statuses.get(host)?;
        if since.elapsed() >= CLEANUP_LIFETIME {
            return None;
        }
        match status {
            CleanupStatus::Waiting | CleanupStatus::Ending => Some(status),
            _ if !busy => None,
            CleanupStatus::Requested if since.elapsed() >= CONFIRM_CLOSE_WAIT => {
                Some(CleanupStatus::Retained)
            }
            _ => Some(status),
        }
    }

    pub fn set_cleanup_status(&self, host: &str, status: CleanupStatus) {
        let mut statuses = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        statuses.retain(|_, (_, since)| since.elapsed() < CLEANUP_LIFETIME);
        statuses.insert(host.to_owned(), (status, Instant::now()));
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
        state.pages.retain(|_, page| page.until > now);
        state.pending.remove(&target.host);
        self.cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&target.host);
        state.pages.insert(
            id.clone(),
            Page {
                target,
                managed,
                until: now + PAGE_LIFETIME,
            },
        );
        Ok(id)
    }

    pub async fn touch(&self, id: &str) {
        if let Some(page) = self.state.lock().await.pages.get_mut(id) {
            page.until = Instant::now() + PAGE_LIFETIME;
        }
    }

    pub async fn leave(&self, id: &str, connected: bool) -> Option<Target> {
        let mut state = self.state.lock().await;
        let page = state.pages.remove(id)?;
        let now = Instant::now();
        if !connected
            || !page.managed
            || page.until <= now
            || state
                .pages
                .values()
                .any(|other| other.until > now && other.target.host == page.target.host)
        {
            return None;
        }
        state
            .pending
            .insert(page.target.host.clone(), id.to_owned());
        self.set_cleanup_status(&page.target.host, CleanupStatus::Waiting);
        Some(page.target)
    }

    pub async fn claim_cleanup(&self, host: &str, id: &str) -> Option<CleanupGuard<'_>> {
        let mut state = self.state.lock().await;
        if state.pending.get(host).is_some_and(|pending| pending == id) {
            state.pending.remove(host);
            self.set_cleanup_status(host, CleanupStatus::Ending);
            Some(CleanupGuard { _state: state })
        } else {
            None
        }
    }
}
