use super::{IDENTITY, WATCH, WebStreamConfig};
use crate::config::{self, Settings};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    env, fs,
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, task::JoinHandle, time::sleep};

pub struct ManagedGateway {
    task: JoinHandle<()>,
    _settings: tempfile::TempDir,
}

impl ManagedGateway {
    pub fn start(settings: &Settings) -> Result<Option<(Self, WebStreamConfig)>> {
        let Some(executable) = env::var_os("HUB_WEB_STREAM_BIN").filter(|path| !path.is_empty())
        else {
            return Ok(None);
        };
        if settings.config.web_stream.is_some() {
            return Ok(None);
        }

        let executable = PathBuf::from(executable).canonicalize()?;
        let package = executable.parent().context("缺少网关安装目录")?.to_owned();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let mut secret = [0; 24];
        getrandom::fill(&mut secret).map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let secret = hex::encode(secret);
        let auth_header = format!("X-Hub-Stream-{secret}");
        let device = format!("{IDENTITY}-{}", &secret[..12]);
        let state = std::path::absolute(settings.gateway_state_file())?;
        let state_dir = state.parent().context("缺少网关数据目录")?;
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.recursive(true).create(state_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700))?;
        }
        let private_dir = tempfile::tempdir()?;
        let gateway_config = private_dir.path().join("gateway.json");
        config::write_json(
            &gateway_config,
            &json!({
                "data_storage": {
                    "type": "json", "path": state,
                    "session_expiration_check_interval": {"secs": 300, "nanos": 0}
                },
                "web_server": {
                    "bind_address": SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).to_string(),
                    "url_path_prefix": WATCH,
                    "first_login_create_admin": false,
                    "first_login_assign_global_hosts": false,
                    "forwarded_header": {"username_header": auth_header, "auto_create_missing_user": true}
                },
                "moonlight": {"pair_device_name": device}
            }),
        )?;
        let mut command = Command::new(&executable);
        command
            .current_dir(package)
            .arg("--config-path")
            .arg(gateway_config)
            .env_remove("BIND_ADDRESS")
            .env_remove("PATH_PREFIX")
            .env_remove("SSL_CERTIFICATE")
            .env_remove("SSL_PRIVATE_KEY")
            .env_remove("FORWARDED_HEADER")
            .env_remove("HUB_PASSWORD")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().context("无法运行 Moonlight Web Stream")?;

        let config = WebStreamConfig {
            port,
            auth_header,
            hosts: Default::default(),
            pair_device_name: Some(device),
        };
        let task = tokio::spawn(async move {
            loop {
                match child.wait().await {
                    Ok(status) => eprintln!("网页串流网关已退出（{status}），正在准备重新启动"),
                    Err(error) => eprintln!("网页串流网关等待失败：{error}"),
                }
                loop {
                    sleep(Duration::from_secs(3)).await;
                    match command.spawn() {
                        Ok(process) => {
                            child = process;
                            break;
                        }
                        Err(error) => eprintln!("无法重新启动网页串流网关：{error}"),
                    }
                }
            }
        });
        Ok(Some((
            Self {
                task,
                _settings: private_dir,
            },
            config,
        )))
    }
}

impl Drop for ManagedGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}
