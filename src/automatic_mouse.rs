use crate::{
    api::{ApiError, ApiResult},
    config,
    discovery::PublicHost,
    pairing::Pairing,
    web_stream,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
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

mod commands;

use commands::{acknowledge_cleanup, plain_desktop, sync_commands};

const REPORT_MAX_AGE_MS: u128 = 4500;
const PROBE_START_GRACE: Duration = Duration::from_secs(5);
const STATE_PARENT: &str = "C:\\Users\\Public\\Documents";
const LEGACY_PROBE_VERSION: &str = "hub-cursor-v1";
const NATIVE_PROBE_VERSION: &str = "hub-cursor-v2";
const NATIVE_EXECUTABLE: &str = "cursor-v2.exe";
const WINDOWS_CONSOLE_REVISION: u8 = 1;
#[derive(Clone, Deserialize, Serialize)]
struct Settings {
    key: [u8; 32],
    #[serde(default, skip_serializing_if = "String::is_empty")]
    start: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    stop: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous_starts: Vec<String>,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    windowless: bool,
    #[serde(default)]
    setup_failed: bool,
    #[serde(default)]
    setup_attempt: u64,
    #[serde(default)]
    probe_version: String,
    #[serde(default)]
    console_revision: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_attempt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleanup_apps_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous_bootstraps: Vec<String>,
    #[serde(skip)]
    verified_binary: bool,
    #[serde(skip)]
    legacy_files_present: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Desktop,
    Game,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
enum ProbeVersion {
    #[serde(rename = "hub-cursor-v1")]
    Legacy,
    #[serde(rename = "hub-cursor-v2")]
    Current,
}

#[derive(Clone, Copy)]
struct CursorReport {
    time: u128,
    mode: Mode,
    version: ProbeVersion,
}

#[derive(Default)]
struct Sample {
    last_poll: Option<Instant>,
    latest: Option<CursorReport>,
    checked_at: Option<Instant>,
    windowless: bool,
    setup_failed: bool,
    missing_since: Option<Instant>,
}

impl Sample {
    fn report(&self) -> Option<CursorReport> {
        self.latest
            .filter(|report| epoch_millis().abs_diff(report.time) < REPORT_MAX_AGE_MS)
    }

    fn mode(&self) -> Option<Mode> {
        self.report().map(|report| report.mode)
    }

    fn observe(&mut self, report: Option<CursorReport>, started_at: Instant) {
        self.checked_at = None;
        if let Some(report) = report.filter(|report| {
            self.latest
                .is_none_or(|last| report.version != last.version || report.time >= last.time)
        }) {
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
        json!({"enabled": true, "mode": report.map(|report| report.mode),
            "sample_at": report.map(|report| report.time), "probe_version": report.map(|report| report.version),
            "checked_before_request_ms": checked_before_request_ms, "windowless": self.windowless,
            "setup_failed": self.setup_failed})
    }
}

fn epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn report(name: &str, key: &hmac::Key, now: u128) -> Option<CursorReport> {
    let (body, signature) = name.strip_suffix(".state")?.rsplit_once('_')?;
    let mut tag = [0; 32];
    hex::decode_to_slice(signature, &mut tag).ok()?;
    hmac::verify(key, body.as_bytes(), &tag).ok()?;
    let (observation, version) = match body.strip_prefix("v2_") {
        Some(data) => (data, ProbeVersion::Current),
        None => (body, ProbeVersion::Legacy),
    };
    let (time, mode) = observation.split_once('_')?;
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
    Some(CursorReport {
        time,
        mode,
        version,
    })
}

enum ProbeReport {
    Missing,
    Present(CursorReport),
}

fn read_probe_report(result: &Value, setting: &Settings, setup: Setup) -> Option<ProbeReport> {
    let path = state_directory(&setting.key);
    let found = result["path"].as_str()?.replace('/', "\\");
    let entries = result["entries"].as_array()?;
    if found.eq_ignore_ascii_case(&path) {
        let auth = hmac::Key::new(hmac::HMAC_SHA256, &setting.key);
        let now = epoch_millis();
        let mut legacy: Option<CursorReport> = None;
        let mut current: Option<CursorReport> = None;
        for report in entries
            .iter()
            .filter(|entry| entry["type"] == "file")
            .filter_map(|entry| report(entry["name"].as_str()?, &auth, now))
        {
            let latest = match report.version {
                ProbeVersion::Legacy => &mut legacy,
                ProbeVersion::Current => &mut current,
            };
            if latest.is_none_or(|last| report.time >= last.time) {
                *latest = Some(report);
            }
        }
        // Prefer a usable observation from the new worker while the app still
        // runs the old hooks. An unknown startup sample leaves the old worker in use.
        let use_current = !setting.setup_failed
            && setup != Setup::Failed
            && current.is_some_and(|report| {
                report.mode != Mode::Unknown || setting.windowless || setup == Setup::Ready
            });
        let selected = if use_current {
            current
        } else {
            legacy.or(current)
        };
        Some(selected.map_or(ProbeReport::Missing, ProbeReport::Present))
    } else if found.eq_ignore_ascii_case(STATE_PARENT) {
        // Sunshine lists the parent when the requested probe directory is absent.
        Some(ProbeReport::Missing)
    } else {
        None
    }
}

async fn browse_probe_path(pairing: &Pairing, host: &PublicHost, path: &str) -> Option<Value> {
    let uri = format!(
        "/api/browse?type=file&path={}",
        utf8_percent_encode(path, NON_ALPHANUMERIC)
    );
    tokio::time::timeout(
        Duration::from_millis(900),
        pairing.management_call(host, Method::GET, &uri, None),
    )
    .await
    .ok()?
    .ok()
}

async fn probe_files(pairing: &Pairing, host: &PublicHost, setting: &Settings) -> Option<Value> {
    browse_probe_path(pairing, host, &state_directory(&setting.key)).await
}

fn probe_entries<'a>(result: &'a Value, setting: &Settings) -> Option<&'a [Value]> {
    let path = state_directory(&setting.key);
    if !result["path"]
        .as_str()
        .is_some_and(|found| found.replace('/', "\\").eq_ignore_ascii_case(&path))
    {
        return None;
    }
    Some(result["entries"].as_array()?.as_slice())
}

fn has_file(entries: &[Value], name: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry["type"] == "file" && entry["name"] == name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setup {
    Pending,
    Ready,
    Failed,
}

fn probe_setup(entries: &[Value], setting: &Settings) -> Setup {
    let prepared = has_file(entries, &setup_file(setting, "ready"));
    if has_file(entries, &setup_file(setting, "failed"))
        || ((prepared || setting.setup_attempt == 0)
            && has_file(entries, &fault_file(&setting.key)))
    {
        Setup::Failed
    } else if prepared
        || (setting.setup_attempt == 0
            && has_file(entries, &ready_file(&setting.key, NATIVE_PROBE_VERSION)))
    {
        Setup::Ready
    } else {
        Setup::Pending
    }
}

// The installer signs the local ProgramData path. The folder and executable
// names remain derived from the host's key, including for older installations.
fn program_data(entries: &[Value], key: &[u8; 32]) -> Option<String> {
    let auth = hmac::Key::new(hmac::HMAC_SHA256, key);
    entries
        .iter()
        .filter(|entry| entry["type"] == "file")
        .find_map(|entry| {
            let name = entry["name"].as_str()?.strip_suffix(".root")?;
            let (body, signature) = name.rsplit_once('_')?;
            let path = String::from_utf8(URL_SAFE_NO_PAD.decode(body.strip_prefix("root_")?).ok()?)
                .ok()?;
            hmac::verify(&auth, body.as_bytes(), &hex::decode(signature).ok()?).ok()?;
            let bytes = path.as_bytes();
            (bytes.first()?.is_ascii_alphabetic()
                && bytes.get(1..3) == Some(b":\\")
                && !path.chars().any(char::is_control))
            .then_some(path)
        })
}

async fn probe_binary(
    pairing: &Pairing,
    host: &PublicHost,
    setting: &Settings,
    entries: &[Value],
) -> Option<ProbeBinaries> {
    let root = program_data(entries, &setting.key).unwrap_or_else(|| r"C:\ProgramData".into());
    let folder = format!(
        r"{}\{}",
        root.trim_end_matches('\\'),
        native_folder(&setting.key)
    );
    let files = browse_probe_path(pairing, host, &folder).await?;
    let found = files["path"].as_str()?.replace('/', "\\");
    if found.eq_ignore_ascii_case(&folder) {
        let entries = files["entries"].as_array()?;
        return Some(ProbeBinaries {
            current: has_file(entries, NATIVE_EXECUTABLE),
            legacy: has_file(entries, "cursor.exe"),
        });
    }
    // Sunshine returns an existing parent when a requested directory is gone.
    found
        .eq_ignore_ascii_case(&root)
        .then_some(ProbeBinaries::default())
}

#[derive(Default)]
struct ProbeBinaries {
    current: bool,
    legacy: bool,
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
        let mut settings: BTreeMap<String, Settings> =
            config::read_private_json(&path)?.unwrap_or_default();
        for setting in settings.values_mut() {
            if setting.probe_version.is_empty() || setting.probe_version == LEGACY_PROBE_VERSION {
                setting.legacy_attempt = Some(setting.setup_attempt);
                setting.probe_version = NATIVE_PROBE_VERSION.into();
                setting.windowless = false;
                setting.setup_failed = false;
                setting.setup_attempt = 0;
            } else if setting.probe_version == NATIVE_PROBE_VERSION
                && setting.console_revision < WINDOWS_CONSOLE_REVISION
            {
                // Rebuild the installed launcher the next time Sunshine starts an app.
                setting.windowless = false;
                setting.setup_failed = false;
                setting.setup_attempt += 1;
            }
            setting.console_revision = WINDOWS_CONSOLE_REVISION;
        }
        Ok(Self {
            state: Mutex::new(State {
                settings,
                samples: BTreeMap::new(),
            }),
            path,
            save_lock: Default::default(),
        })
    }

    pub fn status(&self, host: &str) -> Value {
        let state = self.state.lock().unwrap();
        let setting = state
            .settings
            .get(host)
            .filter(|settings| settings.installed);
        let sample = state
            .samples
            .get(host)
            .and_then(|sample| sample.try_lock().ok());
        let mode = sample.as_ref().and_then(|sample| sample.mode());
        let windowless = setting.is_some_and(|settings| settings.windowless)
            || sample.as_ref().is_some_and(|sample| sample.windowless);
        let failed = setting.is_some_and(|settings| settings.setup_failed)
            || sample.as_ref().is_some_and(|sample| sample.setup_failed);
        json!({"enabled": setting.is_some(), "mode": mode, "windowless": windowless && !failed,
            "setup_failed": failed})
    }

    pub async fn checked_status(&self, pairing: &Pairing, host: &PublicHost) -> Value {
        let mut status = self.status(&host.id);
        let setting = self.state.lock().unwrap().settings.get(&host.id).cloned();
        if let Some(setting) = setting.filter(|setting| setting.installed && !setting.setup_failed)
        {
            if let Some(files) = probe_files(pairing, host, &setting).await {
                let entries = probe_entries(&files, &setting).unwrap_or_default();
                let setup = probe_setup(entries, &setting);
                let ready = setting.windowless || setup == Setup::Ready;
                if setup == Setup::Failed
                    || (ready
                        && probe_binary(pairing, host, &setting, entries)
                            .await
                            .is_some_and(|files| !files.current))
                {
                    status["setup_failed"] = json!(true);
                    status["windowless"] = json!(false);
                } else if ready && status["setup_failed"] != true {
                    status["windowless"] = json!(true);
                }
            }
        }
        status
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
            let files = probe_files(pairing, host, &setting).await;
            let setup = files.as_ref().map(|files| {
                probe_setup(probe_entries(files, &setting).unwrap_or_default(), &setting)
            });
            let report = files
                .as_ref()
                .zip(setup)
                .and_then(|(files, setup)| read_probe_report(files, &setting, setup));
            if matches!(report, Some(ProbeReport::Missing)) {
                current.missing_since.get_or_insert(started_at);
            } else {
                current.missing_since = None;
            }
            if let Some(setup) = setup {
                let failed = setting.setup_failed || setup == Setup::Failed;
                let missing = current.missing_since.is_some_and(|time| {
                    started_at.saturating_duration_since(time) >= PROBE_START_GRACE
                });
                let upgrading = setting.legacy_attempt.is_some() && !setting.windowless;
                // Give an existing worker time to report when the new installer fails.
                current.setup_failed = missing || (failed && !upgrading);
                current.windowless =
                    !failed && !missing && (setting.windowless || setup == Setup::Ready);
            }
            let latest = match report {
                Some(ProbeReport::Present(report)) => Some(report),
                _ => None,
            };
            if current.setup_failed {
                current.latest = None;
                current.checked_at = None;
            } else {
                current.observe(latest, started_at);
            }
        }
        current.response(requested_at)
    }

    pub async fn empty_desktop_missing_probe(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        title: &str,
    ) -> ApiResult<bool> {
        let setting = self.state.lock().unwrap().settings.get(&host.id).cloned();
        let Some(setting) = setting.filter(|setting| setting.installed && !setting.setup_failed)
        else {
            return Ok(false);
        };
        let Some(files) = probe_files(pairing, host, &setting).await else {
            return Ok(false);
        };
        let setup = probe_setup(
            probe_entries(&files, &setting).unwrap_or_default(),
            &setting,
        );
        if setup == Setup::Failed
            || !matches!(
                read_probe_report(&files, &setting, setup),
                Some(ProbeReport::Missing)
            )
        {
            return Ok(false);
        }
        let data = pairing
            .management_call(host, Method::GET, "/api/apps", None)
            .await?;
        let Some(apps) = data["apps"].as_array() else {
            return Ok(false);
        };
        let mut matches = apps.iter().filter(|app| app["name"] == title);
        let Some(desktop) = matches.next().filter(|_| matches.next().is_none()) else {
            return Ok(false);
        };
        if !plain_desktop(desktop, &setting) {
            return Ok(false);
        }
        if desktop["exclude-global-prep-cmd"].as_bool() != Some(true) {
            let config = pairing
                .management_call(host, Method::GET, "/api/config", None)
                .await?;
            if !config["global_prep_cmd"].is_null()
                && !config["global_prep_cmd"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                && !config["global_prep_cmd"].as_str().is_some_and(|value| {
                    value.trim().is_empty()
                        || serde_json::from_str::<Vec<Value>>(value)
                            .is_ok_and(|commands| commands.is_empty())
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // The API holds the host lock for this read-modify-write.
    pub async fn configure(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        enabled: bool,
        retry: bool,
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

        if retry {
            setting.retry();
            // Keep the new attempt's identity even if only some apps are updated.
            self.save(&host.id, Some(setting.clone())).await?;
        } else if enabled {
            self.refresh_setup(pairing, host, &mut setting).await;
        }
        if enabled {
            self.prepare_cleanup_watcher(pairing, host, &mut setting)
                .await?;
        }
        sync_commands(pairing, host, &setting, enabled, None).await?;
        setting.installed = enabled;
        self.save(&host.id, Some(setting.clone())).await?;
        self.signal_cleanup(pairing, host, &setting).await;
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
            let change = self.refresh_setup(pairing, host, &mut setting).await;
            if change {
                self.apply_setup_change(pairing, host, &setting).await?;
                if !setting.windowless {
                    return Ok(());
                }
            }
            self.prepare_cleanup_watcher(pairing, host, &mut setting)
                .await?;
            sync_commands(pairing, host, &setting, true, Some(title)).await?;
        }
        Ok(())
    }

    pub fn setup_pending(&self, host: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .settings
            .get(host)
            .is_some_and(|setting| {
                setting.installed
                    && !setting.setup_failed
                    && (!setting.windowless || setting.cleanup_apps_file.is_some())
            })
    }

    // The API holds the host lock and has checked that Sunshine is idle.
    pub async fn finish_setup(&self, pairing: &Pairing, host: &PublicHost) -> ApiResult<()> {
        let setting = self
            .state
            .lock()
            .unwrap()
            .settings
            .get(&host.id)
            .filter(|setting| {
                setting.installed
                    && !setting.setup_failed
                    && (!setting.windowless || setting.cleanup_apps_file.is_some())
            })
            .cloned();
        if let Some(mut setting) = setting {
            if self.refresh_setup(pairing, host, &mut setting).await {
                self.apply_setup_change(pairing, host, &setting).await?;
            } else if setting.windowless && setting.verified_binary {
                if setting.legacy_files_present {
                    self.signal_cleanup(pairing, host, &setting).await;
                } else {
                    setting.cleanup_apps_file = None;
                    self.save(&host.id, Some(setting)).await?;
                }
            }
        }
        Ok(())
    }

    async fn apply_setup_change(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        setting: &Settings,
    ) -> ApiResult<()> {
        if !setting.windowless {
            // Preserve the attempt identity even if only some writes succeed.
            self.save(&host.id, Some(setting.clone())).await?;
        }
        sync_commands(pairing, host, setting, true, None).await?;
        if setting.windowless {
            // The old binary must stay usable until every app has been migrated.
            self.save(&host.id, Some(setting.clone())).await?;
            self.signal_cleanup(pairing, host, setting).await;
        }
        Ok(())
    }

    async fn prepare_cleanup_watcher(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        setting: &mut Settings,
    ) -> ApiResult<()> {
        if setting.windowless
            || setting.setup_failed
            || setting.legacy_attempt.is_none()
            || setting.cleanup_apps_file.is_some()
        {
            return Ok(());
        }
        if let Ok(config) = pairing
            .management_call(host, Method::GET, "/api/config", None)
            .await
        {
            let path = config["file_apps"]
                .as_str()
                .filter(|path| !path.is_empty())
                .unwrap_or("apps.json");
            setting.remember_bootstrap();
            setting.cleanup_apps_file = Some(path.to_owned());
            self.save(&host.id, Some(setting.clone())).await?;
        }
        Ok(())
    }

    async fn signal_cleanup(&self, pairing: &Pairing, host: &PublicHost, setting: &Settings) {
        if !setting.installed
            || !setting.windowless
            || !setting.legacy_files_present
            || setting.cleanup_apps_file.is_none()
        {
            return;
        }
        if let Err(error) = acknowledge_cleanup(pairing, host, setting).await {
            eprintln!("无法通知 Windows 清理旧自动鼠标探针：{error}");
        }
    }

    async fn refresh_setup(
        &self,
        pairing: &Pairing,
        host: &PublicHost,
        setting: &mut Settings,
    ) -> bool {
        setting.verified_binary = false;
        setting.legacy_files_present = false;
        if setting.setup_failed {
            return false;
        }
        let Some(files) = probe_files(pairing, host, setting).await else {
            return false;
        };
        let entries = probe_entries(&files, setting).unwrap_or_default();
        match probe_setup(entries, setting) {
            Setup::Failed => {
                setting.setup_failed = true;
                setting.windowless = false;
                return true;
            }
            Setup::Pending if !setting.windowless => return false,
            _ => {}
        }
        match probe_binary(pairing, host, setting, entries).await {
            Some(files) if !files.current => {
                setting.retry();
                true
            }
            Some(files) => {
                setting.verified_binary = true;
                setting.legacy_files_present = files.legacy
                    || entries.iter().any(|entry| {
                        entry["type"] == "file"
                            && entry["name"]
                                .as_str()
                                .is_some_and(|name| legacy_marker(name, &setting.key))
                    });
                let changed = !setting.windowless;
                setting.windowless = true;
                changed
            }
            None => false,
        }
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

fn state_directory(key: &[u8; 32]) -> String {
    format!("{STATE_PARENT}\\HubCursor-{}", hex::encode(&key[..8]))
}

fn ready_file(key: &[u8; 32], version: &str) -> String {
    format!("{version}_{}.ready", sign(key, version))
}

fn setup_file(setting: &Settings, status: &str) -> String {
    let name = format!("{NATIVE_PROBE_VERSION}-{}-{status}", setting.setup_attempt);
    signed_setup_file(&setting.key, &name)
}

fn signed_setup_file(key: &[u8; 32], name: &str) -> String {
    format!("{name}_{}.setup", sign(key, name))
}

fn fault_file(key: &[u8; 32]) -> String {
    signed_setup_file(key, "hub-cursor-v2-fault")
}

fn legacy_marker(name: &str, key: &[u8; 32]) -> bool {
    if name == ready_file(key, LEGACY_PROBE_VERSION) {
        return true;
    }
    if let Some((body, signature)) = name.strip_suffix(".setup").and_then(|s| s.rsplit_once('_')) {
        let owned_name = body == "hub-cursor-v1-fault"
            || body.strip_prefix("hub-cursor-v1-").is_some_and(|rest| {
                rest.split_once('-').is_some_and(|(attempt, status)| {
                    attempt.parse::<u64>().is_ok() && matches!(status, "ready" | "failed")
                })
            });
        return owned_name && signature.eq_ignore_ascii_case(&sign(key, body));
    }
    name.split_once('_')
        .and_then(|(time, _)| time.parse().ok())
        .is_some_and(|time| report(name, &hmac::Key::new(hmac::HMAC_SHA256, key), time).is_some())
}

fn sign(key: &[u8; 32], message: &str) -> String {
    hex::encode(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), message.as_bytes()).as_ref())
}

fn native_folder(key: &[u8; 32]) -> String {
    let id = sign(key, "hub-cursor-v1-install-directory");
    format!("SunshineHubCursor-{}", &id[..32])
}

fn settings(key: [u8; 32]) -> Settings {
    Settings {
        key,
        start: String::new(),
        stop: String::new(),
        previous_starts: Vec::new(),
        installed: false,
        windowless: false,
        setup_failed: false,
        setup_attempt: 0,
        probe_version: NATIVE_PROBE_VERSION.into(),
        console_revision: WINDOWS_CONSOLE_REVISION,
        legacy_attempt: None,
        cleanup_apps_file: None,
        previous_bootstraps: Vec::new(),
        verified_binary: false,
        legacy_files_present: false,
    }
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

    #[tokio::test]
    async fn an_installed_probe_rebuilds_once_for_the_new_console_lifecycle() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("automatic-mouse.json");
        let mut old = settings([3; 32]);
        old.installed = true;
        old.windowless = true;
        old.console_revision = 0;
        config::persist(path.clone(), BTreeMap::from([("desktop", old)]))
            .await
            .unwrap();

        let mouse = AutomaticMouse::load(path.clone()).unwrap();
        let upgraded = mouse.state.lock().unwrap().settings["desktop"].clone();
        assert!(!upgraded.windowless);
        assert_eq!(upgraded.setup_attempt, 1);
        assert_eq!(upgraded.console_revision, WINDOWS_CONSOLE_REVISION);

        config::persist(path.clone(), BTreeMap::from([("desktop", upgraded)]))
            .await
            .unwrap();
        let restarted = AutomaticMouse::load(path).unwrap();
        assert_eq!(
            restarted.state.lock().unwrap().settings["desktop"].setup_attempt,
            1
        );
    }

    #[test]
    fn cached_cursor_reports_retain_the_time_of_the_actual_check() {
        let now = Instant::now();
        let mut sample = Sample::default();
        sample.observe(
            Some(CursorReport {
                time: epoch_millis(),
                mode: Mode::Desktop,
                version: ProbeVersion::Current,
            }),
            now,
        );
        let later = now + Duration::from_millis(40);
        assert_eq!(sample.response(now)["checked_before_request_ms"], 0);
        assert_eq!(sample.response(later)["checked_before_request_ms"], 40);
        sample.observe(None, later);
        assert_eq!(sample.response(later)["mode"], "desktop");
        assert!(sample.response(later)["checked_before_request_ms"].is_null());
    }

    #[test]
    fn reports_from_an_unready_or_failed_upgrade_keep_the_legacy_worker_available() {
        let setting = settings([7; 32]);
        let now = epoch_millis();
        let entry = |body: String| json!({"type": "file", "name": format!("{body}_{}.state", sign(&setting.key, &body))});
        let files = json!({
            "path": state_directory(&setting.key),
            "entries": [entry(format!("{now}_desktop")), entry(format!("v2_{now}_unknown"))]
        });
        for setup in [Setup::Pending, Setup::Failed] {
            assert!(matches!(
                read_probe_report(&files, &setting, setup),
                Some(ProbeReport::Present(CursorReport {
                    version: ProbeVersion::Legacy,
                    mode: Mode::Desktop,
                    ..
                }))
            ));
        }
        assert!(matches!(
            read_probe_report(&files, &setting, Setup::Ready),
            Some(ProbeReport::Present(CursorReport {
                version: ProbeVersion::Current,
                mode: Mode::Unknown,
                ..
            }))
        ));
    }

    #[test]
    fn cleanup_only_recognizes_signed_legacy_cursor_markers() {
        let setting = settings([7; 32]);
        let key = &setting.key;
        let body = "123456_desktop";
        assert!(legacy_marker(&ready_file(key, LEGACY_PROBE_VERSION), key));
        assert!(legacy_marker(
            &signed_setup_file(key, "hub-cursor-v1-2-failed"),
            key
        ));
        assert!(legacy_marker(
            &format!("{body}_{}.state", sign(key, body)),
            key
        ));
        assert!(!legacy_marker(
            &signed_setup_file(&[8; 32], "hub-cursor-v1-2-failed"),
            key
        ));
        assert!(!legacy_marker(&setup_file(&setting, "ready"), key));
        assert!(!legacy_marker(
            &signed_setup_file(key, "hub-cursor-v1-2-custom"),
            key
        ));
        let body = "v2_123456_desktop";
        assert!(!legacy_marker(
            &format!("{body}_{}.state", sign(key, body)),
            key
        ));
    }
}
