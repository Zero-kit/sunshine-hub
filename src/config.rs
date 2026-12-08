use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

const ACCESS_FILE: &str = "hub-access.json";
pub const SETUP_PORT: u16 = 8080;

#[derive(Clone, Deserialize, Serialize)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct SunshineConfig {
    pub username: String,
    pub password_env: String,
    pub certificate_sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub bind: IpAddr,
    pub port: u16,
    pub networks: Vec<String>,
    pub auto_networks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_interface: Option<String>,
    pub scan: bool,
    pub mdns: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mdns_interfaces: Option<Vec<IpAddr>>,
    pub ipv6_networks: Vec<ipnet::Ipv6Net>,
    pub mappings: BTreeMap<String, String>,
    pub sunshine: BTreeMap<String, SunshineConfig>,
    pub state_file: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsFiles>,
    pub trust_loopback_proxy: bool,
    pub managed_access: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_stream: Option<crate::web_stream::WebStreamConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: SETUP_PORT,
            networks: Vec::new(),
            auto_networks: false,
            scan_interface: None,
            scan: true,
            mdns: true,
            mdns_interfaces: None,
            ipv6_networks: Vec::new(),
            mappings: BTreeMap::new(),
            sunshine: BTreeMap::new(),
            state_file: "hosts.json".into(),
            tls: None,
            trust_loopback_proxy: false,
            managed_access: false,
            web_stream: None,
        }
    }
}

pub struct Settings {
    pub path: PathBuf,
    pub config: Config,
    pub first_run: bool,
}

impl Settings {
    pub fn load(path: PathBuf) -> Result<Self> {
        let current = read_optional_json(&path)?;
        let first_run = current.is_none() && env::var("HUB_SETUP").as_deref() == Ok("1");
        let config = if first_run {
            Config {
                bind: env::var("HUB_SETUP_BIND")
                    .unwrap_or_else(|_| "0.0.0.0".into())
                    .parse()
                    .context("HUB_SETUP_BIND 必须是 IPv4 或 IPv6 地址")?,
                port: env::var("HUB_SETUP_PORT")
                    .ok()
                    .map(|port| port.parse())
                    .transpose()
                    .context("HUB_SETUP_PORT 必须是有效的端口号")?
                    .unwrap_or(SETUP_PORT),
                managed_access: env_password().is_none() || sibling(&path, ACCESS_FILE).exists(),
                ..Config::default()
            }
        } else {
            current.with_context(|| format!("找不到 Hub 配置 {}", path.display()))?
        };
        ensure!(config.port != 0, "Hub 端口必须在 1–65535 之间");
        if let Some(stream) = &config.web_stream {
            stream.validate()?;
            ensure!(
                config.port != stream.port,
                "Hub 和 Web 串流网关必须使用不同端口"
            );
        }

        ensure!(
            !config.trust_loopback_proxy || config.bind.is_loopback(),
            "trust_loopback_proxy 仅适用于 Hub 监听本机回环地址"
        );
        let settings = Self {
            path,
            config,
            first_run,
        };
        let paths = [
            settings.path.clone(),
            settings.hosts_file(),
            settings.pairing_file(),
            settings.automatic_mouse_file(),
            settings.web_stream_file(),
            settings.stream_pages_file(),
            settings.gateway_state_file(),
            settings.access_file(),
        ];
        let mut unique = std::collections::HashSet::new();
        for path in paths {
            ensure!(
                unique.insert(canonical_path(&path)?),
                "Hub 配置、主机状态、配对设置和登录文件必须使用不同的文件"
            );
        }
        Ok(settings)
    }

    pub fn hosts_file(&self) -> PathBuf {
        folder(&self.path).join(&self.config.state_file)
    }

    pub fn pairing_file(&self) -> PathBuf {
        sibling(&self.path, "pairing-settings.json")
    }

    pub fn automatic_mouse_file(&self) -> PathBuf {
        sibling(&self.path, "automatic-mouse.json")
    }

    pub fn web_stream_file(&self) -> PathBuf {
        sibling(&self.path, "web-stream-hosts.json")
    }

    pub fn stream_pages_file(&self) -> PathBuf {
        sibling(&self.path, "web-stream-sessions.json")
    }

    pub fn gateway_state_file(&self) -> PathBuf {
        sibling(&self.path, "web-stream-client").join("data.json")
    }

    pub fn access_file(&self) -> PathBuf {
        sibling(&self.path, ACCESS_FILE)
    }

    pub fn tls_files(&self) -> Option<TlsFiles> {
        self.config.tls.as_ref().map(|files| TlsFiles {
            cert: folder(&self.path).join(&files.cert),
            key: folder(&self.path).join(&files.key),
        })
    }

    pub fn authorization(&self) -> Result<Option<crate::access::Access>> {
        let username = env::var("HUB_USERNAME").unwrap_or_else(|_| "hub".into());
        let managed = self.config.managed_access
            || self.access_file().exists()
            || !self.config.bind.is_loopback()
            || self.config.trust_loopback_proxy;
        crate::access::Access::load(
            self.access_file(),
            managed,
            env_password().map(|password| (username, password)),
        )
    }
}

fn env_password() -> Option<String> {
    env::var("HUB_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty())
}

pub fn valid_username(username: &str) -> bool {
    !username.trim().is_empty() && !username.contains(':') && valid_secret_chars(username)
}

pub fn valid_secret_chars(value: &str) -> bool {
    value.chars().all(|ch| ch >= ' ' && ch != '\x7f')
}

fn folder(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sibling(path: &Path, name: &str) -> PathBuf {
    folder(path).join(name)
}

fn canonical_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound && path.file_name().is_some() => {
            Ok(canonical_path(folder(path))?.join(path.file_name().unwrap()))
        }
        Err(err) => Err(err),
    }
}

pub fn read_optional_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read_json(path, false)
}

pub fn read_private_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read_json(path, true)
}

fn read_json<T: DeserializeOwned>(path: &Path, private: bool) -> Result<Option<T>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
    };
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            file.metadata()?.permissions().mode() & 0o077 == 0,
            "{} 权限应设为 0600",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = private;
    let reader = io::BufReader::new(file);
    // Avoid including arbitrary JSON values, which may be credentials, in errors.
    serde_json::from_reader(reader)
        .map(Some)
        .map_err(|err| anyhow::anyhow!("{} 内容无效（第 {} 行）", path.display(), err.line()))
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    fs::create_dir_all(folder(path))?;
    let mut file = tempfile::NamedTempFile::new_in(folder(path))?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.persist(path).map_err(|err| err.error)?;
    Ok(())
}

pub async fn persist<T: Serialize + Send + 'static>(path: PathBuf, value: T) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        write_json(&path, &value)?;
        Ok(value)
    })
    .await?
}
