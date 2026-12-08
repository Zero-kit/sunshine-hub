use crate::{
    api::{ApiError, ApiResult},
    config,
    discovery::PublicHost,
    pairing::Pairing,
    web_stream,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Method;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const REPORT_MAX_AGE_MS: u128 = 4500;

#[derive(Clone, Deserialize, Serialize)]
struct Settings {
    key: [u8; 32],
    start: String,
    stop: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous_starts: Vec<String>,
    #[serde(default)]
    installed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Desktop,
    Game,
    Unknown,
}

#[derive(Default)]
struct Sample {
    last_poll: Option<Instant>,
    latest: Option<(u128, Mode)>,
    checked_at: Option<Instant>,
}

impl Sample {
    fn report(&self) -> Option<(u128, Mode)> {
        self.latest
            .filter(|(time, _)| epoch_millis().abs_diff(*time) < REPORT_MAX_AGE_MS)
    }

    fn mode(&self) -> Option<Mode> {
        self.report().map(|(_, mode)| mode)
    }

    fn observe(&mut self, report: Option<(u128, Mode)>, started_at: Instant) {
        self.checked_at = None;
        if let Some(report) =
            report.filter(|(time, _)| self.latest.is_none_or(|(last, _)| *time >= last))
        {
            self.latest = Some(report);
            self.checked_at = Some(started_at);
        }
    }

    fn response(&self, requested_at: Instant) -> Value {
        let report = self.report();
        let checked_before_request_ms =
            self.checked_at
                .filter(|_| report.is_some())
                .map(|checked_at| {
                    requested_at
                        .saturating_duration_since(checked_at)
                        .as_millis()
                });
        json!({"enabled": true, "mode": report.map(|(_, mode)| mode),
            "sample_at": report.map(|(time, _)| time),
            "checked_before_request_ms": checked_before_request_ms})
    }
}

fn epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn report(name: &str, key: &hmac::Key, now: u128) -> Option<(u128, Mode)> {
    let (body, signature) = name.strip_suffix(".state")?.rsplit_once('_')?;
    let mut tag = [0; 32];
    hex::decode_to_slice(signature, &mut tag).ok()?;
    hmac::verify(key, body.as_bytes(), &tag).ok()?;
    let (time, mode) = body.split_once('_')?;
    let time: u128 = time.parse().ok()?;
    if now.abs_diff(time) >= REPORT_MAX_AGE_MS {
        return None;
    }
    let mode = match mode {
        "desktop" => Mode::Desktop,
        "game" => Mode::Game,
        "unknown" => Mode::Unknown,
        _ => return None,
    };
    Some((time, mode))
}

type CursorSample = Arc<tokio::sync::Mutex<Sample>>;

#[derive(Default)]
struct State {
    settings: BTreeMap<String, Settings>,
    samples: BTreeMap<String, CursorSample>,
}

pub struct AutomaticMouse {
    path: PathBuf,
    state: Mutex<State>,
    save_lock: tokio::sync::Mutex<()>,
}

impl AutomaticMouse {
    pub fn load(path: PathBuf) -> anyhow::Result<Self> {
        Ok(Self {
            state: Mutex::new(State {
                settings: config::read_private_json(&path)?.unwrap_or_default(),
                samples: BTreeMap::new(),
            }),
            path,
            save_lock: Default::default(),
        })
    }

    pub fn status(&self, host: &str) -> Value {
        let state = self.state.lock().unwrap();
        let enabled = state
            .settings
            .get(host)
            .is_some_and(|settings| settings.installed);
        let mode = state
            .samples
            .get(host)
            .and_then(|sample| sample.try_lock().ok()?.mode());
        json!({"enabled": enabled, "mode": mode})
    }

    pub fn enabled(&self, host: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .settings
            .get(host)
            .is_some_and(|setting| setting.installed)
    }

    pub async fn forget(&self, host: &str) -> ApiResult<()> {
        let setting = self.state.lock().unwrap().settings.get(host).cloned();
        if let Some(mut setting) = setting.filter(|setting| setting.installed) {
            // Retain the previous command identity so a later setup can reuse or remove it.
            setting.installed = false;
            self.save(host, Some(setting)).await?;
        }
        Ok(())
    }

    pub async fn poll(&self, pairing: &Pairing, host: &PublicHost) -> Value {
        let requested_at = Instant::now();
        let (setting, sample) = {
            let mut state = self.state.lock().unwrap();
            let Some(setting) = state
                .settings
                .get(&host.id)
                .filter(|setting| setting.installed)
                .cloned()
            else {
                return json!({"enabled": false, "mode": null});
            };
            let sample = Arc::clone(state.samples.entry(host.id.clone()).or_default());
            (setting, sample)
        };
        let mut current = sample.lock().await;
        if current
            .last_poll
            .is_none_or(|time| time.elapsed() >= Duration::from_millis(100))
        {
            let started_at = Instant::now();
            current.last_poll = Some(started_at);
            // An interrupted or failed check must leave only the cached report.
            current.checked_at = None;
            let path = state_directory(&setting.key);
            let uri = format!(
                "/api/browse?type=file&path={}",
                utf8_percent_encode(&path, NON_ALPHANUMERIC)
            );
            let result = tokio::time::timeout(
                Duration::from_millis(900),
                pairing.management_call(host, Method::GET, &uri, None),
            )
            .await;
            let latest = result.ok().and_then(Result::ok).and_then(|result| {
                // Sunshine's picker returns the parent directory if the worker
                // has not created its own directory. Do not examine that listing.
                if result["path"]
                    .as_str()
                    .is_some_and(|found| found.eq_ignore_ascii_case(&path))
                {
                    let auth = hmac::Key::new(hmac::HMAC_SHA256, &setting.key);
                    let now = epoch_millis();
                    result["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|entry| entry["type"] == "file")
                        .filter_map(|entry| report(entry["name"].as_str()?, &auth, now))
                        .max_by_key(|(time, _)| *time)
                } else {
                    None
                }
            });
            current.observe(latest, started_at);
        }
        current.response(requested_at)
    }

    // The API holds the host lock for this read-modify-write.
    pub async fn configure(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        enabled: bool,
    ) -> ApiResult<Value> {
        let existing = self.state.lock().unwrap().settings.get(&host.id).cloned();
        let mut setting = match existing {
            Some(setting) => setting,
            None if !enabled => return Ok(self.status(&host.id)),
            None => {
                let config = pairing
                    .management_call(host, Method::GET, "/api/config", None)
                    .await?;
                if web_stream::host_platform(config["platform"].as_str()) != "windows" {
                    return Err(ApiError::conflict("这台 Sunshine 主机暂不支持自动鼠标"));
                }
                let mut key = [0; 32];
                getrandom::fill(&mut key).map_err(ApiError::internal)?;
                let setting = settings(key);
                // Save the identity first so interrupted writes can be retried or undone.
                self.save(&host.id, Some(setting.clone())).await?;
                setting
            }
        };

        if enabled && setting.upgrade_worker() {
            self.save(&host.id, Some(setting.clone())).await?;
        }
        sync_commands(pairing, host, &setting, enabled, None).await?;
        setting.installed = enabled;
        self.save(&host.id, enabled.then_some(setting)).await?;
        Ok(self.status(&host.id))
    }

    pub async fn prepare_app(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        title: &str,
    ) -> ApiResult<()> {
        let setting = self
            .state
            .lock()
            .unwrap()
            .settings
            .get(&host.id)
            .filter(|setting| setting.installed)
            .cloned();
        if let Some(mut setting) = setting {
            if setting.upgrade_worker() {
                self.save(&host.id, Some(setting.clone())).await?;
            }
            sync_commands(pairing, host, &setting, true, Some(title)).await?;
        }
        Ok(())
    }

    async fn save(&self, host: &str, setting: Option<Settings>) -> ApiResult<()> {
        let _guard = self.save_lock.lock().await;
        let mut next = self.state.lock().unwrap().settings.clone();
        match setting {
            Some(setting) => {
                next.insert(host.to_owned(), setting);
            }
            None => {
                next.remove(host);
            }
        }
        let next = config::persist(self.path.clone(), next)
            .await
            .map_err(ApiError::internal)?;
        let mut state = self.state.lock().unwrap();
        state.settings = next;
        state.samples.remove(host);
        Ok(())
    }
}

fn powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {}",
        STANDARD.encode(bytes)
    )
}

fn state_directory(key: &[u8; 32]) -> String {
    format!(
        "C:\\Users\\Public\\Documents\\HubCursor-{}",
        hex::encode(&key[..8])
    )
}

fn start_command(key: &[u8; 32]) -> String {
    let tag = hex::encode(&key[..8]);
    let script = include_str!("windows_cursor.ps1")
        .replace("@KEY@", &STANDARD.encode(key))
        .replace("@TAG@", &tag);
    powershell(&script)
}

fn settings(key: [u8; 32]) -> Settings {
    let tag = hex::encode(&key[..8]);
    let stop = format!(
        "try {{ $s = [Threading.EventWaitHandle]::OpenExisting('Local\\HubCursor-{tag}'); [void]$s.Set(); $s.Dispose() }} catch {{}}"
    );
    Settings {
        key,
        start: start_command(&key),
        stop: powershell(&stop),
        previous_starts: Vec::new(),
        installed: false,
    }
}

impl Settings {
    fn upgrade_worker(&mut self) -> bool {
        let current = start_command(&self.key);
        if self.start == current {
            return false;
        }
        let previous = std::mem::replace(&mut self.start, current);
        if !self.previous_starts.contains(&previous) {
            self.previous_starts.push(previous);
        }
        true
    }
}

async fn sync_commands(
    pairing: &Pairing,
    host: &PublicHost,
    setting: &Settings,
    enabled: bool,
    title: Option<&str>,
) -> ApiResult<()> {
    let mut writes = 0;
    let mut limit = None;
    loop {
        let data = pairing
            .management_call(host, Method::GET, "/api/apps", None)
            .await?;
        let mut apps = data["apps"]
            .as_array()
            .ok_or_else(|| ApiError::upstream("Sunshine 未返回应用列表"))?
            .clone();
        let max_writes = *limit.get_or_insert(apps.len());
        let mut changes = Vec::new();
        for (index, entry) in apps.iter_mut().enumerate() {
            if title.is_some_and(|title| entry["name"].as_str() != Some(title)) {
                continue;
            }
            if update_commands(entry, setting, enabled)? {
                entry["index"] = json!(index);
                changes.push(entry);
            }
        }
        let Some(entry) = changes.first() else {
            return Ok(());
        };
        if writes >= max_writes {
            return Err(ApiError::conflict(
                "Sunshine 应用列表已变化，请重试自动鼠标设置",
            ));
        }
        let result = pairing
            .management_call(host, Method::POST, "/api/apps", Some((*entry).clone()))
            .await?;
        if result["status"].as_bool() != Some(true) {
            return Err(ApiError::upstream("Sunshine 未确认保存自动鼠标"));
        }
        if changes.len() == 1 {
            return Ok(());
        }
        // Sunshine sorts its applications after each save, so the indexes must be read again.
        writes += 1;
    }
}

fn update_commands(entry: &mut Value, setting: &Settings, enabled: bool) -> ApiResult<bool> {
    let stop = json!({"do": "", "undo": setting.stop, "elevated": false});
    let start = json!(setting.start);
    let mut changed = false;
    for (field, command) in [("detached", start), ("prep-cmd", stop)] {
        let object = entry
            .as_object_mut()
            .ok_or_else(|| ApiError::upstream("Sunshine 返回的应用无法编辑"))?;
        if !enabled && !object.contains_key(field) {
            continue;
        }
        let values = object.entry(field).or_insert_with(|| json!([]));
        let commands = values
            .as_array_mut()
            .ok_or_else(|| ApiError::upstream("Sunshine 应用的命令格式无法识别"))?;
        let len = commands.len();
        let owned = |installed: &Value| {
            if field == "prep-cmd" {
                installed["undo"].as_str() == Some(&setting.stop)
            } else {
                installed == &command
                    || installed.as_str().is_some_and(|line| {
                        setting
                            .previous_starts
                            .iter()
                            .any(|previous| previous == line)
                    })
            }
        };
        if enabled {
            if field == "detached" {
                // Swap exactly our old worker, preserving any existing launch commands.
                commands.retain(|entry| entry == &command || !owned(entry));
                changed |= commands.len() != len;
            }
            if !commands.iter().any(|entry| {
                if field == "detached" {
                    entry == &command
                } else {
                    owned(entry)
                }
            }) {
                commands.push(command);
            }
        } else {
            commands.retain(|installed| !owned(installed));
        }
        changed |= commands.len() != len;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_hosts_keep_both_settings_and_forgetting_preserves_command_ownership() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("automatic-mouse.json");
        let mouse = AutomaticMouse::load(path.clone()).unwrap();
        let mut desktop = settings([1; 32]);
        desktop.installed = true;
        let mut laptop = settings([2; 32]);
        laptop.installed = true;
        let (first, second) = tokio::join!(
            mouse.save("desktop", Some(desktop)),
            mouse.save("laptop", Some(laptop))
        );
        first.unwrap();
        second.unwrap();
        mouse.forget("desktop").await.unwrap();
        let restored = AutomaticMouse::load(path).unwrap();
        assert!(!restored.enabled("desktop"));
        assert!(restored.enabled("laptop"));
        assert_eq!(
            restored.state.lock().unwrap().settings["desktop"].key,
            [1; 32]
        );
    }

    #[test]
    fn cached_cursor_reports_retain_the_time_of_the_actual_check() {
        let now = Instant::now();
        let mut sample = Sample::default();
        sample.observe(Some((epoch_millis(), Mode::Desktop)), now);
        let later = now + Duration::from_millis(40);
        assert_eq!(sample.response(now)["checked_before_request_ms"], 0);
        assert_eq!(sample.response(later)["checked_before_request_ms"], 40);
        sample.observe(None, later);
        assert_eq!(sample.response(later)["mode"], "desktop");
        assert!(sample.response(later)["checked_before_request_ms"].is_null());
    }

    #[test]
    fn upgrades_only_the_saved_worker_and_can_remove_both_versions() {
        let mut setting = settings([7; 32]);
        let legacy = "old Hub worker";
        setting.start = legacy.into();
        let before = json!({
            "name": "Example",
            "detached": ["keep.exe", legacy],
            "prep-cmd": [{"do": "prepare", "undo": "undo", "elevated": false}]
        });
        let mut app = before.clone();
        assert!(setting.upgrade_worker());
        assert!(!setting.upgrade_worker());
        assert!(update_commands(&mut app, &setting, true).unwrap());
        assert_eq!(app["detached"], json!(["keep.exe", setting.start]));
        assert_eq!(app["prep-cmd"][0], before["prep-cmd"][0]);
        assert!(!update_commands(&mut app, &setting, true).unwrap());
        app["detached"].as_array_mut().unwrap().push(json!(legacy));
        assert!(update_commands(&mut app, &setting, false).unwrap());
        assert_eq!(app["detached"], json!(["keep.exe"]));
        assert_eq!(app["prep-cmd"], before["prep-cmd"]);
    }
}
