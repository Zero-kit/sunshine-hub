use crate::{
    api::{ApiError, ApiResult},
    config::valid_secret_chars,
    discovery::PublicHost,
    pairing::Pairing,
};
use hyper::Method;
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

pub async fn is_single_client(pairing: &Pairing, host: &PublicHost) -> ApiResult<bool> {
    let result = pairing
        .management_call(host, Method::GET, "/api/clients/list", None)
        .await?;
    // Sunshine closes the host application as a whole and does not list which
    // of its paired clients is connected. Only automate on single-client hosts.
    let Some(clients) = result["named_certs"].as_array() else {
        return Ok(false);
    };
    let mut enabled = 0;
    for client in clients {
        match client["enabled"].as_bool() {
            Some(true) => enabled += 1,
            Some(false) => {}
            None => return Ok(false),
        }
    }
    Ok(enabled == 1)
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
