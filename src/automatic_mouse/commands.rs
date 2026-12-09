use super::{
    ApiError, ApiResult, LEGACY_PROBE_VERSION, NATIVE_EXECUTABLE, NATIVE_PROBE_VERSION, Pairing,
    PublicHost, Settings, fault_file, native_folder, ready_file, setup_file, sign,
    signed_setup_file, state_directory,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const POWERSHELL_PREFIX: &str =
    "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand ";
const BOOTSTRAP_PREFIX: &str = concat!(
    "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command ",
    "\"& ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('"
);
const FIRST_BOOTSTRAP: &str = "b7ce2c62bedcfb280e086ef86d17f4a2d8a84b222913d7ec8be77b98a4582742";
const LEGACY_BOOTSTRAP: &str = "004938ad1aa7215bb73fd5a383738eea5c119f386e13114bd513aac8c975c7f8";
const PREVIOUS_NATIVE_BOOTSTRAP: &str =
    "af5e2d40994b8399b1ee2b3b7e0b1d5487abf9ed26b2e0a50a10a80501ee1703";
// SHA-256 of the released Windows probe templates, before inserting their key and tag.
const RELEASED_PROBES: &[&str] = &[
    "059f4e6f7a48192a04e248b6db6e5f6cfa6dc9c268d35f5dee3542b0094ce04d",
    "de7bb57e947c352df2c69f16f68a5bc2fd9d6cf3b21069bd00f5d7b3b2532b0a",
    "af843746fa7dbe04af1b83287dc64a5fde2bf9ba12b2fe52d35b5de68f61db76",
    "ce00c0f410a23e351c2c8e272420fd9dca91d371a89f511aadd48b602b02e8e3",
    "e604e70e0ddaab775d1922a905220a46d3753596518fa311c191df2eba1833c4",
];

fn powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("{POWERSHELL_PREFIX}{}", STANDARD.encode(bytes))
}

struct NativeCommands {
    bootstrap: String,
    start: String,
    start_cleanup: String,
    stop: String,
    stop_migrated: String,
    legacy_executable: String,
    legacy_start: String,
    legacy_stop: String,
}

impl NativeCommands {
    fn new(setting: &Settings) -> Self {
        let key = &setting.key;
        let folder = native_folder(key);
        let migration_proof = sign(key, "hub-cursor-v2-cleanup");
        let source = include_str!("windows_cursor.cs")
            .replace("@KEY@", &STANDARD.encode(key))
            .replace("@TAG@", &hex::encode(&key[..8]))
            .replace("@FAULT@", &fault_file(key))
            .replace("@DIR@", &folder)
            .replace("@MIGRATION_PROOF@", &migration_proof)
            .replace("@READY@", &ready_file(key, NATIVE_PROBE_VERSION))
            .replace("@LEGACY_READY@", &ready_file(key, LEGACY_PROBE_VERSION));
        let script = include_str!("windows_cursor_setup.ps1")
            .replace("@DIR@", &folder)
            .replace("@EXECUTABLE@", NATIVE_EXECUTABLE)
            .replace(
                "@APPS_FILE@",
                &setting
                    .cleanup_apps_file
                    .as_ref()
                    .map(|path| STANDARD.encode(path))
                    .unwrap_or_default(),
            )
            .replace("@STATE@", &state_directory(key))
            .replace("@KEY@", &STANDARD.encode(key))
            .replace("@FAULT@", &fault_file(key))
            .replace("@READY@", &ready_file(key, NATIVE_PROBE_VERSION))
            .replace("@SETUP_READY@", &setup_file(setting, "ready"))
            .replace("@SETUP_FAILED@", &setup_file(setting, "failed"))
            .replace(
                "@REBUILD@",
                if setting.setup_attempt == 0 && setting.cleanup_apps_file.is_none() {
                    "$false"
                } else {
                    "$true"
                },
            )
            .replace("@SOURCE@", source.trim_end());
        // Encode the script as UTF-8 to fit Windows' 32,767-character command line limit.
        let script = script
            .lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with("//") && !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        let executable = format!(r#""$(ProgramData)\{folder}\{NATIVE_EXECUTABLE}""#);
        let legacy_executable = format!(r"\{folder}\cursor.exe");
        let legacy_command = format!(r#""$(ProgramData){legacy_executable}""#);
        Self {
            bootstrap: format!("{BOOTSTRAP_PREFIX}{}'))))\"", STANDARD.encode(script)),
            start: format!("{executable} start"),
            start_cleanup: format!("{executable} start-clean"),
            stop: format!("{executable} stop"),
            stop_migrated: format!("{executable} stop {migration_proof}"),
            legacy_executable: legacy_executable.to_ascii_lowercase(),
            legacy_start: format!("{legacy_command} start"),
            legacy_stop: format!("{legacy_command} stop"),
        }
    }

    fn owns_prep(&self, value: &Value, setting: &Settings) -> bool {
        (value["undo"].as_str() == Some(&self.stop)
            || value["undo"].as_str() == Some(&self.stop_migrated))
            && value["elevated"].as_bool() != Some(true)
            && value["do"].as_str().is_some_and(|start| {
                start.is_empty()
                    || start == self.start
                    || start == self.start_cleanup
                    || start == self.bootstrap
                    || setting.owns_bootstrap(start)
                    || setting.owns_previous_native_bootstrap(start)
            })
    }

    fn owns_legacy_prep(&self, value: &Value, setting: &Settings) -> bool {
        value["undo"].as_str() == Some(&self.legacy_stop)
            && value["elevated"].as_bool() != Some(true)
            && value["do"].as_str().is_some_and(|start| {
                start.is_empty()
                    || start == self.legacy_start
                    || setting.owns_bootstrap(start)
                    || setting.owns_legacy_bootstrap(start)
            })
    }

    fn references_legacy(&self, value: &Value) -> bool {
        match value {
            Value::Array(values) => values.iter().any(|value| self.references_legacy(value)),
            Value::Object(fields) => fields.values().any(|value| self.references_legacy(value)),
            Value::String(text) => text
                .replace('/', "\\")
                .to_ascii_lowercase()
                .contains(&self.legacy_executable),
            _ => false,
        }
    }

    fn app_references_legacy(&self, app: &Value) -> bool {
        ["cmd", "detached", "prep-cmd"]
            .iter()
            .any(|field| self.references_legacy(&app[*field]))
    }

    fn global_references_legacy(&self, config: &Value) -> bool {
        let commands = &config["global_prep_cmd"];
        match commands.as_str() {
            Some(text) if !text.trim().is_empty() => serde_json::from_str::<Value>(text)
                .map_or(true, |value| self.references_legacy(&value)),
            _ => self.references_legacy(commands),
        }
    }
}

fn stop_command(tag: &str) -> String {
    let stop = format!(
        "try {{ $s = [Threading.EventWaitHandle]::OpenExisting('Local\\HubCursor-{tag}'); [void]$s.Set(); $s.Dispose() }} catch {{}}"
    );
    powershell(&stop)
}

impl Settings {
    fn owns_bootstrap(&self, command: &str) -> bool {
        (command.starts_with(BOOTSTRAP_PREFIX) || command.starts_with(POWERSHELL_PREFIX))
            && self
                .previous_bootstraps
                .contains(&hex::encode(Sha256::digest(command.as_bytes())))
    }

    fn owns_legacy_bootstrap(&self, command: &str) -> bool {
        let Some(script) = decode_powershell(command) else {
            return false;
        };
        let key = &self.key;
        let normalized = script
            .replace(&native_folder(key), "@DIR@")
            .replace(&ready_file(key, LEGACY_PROBE_VERSION), "@READY@")
            .replace(&STANDARD.encode(key), "@KEY@")
            .replace(&hex::encode(&key[..8]), "@TAG@");
        if hex::encode(Sha256::digest(normalized.as_bytes())) == FIRST_BOOTSTRAP {
            return true;
        }
        let attempt = self.legacy_attempt.unwrap_or_default();
        let state = state_directory(key).replace(&hex::encode(&key[..8]), "@TAG@");
        // A partial retry can leave the current and initial installers on different apps.
        [attempt, 0].into_iter().any(|attempt| {
            let normalized = normalized
                .replace(&format!("$state = '{state}'"), "$state = '@STATE@'")
                .replace(&signed_setup_file(key, "hub-cursor-v1-fault"), "@FAULT@")
                .replace(
                    &signed_setup_file(key, &format!("hub-cursor-v1-{attempt}-ready")),
                    "@SETUP_READY@",
                )
                .replace(
                    &signed_setup_file(key, &format!("hub-cursor-v1-{attempt}-failed")),
                    "@SETUP_FAILED@",
                )
                .replace("if ($false -or ", "if (@REBUILD@ -or ")
                .replace("if ($true -or ", "if (@REBUILD@ -or ");
            hex::encode(Sha256::digest(normalized.as_bytes())) == LEGACY_BOOTSTRAP
        })
    }

    fn owns_previous_native_bootstrap(&self, command: &str) -> bool {
        let Some(encoded) = command
            .strip_prefix(BOOTSTRAP_PREFIX)
            .and_then(|command| command.strip_suffix("'))))\""))
        else {
            return false;
        };
        let Some(script) = STANDARD
            .decode(encoded)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return false;
        };
        let Some(attempt) = script.lines().find_map(|line| {
            line.strip_prefix("$ready = Join-Path $state 'hub-cursor-v2-")?
                .split_once("-ready_")?
                .0
                .parse::<u64>()
                .ok()
        }) else {
            return false;
        };
        let Some(apps_file) = script.lines().find_map(|line| {
            let value = line.strip_prefix("$apps = '")?.strip_suffix('\'')?;
            STANDARD.decode(value).ok().map(|_| line)
        }) else {
            return false;
        };
        let key = &self.key;
        let normalized = script
            .replace(
                &format!("$state = '{}'", state_directory(key)),
                "$state = '@STATE@'",
            )
            .replace(apps_file, "$apps = '@APPS_FILE@'")
            .replace(&native_folder(key), "@DIR@")
            .replace(&ready_file(key, NATIVE_PROBE_VERSION), "@READY@")
            .replace(&ready_file(key, LEGACY_PROBE_VERSION), "@LEGACY_READY@")
            .replace(&fault_file(key), "@FAULT@")
            .replace(
                &signed_setup_file(key, &format!("hub-cursor-v2-{attempt}-ready")),
                "@SETUP_READY@",
            )
            .replace(
                &signed_setup_file(key, &format!("hub-cursor-v2-{attempt}-failed")),
                "@SETUP_FAILED@",
            )
            .replace(&sign(key, "hub-cursor-v2-cleanup"), "@MIGRATION_PROOF@")
            .replace(&STANDARD.encode(key), "@KEY@")
            .replace(&hex::encode(&key[..8]), "@TAG@")
            .replace("if ($false -or ", "if (@REBUILD@ -or ")
            .replace("if ($true -or ", "if (@REBUILD@ -or ");
        hex::encode(Sha256::digest(normalized.as_bytes())) == PREVIOUS_NATIVE_BOOTSTRAP
    }

    pub(super) fn remember_bootstrap(&mut self) {
        let old = NativeCommands::new(self);
        self.previous_bootstraps
            .push(hex::encode(Sha256::digest(old.bootstrap.as_bytes())));
    }

    pub(super) fn retry(&mut self) {
        self.remember_bootstrap();
        self.setup_attempt += 1;
        self.windowless = false;
        self.setup_failed = false;
        self.verified_binary = false;
    }

    fn owns_start(&self, value: &Value) -> bool {
        value.as_str().is_some_and(|line| {
            (!self.start.is_empty() && line == self.start)
                || self.previous_starts.iter().any(|old| old == line)
        })
    }

    fn owns_stop(&self, value: &Value) -> bool {
        !self.stop.is_empty() && stops_probe(value, &self.stop)
    }
}

fn stops_probe(value: &Value, stop: &str) -> bool {
    (value["do"].is_null() || value["do"].as_str() == Some(""))
        && value["undo"].as_str() == Some(stop)
        && value["elevated"].as_bool() != Some(true)
}

fn released_probe_stop(value: &Value) -> Option<String> {
    let script = decode_powershell(value.as_str()?)?;
    let key_text = script
        .split_once("FromBase64String('")?
        .1
        .split_once('\'')?
        .0;
    let key: [u8; 32] = STANDARD.decode(key_text).ok()?.try_into().ok()?;
    let tag = hex::encode(&key[..8]);
    let source = script
        .replace(key_text, "@KEY@")
        .replace(&tag, "@TAG@")
        .replace("\r\n", "\n");
    let hash = hex::encode(Sha256::digest(source.as_bytes()));
    RELEASED_PROBES
        .contains(&hash.as_str())
        .then(|| stop_command(&tag))
}

fn decode_powershell(command: &str) -> Option<String> {
    let encoded = command.strip_prefix(POWERSHELL_PREFIX)?;
    let bytes = STANDARD.decode(encoded).ok()?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<_> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

pub(super) fn plain_desktop(app: &Value, setting: &Settings) -> bool {
    if !(app["cmd"].is_null() || app["cmd"].as_str() == Some("")) {
        return false;
    }
    let commands = |field: &str| match &app[field] {
        Value::Null => Some([].as_slice()),
        Value::Array(values) => Some(values.as_slice()),
        _ => None,
    };
    let (Some(detached), Some(prep)) = (commands("detached"), commands("prep-cmd")) else {
        return false;
    };
    // A previous Hub installation may have left its own probe hooks. Verify
    // the complete launcher and matching stop command without adopting them.
    let native = NativeCommands::new(setting);
    let previous_stops = detached
        .iter()
        .filter(|value| {
            !setting.owns_start(value)
                && ![&native.start, &native.start_cleanup, &native.legacy_start]
                    .iter()
                    .any(|command| value.as_str() == Some(command))
        })
        .map(released_probe_stop)
        .collect::<Option<Vec<_>>>();
    previous_stops.is_some_and(|previous| {
        prep.iter().all(|value| {
            native.owns_prep(value, setting)
                || native.owns_legacy_prep(value, setting)
                || setting.owns_stop(value)
                || previous.iter().any(|stop| stops_probe(value, stop))
        })
    })
}

pub(super) async fn acknowledge_cleanup(
    pairing: &Pairing,
    host: &PublicHost,
    setting: &Settings,
) -> ApiResult<()> {
    let native = NativeCommands::new(setting);
    let config = pairing
        .management_call(host, Method::GET, "/api/config", None)
        .await?;
    if native.global_references_legacy(&config) {
        return Ok(());
    }
    let data = pairing
        .management_call(host, Method::GET, "/api/apps", None)
        .await?;
    let Some(apps) = data["apps"].as_array() else {
        return Ok(());
    };
    if apps.iter().any(|app| native.app_references_legacy(app)) {
        return Ok(());
    }
    for (index, app) in apps.iter().enumerate() {
        let mut app = app.clone();
        if let Some(command) = app["prep-cmd"].as_array_mut().and_then(|commands| {
            commands
                .iter_mut()
                .find(|command| native.owns_prep(command, setting))
        }) {
            if command["undo"] != native.stop_migrated {
                command["undo"] = json!(native.stop_migrated);
                app["index"] = json!(index);
                pairing
                    .management_call(host, Method::POST, "/api/apps", Some(app))
                    .await?;
            }
            break;
        }
    }
    Ok(())
}

pub(super) async fn sync_commands(
    pairing: &Pairing,
    host: &PublicHost,
    setting: &Settings,
    enabled: bool,
    title: Option<&str>,
) -> ApiResult<()> {
    let native = NativeCommands::new(setting);
    let cleanup = title.is_some()
        && enabled
        && setting.windowless
        && setting.verified_binary
        && setting.legacy_attempt.is_some()
        && setting.legacy_files_present
        // A user can also reference the binary in Sunshine's global commands.
        && pairing
            .management_call(host, Method::GET, "/api/config", None)
            .await
            .ok()
            .is_some_and(|config| !native.global_references_legacy(&config));
    let mut writes = 0;
    let mut limit = None;
    let mut launch_cleanup = None;
    loop {
        let data = pairing
            .management_call(host, Method::GET, "/api/apps", None)
            .await?;
        let apps = data["apps"]
            .as_array()
            .ok_or_else(|| ApiError::upstream("Sunshine 未返回应用列表"))?;
        let max_writes = *limit.get_or_insert(apps.len());
        let start_cleanup = *launch_cleanup.get_or_insert_with(|| {
            cleanup && !apps.iter().any(|app| native.app_references_legacy(app))
        });
        let mut next = None;
        for (index, app) in apps.iter().enumerate() {
            if title.is_some_and(|title| app["name"].as_str() != Some(title)) {
                continue;
            }
            let mut app = app.clone();
            if update_commands(&mut app, setting, &native, enabled, start_cleanup)? {
                app["index"] = json!(index);
                next = Some(app);
                break;
            }
        }
        let Some(entry) = next else {
            return Ok(());
        };
        if writes >= max_writes {
            return Err(ApiError::conflict(
                "Sunshine 应用列表已变化，请重试自动鼠标设置",
            ));
        }
        let result = pairing
            .management_call(host, Method::POST, "/api/apps", Some(entry))
            .await?;
        if result["status"].as_bool() != Some(true) {
            return Err(ApiError::upstream("Sunshine 未确认保存自动鼠标"));
        }
        // Read back the final write too. Cleanup requires the saved application list.
        // Sunshine can sort the applications after every write.
        writes += 1;
    }
}

fn update_commands(
    entry: &mut Value,
    setting: &Settings,
    native: &NativeCommands,
    enabled: bool,
    cleanup: bool,
) -> ApiResult<bool> {
    // A Hub reinstall can leave a probe with a different key in this app.
    // Only remove those hooks when both the released probe and its undo match.
    let stale_hooks = match (entry["detached"].as_array(), entry["prep-cmd"].as_array()) {
        (Some(starts), Some(stops))
            if enabled
                || starts.iter().any(|start| setting.owns_start(start))
                || stops.iter().any(|stop| native.owns_prep(stop, setting)) =>
        {
            starts
                .iter()
                .filter(|start| !setting.owns_start(start))
                .filter_map(|start| {
                    let stop = released_probe_stop(start)?;
                    stops
                        .iter()
                        .any(|entry| stops_probe(entry, &stop))
                        .then(|| (start.clone(), stop))
                })
                .collect::<Vec<_>>()
        }
        _ => Vec::new(),
    };
    let object = entry
        .as_object_mut()
        .ok_or_else(|| ApiError::upstream("Sunshine 返回的应用无法编辑"))?;
    // Detached commands are optional in Sunshine but inherit the app's elevation.
    let elevated = object
        .get("elevated")
        .is_some_and(|value| !value.is_null() && value.as_bool() != Some(false));
    let keep_legacy = enabled && setting.legacy_attempt.is_some() && !setting.windowless;
    let enabled = enabled && !setting.setup_failed;
    let start = if cleanup {
        &native.start_cleanup
    } else {
        &native.start
    };
    let detached_start = enabled && setting.windowless && !elevated;
    let prepare = enabled && (!setting.windowless || detached_start || setting.verified_binary);
    let mut changed = false;
    if detached_start || object.contains_key("detached") {
        let values = object.entry("detached").or_insert_with(|| json!([]));
        let commands = values
            .as_array_mut()
            .ok_or_else(|| ApiError::upstream("Sunshine 应用的命令格式无法识别"))?;
        let len = commands.len();
        let mut retained = false;
        commands.retain(|command| {
            if command.as_str() == Some(&native.start)
                || command.as_str() == Some(&native.start_cleanup)
            {
                let keep = detached_start && !retained && command.as_str() == Some(start);
                retained |= keep;
                return keep;
            }
            keep_legacy
                || (command.as_str() != Some(&native.legacy_start)
                    && !setting.owns_start(command)
                    && !stale_hooks.iter().any(|(old, _)| command == old))
        });
        changed = commands.len() != len;
        if detached_start && !retained {
            commands.push(json!(start));
            changed = true;
        }
    }
    if prepare || object.contains_key("prep-cmd") {
        let values = object.entry("prep-cmd").or_insert_with(|| json!([]));
        let commands = values
            .as_array_mut()
            .ok_or_else(|| ApiError::upstream("Sunshine 应用的命令格式无法识别"))?;
        let start = if detached_start {
            ""
        } else if setting.windowless {
            start
        } else {
            &native.bootstrap
        };
        let keep_signal = setting.windowless
            && setting.legacy_files_present
            && commands.iter().any(|command| {
                command["undo"] == native.stop_migrated && native.owns_prep(command, setting)
            });
        let stop = if keep_signal {
            &native.stop_migrated
        } else {
            &native.stop
        };
        let command = json!({"do": start, "undo": stop, "elevated": false});
        let len = commands.len();
        let mut retained = false;
        commands.retain(|prep| {
            if prepare && prep == &command && !retained {
                retained = true;
                return true;
            }
            !native.owns_prep(prep, setting)
                && (keep_legacy
                    || (!native.owns_legacy_prep(prep, setting)
                        && !setting.owns_stop(prep)
                        && !stale_hooks.iter().any(|(_, stop)| stops_probe(prep, stop))))
        });
        changed |= commands.len() != len;
        if prepare && !retained {
            // Start and stop with the interactive user's normal privileges,
            // including when the selected game itself is launched elevated.
            commands.push(command);
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automatic_mouse::{Setup, probe_setup, settings};

    #[test]
    fn migrates_the_saved_worker_and_switches_to_executable_commands() {
        let mut setting = settings([7; 32]);
        let legacy = "old Hub worker";
        setting.start = legacy.into();
        setting.stop = "old Hub stop".into();
        let native = NativeCommands::new(&setting);
        assert!(native.bootstrap.encode_utf16().count() < 32_767);
        let before = json!({
            "name": "Example",
            "detached": ["keep.exe", legacy],
            "prep-cmd": [{"do": "prepare", "undo": "undo", "elevated": false}]
        });
        let mut app = before.clone();
        app["prep-cmd"]
            .as_array_mut()
            .unwrap()
            .push(json!({"do": "", "undo": setting.stop}));
        assert!(update_commands(&mut app, &setting, &native, true, false).unwrap());
        assert_eq!(app["detached"], json!(["keep.exe"]));
        assert_eq!(app["prep-cmd"][0], before["prep-cmd"][0]);
        assert_eq!(app["prep-cmd"][1]["do"], native.bootstrap);
        assert_eq!(app["prep-cmd"][1]["undo"], native.stop);
        assert!(!update_commands(&mut app, &setting, &native, true, false).unwrap());
        setting.windowless = true;
        assert!(update_commands(&mut app, &setting, &native, true, false).unwrap());
        assert_eq!(app["prep-cmd"][1]["do"], "");
        assert_eq!(app["detached"], json!(["keep.exe", native.start]));
        app["elevated"] = json!(true);
        setting.verified_binary = true;
        assert!(update_commands(&mut app, &setting, &native, true, false).unwrap());
        assert_eq!(app["prep-cmd"][1]["do"], native.start);
        assert_eq!(app["prep-cmd"][1]["elevated"], false);
        assert_eq!(app["detached"], json!(["keep.exe"]));
        assert!(!update_commands(&mut app, &setting, &native, true, false).unwrap());
        assert!(update_commands(&mut app, &setting, &native, false, false).unwrap());
        assert_eq!(app["detached"], json!(["keep.exe"]));
        assert_eq!(app["prep-cmd"], before["prep-cmd"]);
    }

    #[test]
    fn retry_ignores_the_last_failure_and_replaces_its_bootstrap() {
        let mut setting = settings([7; 32]);
        let old = NativeCommands::new(&setting);
        let entries = [json!({"type": "file", "name": setup_file(&setting, "failed")})];
        assert!(probe_setup(&entries, &setting) == Setup::Failed);
        setting.retry();
        assert!(probe_setup(&entries, &setting) == Setup::Pending);
        let native = NativeCommands::new(&setting);
        assert!(native.bootstrap.encode_utf16().count() < 32_767);
        let mut app = json!({"prep-cmd": [{"do": old.bootstrap, "undo": old.stop}]});
        assert!(update_commands(&mut app, &setting, &native, true, false).unwrap());
        assert_eq!(
            app["prep-cmd"],
            json!([{"do": native.bootstrap, "undo": native.stop, "elevated": false}])
        );
    }

    #[test]
    fn desktop_recovery_accepts_its_probe_but_rejects_modified_commands() {
        let installed = settings([7; 32]);
        let native = NativeCommands::new(&installed);
        let mut desktop = json!({
            "prep-cmd": [{"do": native.bootstrap, "undo": native.stop, "elevated": false}]
        });
        assert!(plain_desktop(&desktop, &installed));
        desktop["prep-cmd"][0]["do"] = json!("custom.exe");
        assert!(!plain_desktop(&desktop, &installed));
        desktop["prep-cmd"][0]["do"] = json!(native.start);
        assert!(plain_desktop(&desktop, &installed));
        desktop["detached"] = json!([powershell("Write-Output 'HubCursor'")]);
        assert!(!plain_desktop(&desktop, &installed));
    }
}
