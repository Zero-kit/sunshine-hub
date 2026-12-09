use crate::{
    api::{ApiError, ApiResult},
    config::valid_secret_chars,
    discovery::PublicHost,
    pairing::Pairing,
};
use hyper::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SETTINGS: [(&str, u32); 3] = [
    ("max_bitrate", i32::MAX as u32),
    ("hevc_mode", 3),
    ("av1_mode", 3),
];

pub async fn apps(pairing: &Pairing, host: &PublicHost, change: Option<Value>) -> ApiResult<Value> {
    let result = pairing
        .management_call(host, Method::GET, "/api/apps", None)
        .await?;
    let entries = result
        .get("apps")
        .filter(|apps| apps.is_array())
        .ok_or_else(|| ApiError::upstream("Sunshine 未返回应用列表"))?;
    let mut entries: Vec<_> = entries.as_array().unwrap().clone();
    let version = revision(&entries);
    let Some(change) = change else {
        let rows: Vec<_> = entries.iter().enumerate().map(|(index, entry)| json!({
            "index": index, "name": entry["name"], "command": entry["cmd"].as_str().unwrap_or_default()
        })).collect();
        return Ok(json!({"apps": rows, "revision": version}));
    };

    require_revision(&change, &version)?;
    let index = match change.get("index") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < entries.len())
                .ok_or_else(|| ApiError::bad("应用已变化，请重新读取列表"))?,
        ),
    };
    match change["action"].as_str() {
        Some("delete") => {
            let index = index.ok_or_else(|| ApiError::bad("请选择要删除的应用"))?;
            success(
                pairing
                    .management_call(host, Method::DELETE, &format!("/api/apps/{index}"), None)
                    .await?,
            )
        }
        Some("save") => {
            let name = change["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| {
                    (1..=128).contains(&name.chars().count()) && valid_secret_chars(name)
                })
                .ok_or_else(|| ApiError::bad("请输入应用名称，最多 128 个字符"))?;
            let command = change["command"]
                .as_str()
                .filter(|command| command.len() <= 2048 && valid_secret_chars(command))
                .ok_or_else(|| ApiError::bad("请输入有效的启动命令，最多 2048 字节"))?;
            let mut entry = index
                .map(|index| std::mem::take(&mut entries[index]))
                .unwrap_or_else(|| json!({}));
            if !entry.is_object() {
                return Err(ApiError::upstream("Sunshine 返回的应用无法编辑"));
            }
            entry["name"] = json!(name);
            entry["index"] = index.map_or_else(|| json!(-1), |index| json!(index));
            entry["cmd"] = json!(command);
            success(
                pairing
                    .management_call(host, Method::POST, "/api/apps", Some(entry))
                    .await?,
            )
        }
        _ => Err(ApiError::bad("应用操作无效")),
    }
}

pub async fn streaming(
    pairing: &Pairing,
    host: &PublicHost,
    change: Option<Value>,
) -> ApiResult<Value> {
    let mut result = pairing
        .management_call(host, Method::GET, "/api/config", None)
        .await?;
    let config = result
        .as_object_mut()
        .ok_or_else(|| ApiError::upstream("Sunshine 未返回串流配置"))?;
    for key in ["status", "version", "platform"] {
        config.remove(key);
    }
    let version = revision(config);
    let Some(change) = change else {
        let values = SETTINGS
            .into_iter()
            .map(|(name, _)| {
                let value = config.get(name).map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string())
                });
                (name.to_owned(), json!(value))
            })
            .collect::<serde_json::Map<_, _>>();
        return Ok(json!({"settings": values, "revision": version}));
    };
    require_revision(&change, &version)?;
    let updates = change["settings"]
        .as_object()
        .filter(|values| !values.is_empty())
        .ok_or_else(|| ApiError::bad("请选择要保存的串流设置"))?;
    for (key, value) in updates {
        let (_, max) = SETTINGS
            .iter()
            .find(|(name, _)| name == key)
            .ok_or_else(|| ApiError::bad("这项串流设置无法在 Hub 中编辑"))?;
        if value.is_null() {
            config.remove(key);
        } else {
            let value = value
                .as_u64()
                .filter(|value| *value <= u64::from(*max))
                .ok_or_else(|| ApiError::bad("串流设置数值无效"))?;
            config.insert(key.clone(), json!(value.to_string()));
        }
    }
    success(
        pairing
            .management_call(host, Method::POST, "/api/config", Some(result))
            .await?,
    )
}

pub async fn restart(pairing: &Pairing, host: &PublicHost) -> ApiResult<Value> {
    success(
        pairing
            .management_call(host, Method::POST, "/api/restart", None)
            .await?,
    )
}

pub async fn end_session(pairing: &Pairing, host: &PublicHost) -> ApiResult<Value> {
    success(
        pairing
            .management_call(host, Method::POST, "/api/apps/close", None)
            .await?,
    )
}

#[derive(Deserialize)]
pub struct PairedClient {
    pub name: Option<String>,
    pub uuid: Option<String>,
    pub enabled: bool,
}

pub async fn paired_clients(pairing: &Pairing, host: &PublicHost) -> ApiResult<Vec<PairedClient>> {
    let result = pairing
        .management_call(host, Method::GET, "/api/clients/list", None)
        .await?;
    serde_json::from_value(result["named_certs"].clone())
        .map_err(|_| ApiError::upstream("Sunshine 未返回可识别的配对客户端列表"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamLogEvent {
    ServerStarted,
    AppStarted,
    SessionStarted(Option<u32>),
    Connected,
    Disconnected,
}

pub(super) fn stream_log_event(line: &str) -> Option<StreamLogEvent> {
    use StreamLogEvent::*;
    let (timestamp, message) = line.strip_prefix('[')?.split_once("]: Info: ")?;
    if timestamp.len() != 23 {
        return None;
    }
    match message {
        "CLIENT CONNECTED" => Some(Connected),
        "CLIENT DISCONNECTED" => Some(Disconnected),
        message if message.starts_with("New streaming session started") => Some(SessionStarted(
            message
                .strip_prefix("New streaming session started [active sessions: ")
                .and_then(|count| count.strip_suffix(']'))
                .and_then(|count| count.parse().ok()),
        )),
        message if message.starts_with("Sunshine version:") => Some(ServerStarted),
        message if message.starts_with("Executing [") || message.starts_with("Executing: [") => {
            Some(AppStarted)
        }
        _ => None,
    }
}

pub async fn stream_log_checkpoint(pairing: &Pairing, host: &PublicHost) -> Option<String> {
    let log = pairing.management_log(host).await.ok()?;
    last_stream_event(complete_stream_log(&log).ok()?)
}

fn last_stream_event(log: &str) -> Option<String> {
    log.lines()
        .rev()
        .find(|line| stream_log_event(line).is_some())
        .map(str::to_owned)
}

pub async fn sunshine_start_marker(pairing: &Pairing, host: &PublicHost) -> Option<String> {
    let bytes = pairing.management_log(host).await.ok()?;
    complete_stream_log(&bytes)
        .ok()?
        .lines()
        .rev()
        .find(|line| stream_log_event(line) == Some(StreamLogEvent::ServerStarted))
        .map(str::to_owned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamActivity {
    Idle,
    Active,
    Unconfirmed,
}

pub struct StreamLogEvidence {
    pub activity: StreamActivity,
    pub latest_event: Option<String>,
}

pub async fn stream_log_evidence(
    pairing: &Pairing,
    host: &PublicHost,
    checkpoint: &str,
    allow_launch_without_stream: bool,
) -> ApiResult<StreamLogEvidence> {
    let bytes = pairing.management_log(host).await?;
    let log = complete_stream_log(&bytes)?;
    Ok(StreamLogEvidence {
        activity: stream_log_activity(log, checkpoint, allow_launch_without_stream),
        latest_event: last_stream_event(log),
    })
}

pub async fn idle_desktop_session(pairing: &Pairing, host: &PublicHost) -> ApiResult<bool> {
    let bytes = pairing.management_log(host).await?;
    let log = complete_stream_log(&bytes)?;
    let checkpoint = log.lines().rev().find(|line| {
        matches!(
            stream_log_event(line),
            Some(StreamLogEvent::ServerStarted | StreamLogEvent::AppStarted)
        )
    });
    Ok(checkpoint.is_some_and(|line| {
        line.ends_with("]: Info: Executing [Desktop]")
            && stream_log_activity(log, line, false) == StreamActivity::Idle
    }))
}

fn complete_stream_log(log: &[u8]) -> ApiResult<&str> {
    let text = std::str::from_utf8(log).map_err(|_| ApiError::upstream("Sunshine 日志编码无效"))?;
    if !text.ends_with('\n') {
        return Err(ApiError::upstream("Sunshine 日志响应不完整"));
    }
    Ok(text)
}

fn stream_log_activity(
    log: &str,
    checkpoint: &str,
    allow_launch_without_stream: bool,
) -> StreamActivity {
    use StreamLogEvent::*;
    let mut lines = log.lines();
    if !lines.any(|line| line == checkpoint) {
        return StreamActivity::Unconfirmed;
    }
    // Count only sessions in a continuous sequence anchored by a start that
    // Sunshine reported as the sole session. Every later count must agree.
    let mut counts: Option<(u32, u32)> = None;
    let mut saw_launch = false;
    let mut launch_only = allow_launch_without_stream;
    for event in lines.filter_map(stream_log_event) {
        match event {
            AppStarted => {
                launch_only &= !saw_launch;
                saw_launch = true;
            }
            _ => launch_only = false,
        }
        counts = match (counts, event) {
            (_, ServerStarted) => return StreamActivity::Unconfirmed,
            (_, SessionStarted(Some(1))) => Some((1, 1)),
            (Some((active, pending)), SessionStarted(Some(reported)))
                if active.checked_add(1) == Some(reported) =>
            {
                Some((reported, pending + 1))
            }
            (Some((active, pending)), Connected) if pending > 0 => Some((active, pending - 1)),
            (Some((active, pending)), Disconnected) if active > pending => {
                Some((active - 1, pending))
            }
            _ => None,
        };
    }
    match counts {
        Some((0, 0)) => StreamActivity::Idle,
        Some(_) => StreamActivity::Active,
        None if launch_only && saw_launch => StreamActivity::Idle,
        None => StreamActivity::Unconfirmed,
    }
}

fn revision(value: &impl serde::Serialize) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(value).expect("Sunshine JSON can be serialized"),
    ))
}

fn require_revision(change: &Value, expected: &str) -> ApiResult<()> {
    if change["revision"].as_str() != Some(expected) {
        return Err(ApiError::conflict(
            "Sunshine 上的内容已变化，请重新读取后再保存",
        ));
    }
    Ok(())
}

fn success(result: Value) -> ApiResult<Value> {
    if result["status"].as_bool() == Some(true) {
        Ok(json!({"ok": true}))
    } else {
        Err(ApiError::upstream("Sunshine 未确认管理操作成功"))
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamActivity, stream_log_activity};

    #[test]
    fn requires_a_complete_single_client_cycle_after_the_checkpoint() {
        let checkpoint = "[2026-01-01 12:00:00.000]: Info: Sunshine version: fixture";
        let log = format!(
            "{checkpoint}\n{}",
            concat!(
                "[2026-01-01 12:00:01.000]: Info: New streaming session started [active sessions: 1]\n",
                "[2026-01-01 12:00:02.000]: Info: CLIENT CONNECTED\n",
                "[2026-01-01 12:00:03.000]: Info: CLIENT DISCONNECTED\n",
            )
        );
        assert_eq!(
            stream_log_activity(&log, checkpoint, false),
            StreamActivity::Idle
        );
        assert_eq!(
            stream_log_activity(&log, log.lines().last().unwrap(), false),
            StreamActivity::Unconfirmed
        );
        assert_eq!(
            stream_log_activity(
                &log.replace("sessions: 1", "sessions: 2"),
                checkpoint,
                false
            ),
            StreamActivity::Unconfirmed
        );
        let restarted =
            format!("{log}[2026-01-01 12:00:04.000]: Info: Sunshine version: fixture\n");
        assert_eq!(
            stream_log_activity(&restarted, checkpoint, false),
            StreamActivity::Unconfirmed
        );
    }

    #[test]
    fn a_fresh_launch_without_transport_requires_an_app_start_and_no_stream_activity() {
        let checkpoint = "[2026-01-01 12:00:00.000]: Info: Sunshine version: fixture";
        let start = "[2026-01-01 12:00:01.000]: Info: Executing: [fixture.exe] in [Game]";
        let launched = format!("{checkpoint}\n{start}\n");
        assert_eq!(
            stream_log_activity(&launched, checkpoint, true),
            StreamActivity::Idle
        );
        assert_eq!(
            stream_log_activity(&launched, checkpoint, false),
            StreamActivity::Unconfirmed
        );
        assert_eq!(
            stream_log_activity(checkpoint, checkpoint, true),
            StreamActivity::Unconfirmed
        );
        assert_eq!(
            stream_log_activity(&format!("{launched}{start}\n"), checkpoint, true),
            StreamActivity::Unconfirmed
        );
        let connecting = format!(
            "{launched}[2026-01-01 12:00:02.000]: Info: New streaming session started [active sessions: 1]\n"
        );
        assert_eq!(
            stream_log_activity(&connecting, checkpoint, true),
            StreamActivity::Active
        );
    }
}
