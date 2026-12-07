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

#[derive(Clone, Deserialize, Serialize)]
struct Settings {
    key: [u8; 32],
    start: String,
    stop: String,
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
    fresh: Option<(u128, Mode)>,
}

impl Sample {
    fn mode(&self) -> Option<Mode> {
        self.fresh
            .filter(|(time, _)| epoch_millis().abs_diff(*time) < 4500)
            .map(|(_, mode)| mode)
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
    if now.abs_diff(time) >= 4500 {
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
}

impl AutomaticMouse {
    pub fn load(path: PathBuf) -> anyhow::Result<Self> {
        Ok(Self {
            state: Mutex::new(State {
                settings: config::read_private_json(&path)?.unwrap_or_default(),
                samples: BTreeMap::new(),
            }),
            path,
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

    pub async fn poll(&self, pairing: &Pairing, host: &PublicHost) -> Value {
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
            current.last_poll = Some(Instant::now());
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
            if let Ok(Ok(result)) = result {
                // Sunshine's picker returns the parent directory if the worker
                // has not created its own directory. Do not examine that listing.
                if result["path"]
                    .as_str()
                    .is_some_and(|found| found.eq_ignore_ascii_case(&path))
                {
                    let auth = hmac::Key::new(hmac::HMAC_SHA256, &setting.key);
                    let now = epoch_millis();
                    let newest = result["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|entry| entry["type"] == "file")
                        .filter_map(|entry| report(entry["name"].as_str()?, &auth, now))
                        .max_by_key(|(time, _)| *time);
                    if let Some(newest) = newest {
                        if current.fresh.is_none_or(|(time, _)| newest.0 >= time) {
                            current.fresh = Some(newest);
                        }
                    }
                }
            }
        }
        json!({"enabled": true, "mode": current.mode()})
    }

    // The API holds the Sunshine management lock for this read-modify-write.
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

        let data = pairing
            .management_call(host, Method::GET, "/api/apps", None)
            .await?;
        let (mut entry, index) = desktop(&data)?;
        if update_commands(&mut entry, &setting, enabled)? {
            entry["index"] = json!(index);
            let result = pairing
                .management_call(host, Method::POST, "/api/apps", Some(entry))
                .await?;
            if result["status"].as_bool() != Some(true) {
                return Err(ApiError::upstream("Sunshine 未确认保存自动鼠标"));
            }
        }
        setting.installed = enabled;
        self.save(&host.id, enabled.then_some(setting)).await?;
        Ok(self.status(&host.id))
    }

    async fn save(&self, host: &str, setting: Option<Settings>) -> ApiResult<()> {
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

fn settings(key: [u8; 32]) -> Settings {
    let tag = hex::encode(&key[..8]);
    let script = include_str!("windows_cursor.ps1")
        .replace("@KEY@", &STANDARD.encode(key))
        .replace("@TAG@", &tag);
    let stop = format!(
        "try {{ $s = [Threading.EventWaitHandle]::OpenExisting('Local\\HubCursor-{tag}'); [void]$s.Set(); $s.Dispose() }} catch {{}}"
    );
    Settings {
        key,
        start: powershell(&script),
        stop: powershell(&stop),
        installed: false,
    }
}

fn desktop(data: &Value) -> ApiResult<(Value, usize)> {
    data["apps"]
        .as_array()
        .and_then(|apps| {
            apps.iter().enumerate().find(|(_, entry)| {
                entry["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("desktop"))
            })
        })
        .map(|(index, app)| (app.clone(), index))
        .ok_or_else(|| ApiError::conflict("Sunshine 应用列表中找不到 Desktop"))
}

fn update_commands(entry: &mut Value, setting: &Settings, enabled: bool) -> ApiResult<bool> {
    let stop = json!({"do": "", "undo": setting.stop, "elevated": false});
    let start = json!(setting.start);
    let mut changed = false;
    for (field, command) in [("detached", start), ("prep-cmd", stop)] {
        let object = entry.as_object_mut().expect("Desktop has a name field");
        if !enabled && !object.contains_key(field) {
            continue;
        }
        let values = object.entry(field).or_insert_with(|| json!([]));
        let commands = values
            .as_array_mut()
            .ok_or_else(|| ApiError::upstream("Sunshine Desktop 的命令格式无法识别"))?;
        let len = commands.len();
        let owned = |installed: &Value| {
            if field == "prep-cmd" {
                installed["undo"].as_str() == Some(&setting.stop)
            } else {
                installed == &command
            }
        };
        if enabled {
            if !commands.iter().any(owned) {
                commands.push(command);
            }
        } else {
            commands.retain(|installed| !owned(installed));
        }
        changed |= commands.len() != len;
    }
    Ok(changed)
}
