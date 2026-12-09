use crate::{
    config::{self, Config},
    wire,
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use http_body_util::Full;
use ipnet::{Ipv4Net, Ipv6Net};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::{TcpStream, lookup_host},
    sync::Semaphore,
    task::JoinHandle,
    time::{self, timeout},
};

pub const DEFAULT_PORT: u16 = 47989;
const SERVICE: &str = "_nvstream._tcp.local.";
const TTL: u64 = 90;
const PROBES: usize = 24;

#[derive(Clone, Deserialize, Serialize)]
struct Info {
    id: String,
    hostname: String,
    ip: IpAddr,
    http_port: u16,
    web_ui_port: u16,
    gamestream_https_port: u16,
    state: String,
    currentgame: Option<u64>,
}

impl Info {
    fn endpoint(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.http_port)
    }

    fn same_saved_details(&self, other: &Self) -> bool {
        self.hostname == other.hostname
            && self.ip == other.ip
            && self.http_port == other.http_port
            && self.web_ui_port == other.web_ui_port
            && self.gamestream_https_port == other.gamestream_https_port
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Manual {
    address: String,
    port: u16,
    alias: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Host {
    #[serde(flatten)]
    info: Info,
    first_seen: u64,
    last_seen: u64,
    #[serde(default)]
    confirmed: bool,
    sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manual: Option<Manual>,
}

#[derive(Serialize)]
pub struct PublicHost {
    pub id: String,
    pub hostname: String,
    pub ip: IpAddr,
    name: String,
    alias: String,
    lan_address: String,
    connect_address: String,
    pub http_port: u16,
    pub web_ui_port: u16,
    gamestream_https_port: u16,
    state: String,
    pub online: bool,
    currentgame: Option<u64>,
    last_seen: u64,
    sources: Vec<String>,
    #[serde(skip)]
    manual: bool,
}

pub struct Discovery {
    networks: RwLock<NetworkSettings>,
    ipv6_networks: Vec<Ipv6Net>,
    mappings: Vec<(Ipv4Net, Ipv4Net)>,
    hosts: Mutex<BTreeMap<String, Host>>,
    path: PathBuf,
    interfaces: Option<Vec<IpAddr>>,
    mdns: Mutex<Mdns>,
    auto_scan: AtomicBool,
    scanning: AtomicBool,
    last_scan: AtomicU64,
    probes: Semaphore,
}

#[derive(Clone)]
pub struct NetworkSettings {
    pub automatic: bool,
    pub interface: Option<String>,
    pub manual: Vec<Ipv4Net>,
    pub effective: Vec<Ipv4Net>,
}

impl NetworkSettings {
    pub fn new(automatic: bool, manual: Vec<Ipv4Net>, interface: Option<String>) -> Self {
        let mut settings = Self {
            automatic,
            interface,
            manual,
            effective: Vec::new(),
        };
        settings.refresh();
        settings
    }

    fn refresh(&mut self) {
        let interfaces = if self.automatic {
            scan_interfaces()
        } else {
            BTreeMap::new()
        };
        self.apply_interfaces(&interfaces);
    }

    fn apply_interfaces(&mut self, interfaces: &BTreeMap<String, ScanInterface>) {
        self.effective.clone_from(&self.manual);
        if !self.automatic {
            return;
        }
        let candidates: BTreeSet<_> = interfaces
            .iter()
            .filter(|(id, _)| {
                self.interface
                    .as_ref()
                    .is_none_or(|selected| selected == *id)
            })
            .flat_map(|(_, interface)| interface.networks.keys().copied())
            .collect();
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        // Consider smaller networks first so a large interface cannot use the budget alone.
        candidates.sort_unstable_by_key(|net| std::cmp::Reverse(net.prefix_len()));
        for candidate in candidates {
            if self.effective.iter().any(|net| net.contains(&candidate)) {
                continue;
            }
            self.effective.push(candidate);
            if !valid_networks(&self.effective) {
                self.effective.pop();
            }
        }
    }
}

pub struct ScanInterface {
    pub name: String,
    pub networks: BTreeMap<Ipv4Net, Ipv4Addr>,
}

pub fn scan_interfaces() -> BTreeMap<String, ScanInterface> {
    let mut interfaces = BTreeMap::new();
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        if !interface.is_oper_up() || interface.is_p2p() {
            continue;
        }
        if let if_addrs::IfAddr::V4(address) = interface.addr {
            if address.ip.is_private() && address.prefixlen < 32 {
                let prefix = if address.prefixlen < 20 {
                    24
                } else {
                    address.prefixlen
                };
                if let Ok(net) = Ipv4Net::new(address.ip, prefix) {
                    let net = net.trunc();
                    if net.network().is_private() && net.broadcast().is_private() {
                        #[cfg(windows)]
                        let id = interface.adapter_name;
                        #[cfg(not(windows))]
                        let id = interface.name.clone();
                        interfaces
                            .entry(id)
                            .or_insert_with(|| ScanInterface {
                                name: interface.name,
                                networks: BTreeMap::new(),
                            })
                            .networks
                            .entry(net)
                            .or_insert(address.ip);
                    }
                }
            }
        }
    }
    interfaces
}

pub fn detected_networks() -> BTreeMap<Ipv4Net, Ipv4Addr> {
    let mut networks = BTreeMap::new();
    for interface in scan_interfaces().into_values() {
        for (net, address) in interface.networks {
            networks.entry(net).or_insert(address);
        }
    }
    networks
}

struct Mdns {
    enabled: bool,
    listener: Option<(ServiceDaemon, JoinHandle<()>)>,
}

pub fn network(input: &str, strict: bool) -> Result<Ipv4Net> {
    let (address, mask) = input.split_once('/').unwrap_or((input, "32"));
    let address = address.parse()?;
    let net = if mask.contains('.') {
        let mask: Ipv4Addr = mask.parse()?;
        let mask = if mask.octets()[0] == 0 && mask != Ipv4Addr::UNSPECIFIED {
            Ipv4Addr::from(!u32::from(mask))
        } else {
            mask
        };
        Ipv4Net::with_netmask(address, mask)?
    } else {
        ensure!(
            !mask.is_empty() && mask.bytes().all(|ch| ch.is_ascii_digit()),
            "无效的 IPv4 前缀"
        );
        Ipv4Net::new(address, mask.parse()?)?
    };
    ensure!(!strict || address == net.network(), "IPv4 网段包含主机位");
    Ok(net.trunc())
}

pub fn valid_networks(networks: &[Ipv4Net]) -> bool {
    !networks.is_empty()
        && networks
            .iter()
            .map(|net| 1_u64 << (32 - net.prefix_len()))
            .sum::<u64>()
            <= 4096
}

pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

pub fn valid_port(port: u16) -> bool {
    (1029..=65514).contains(&port)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_serverinfo(data: &[u8], endpoint: SocketAddr) -> Option<Info> {
    let xml = if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) {
        let little_endian = data[0] == 0xff;
        let words = data[2..].chunks_exact(2);
        if !words.remainder().is_empty() {
            return None;
        }
        let words: Vec<_> = words
            .map(|pair| {
                let bytes = [pair[0], pair[1]];
                if little_endian {
                    u16::from_le_bytes(bytes)
                } else {
                    u16::from_be_bytes(bytes)
                }
            })
            .collect();
        std::borrow::Cow::Owned(String::from_utf16(&words).ok()?)
    } else {
        std::borrow::Cow::Borrowed(std::str::from_utf8(data).ok()?)
    };
    if xml.contains("<!") {
        return None;
    }
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let root = doc.root_element();
    let field = |name| {
        root.children()
            .find(|node| node.has_tag_name(name))
            .and_then(|node| node.text())
            .unwrap_or_default()
    };
    let id = field("uniqueid").trim();
    let state = field("state");
    let version = field("appversion").trim();
    let mut parts = version.split('.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let version_ok = (0..3).all(|_| parts.next().is_some_and(digits))
        && parts
            .next()
            .and_then(|part| part.strip_prefix('-'))
            .is_some_and(digits)
        && parts.next().is_none();
    if !root.has_tag_name("root")
        || root.attribute("status_code") != Some("200")
        || !valid_id(id)
        || (!state.starts_with("SUNSHINE_SERVER_") && !version_ok)
    {
        return None;
    }
    let hostname = field("hostname").trim();
    let ip = endpoint.ip();
    let port = endpoint.port();
    let https = field("HttpsPort");
    let game = field("currentgame");
    Some(Info {
        id: id.to_owned(),
        hostname: if hostname.is_empty() {
            ip.to_string()
        } else {
            hostname.chars().take(160).collect()
        },
        ip,
        http_port: port,
        web_ui_port: port + 1,
        gamestream_https_port: (https.len() <= 5 && digits(https))
            .then(|| https.parse::<u16>().ok().filter(|p| *p != 0))
            .flatten()
            .unwrap_or(port - 5),
        state: match state {
            "SUNSHINE_SERVER_FREE" => "free",
            "SUNSHINE_SERVER_BUSY" => "busy",
            _ => "unknown",
        }
        .into(),
        currentgame: (game.len() <= 10 && digits(game))
            .then(|| game.parse().ok())
            .flatten(),
    })
}

impl Discovery {
    pub fn load(config: &Config, path: PathBuf) -> Result<Self> {
        let networks: Vec<_> = config
            .networks
            .iter()
            .map(|net| network(net, true))
            .collect::<Result<_>>()?;
        ensure!(
            valid_networks(&networks)
                || (networks.is_empty()
                    && (config.auto_networks
                        || (!config.scan && !config.ipv6_networks.is_empty()))),
            "networks 必须包含至少一个 IPv4 网段，总地址数上限为 4096"
        );
        let mut mappings = Vec::new();
        for (from, to) in &config.mappings {
            let (from, to) = (network(from, true)?, network(to, true)?);
            ensure!(
                from.prefix_len() == to.prefix_len()
                    && networks.iter().any(|net| net.contains(&from)),
                "地址映射必须使用等长网段，且原网段须在 networks 内"
            );
            mappings.push((from, to));
        }
        mappings.sort_by_key(|(net, _)| std::cmp::Reverse(net.prefix_len()));
        let mut hosts: BTreeMap<String, Host> =
            config::read_optional_json(&path)?.unwrap_or_default();
        for host in hosts.values_mut() {
            host.confirmed = false;
        }
        Ok(Self {
            networks: RwLock::new(NetworkSettings::new(
                config.auto_networks,
                networks,
                config.scan_interface.clone(),
            )),
            ipv6_networks: config.ipv6_networks.clone(),
            mappings,
            hosts: Mutex::new(hosts),
            path,
            auto_scan: AtomicBool::new(config.scan),
            interfaces: config.mdns_interfaces.clone(),
            mdns: Mutex::new(Mdns {
                enabled: config.mdns,
                listener: None,
            }),
            scanning: AtomicBool::new(false),
            last_scan: AtomicU64::new(0),
            probes: Semaphore::new(PROBES),
        })
    }

    fn allowed(&self, address: IpAddr) -> bool {
        match address.to_canonical() {
            IpAddr::V4(address) => self
                .networks
                .read()
                .unwrap()
                .effective
                .iter()
                .any(|net| net.contains(&address)),
            IpAddr::V6(address) => {
                !address.is_unicast_link_local()
                    && !address.is_multicast()
                    && !address.is_unspecified()
                    && self.ipv6_networks.iter().any(|net| net.contains(&address))
            }
        }
    }

    fn can_probe(&self, address: IpAddr, manual: bool) -> bool {
        let private = match address.to_canonical() {
            IpAddr::V4(address) => address.is_private(),
            IpAddr::V6(address) => address.is_unique_local(),
        };
        (manual && private) || self.allowed(address)
    }

    pub fn covers_mappings(&self, networks: &[Ipv4Net]) -> bool {
        self.mappings
            .iter()
            .all(|(from, _)| networks.iter().any(|net| net.contains(from)))
    }

    pub fn ipv6_configured(&self) -> bool {
        !self.ipv6_networks.is_empty()
    }

    fn present(&self, host: &Host) -> PublicHost {
        let ip = host.info.ip;
        let address = match ip {
            IpAddr::V4(address) => self
                .mappings
                .iter()
                .find(|(net, _)| net.contains(&address))
                .map(|(from, to)| {
                    Ipv4Addr::from(
                        u32::from(to.network()) + (u32::from(address) - u32::from(from.network())),
                    )
                    .into()
                })
                .unwrap_or(ip),
            IpAddr::V6(_) => ip,
        };
        let port = host.info.http_port;
        let format_address = |ip: IpAddr| {
            if port == DEFAULT_PORT {
                ip.to_string()
            } else {
                SocketAddr::new(ip, port).to_string()
            }
        };
        let alias = host
            .alias
            .as_deref()
            .or_else(|| host.manual.as_ref().map(|manual| manual.alias.as_str()))
            .unwrap_or_default();
        PublicHost {
            id: host.info.id.clone(),
            hostname: host.info.hostname.clone(),
            ip,
            name: if alias.is_empty() {
                host.info.hostname.clone()
            } else {
                alias.to_owned()
            },
            alias: alias.to_owned(),
            lan_address: format_address(ip),
            connect_address: format_address(address),
            http_port: port,
            web_ui_port: host.info.web_ui_port,
            gamestream_https_port: host.info.gamestream_https_port,
            state: host.info.state.clone(),
            online: host.confirmed
                && now().saturating_sub(host.last_seen) < TTL
                && self.can_probe(ip, host.manual.is_some()),
            currentgame: host.info.currentgame,
            last_seen: host.last_seen,
            sources: host.sources.clone(),
            manual: host.manual.is_some(),
        }
    }

    pub fn list(&self) -> Vec<PublicHost> {
        self.hosts
            .lock()
            .unwrap()
            .values()
            .filter(|host| host.manual.is_some() || self.allowed(host.info.ip))
            .map(|host| self.present(host))
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<PublicHost> {
        self.hosts
            .lock()
            .unwrap()
            .get(id)
            .filter(|host| host.manual.is_some() || self.allowed(host.info.ip))
            .map(|host| self.present(host))
    }

    async fn confirmed_info(&self, host: &PublicHost) -> Option<Info> {
        if !host.online {
            return None;
        }
        let endpoint = SocketAddr::new(host.ip, host.http_port);
        self.probe(endpoint, host.manual)
            .await
            .filter(|info| info.id == host.id)
    }

    pub async fn confirmed_state(&self, host: &PublicHost) -> Option<String> {
        self.confirmed_info(host).await.map(|info| info.state)
    }

    pub async fn running_app(&self, host: &PublicHost) -> Option<u64> {
        let info = self.confirmed_info(host).await?;
        match info.state.as_str() {
            "free" => Some(0),
            "busy" => info.currentgame,
            _ => None,
        }
    }

    pub async fn refresh_host(self: &Arc<Self>, host: &PublicHost) -> Option<String> {
        let endpoint = SocketAddr::new(host.ip, host.http_port);
        self.check(endpoint, host.manual.then_some("manual"), Some(&host.id))
            .await
            .map(|host| host.state)
    }

    pub async fn wait_for_idle(self: &Arc<Self>, id: &str, wait: Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + wait;
        let interval = Duration::from_secs(1);
        loop {
            let host = self.get(id)?;
            let state = tokio::time::timeout_at(deadline, self.refresh_host(&host))
                .await
                .ok()?;
            if state.as_deref() == Some("free")
                || tokio::time::Instant::now() + interval >= deadline
            {
                return state;
            }
            tokio::time::sleep(interval).await;
        }
    }

    async fn remember(
        self: &Arc<Self>,
        info: Info,
        source: Option<&'static str>,
        manual: Option<Manual>,
        refresh_only: bool,
        unreachable_manual: Option<SocketAddr>,
    ) -> Result<Option<PublicHost>> {
        let discovery = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut hosts = discovery.hosts.lock().unwrap();
            let existing = hosts.get(&info.id);
            let manual_probe = manual.is_some()
                || (source == Some("manual") && existing.is_some_and(|host| host.manual.is_some()));
            // A refresh started before deletion should not recreate the old entry.
            if (refresh_only && existing.is_none()) || !discovery.can_probe(info.ip, manual_probe) {
                return Ok(None);
            }
            // A manual address may have changed while the automatic probe was in flight.
            if let Some(host) = existing.filter(|host| {
                !refresh_only
                    && manual.is_none()
                    && host.manual.is_some()
                    && host.info.endpoint() != info.endpoint()
                    && unreachable_manual != Some(host.info.endpoint())
            }) {
                return Ok(Some(discovery.present(host)));
            }
            let id = info.id.clone();
            for host in hosts.values_mut() {
                if host.info.id != id
                    && (host.info.ip, host.info.http_port) == (info.ip, info.http_port)
                {
                    host.confirmed = false;
                }
            }
            let timestamp = now();
            if let Some(host) = hosts.get_mut(&id).filter(|host| {
                manual.is_none()
                    && host.info.same_saved_details(&info)
                    && source.is_none_or(|source| host.sources.iter().any(|old| old == source))
            }) {
                host.info = info;
                host.confirmed = true;
                host.last_seen = timestamp;
                return Ok(Some(discovery.present(host)));
            }
            let mut next = hosts.clone();
            let host = next
                .entry(id)
                .and_modify(|host| host.info = info.clone())
                .or_insert_with(|| Host {
                    info,
                    first_seen: timestamp,
                    last_seen: timestamp,
                    confirmed: true,
                    sources: Vec::new(),
                    alias: None,
                    manual: None,
                });
            host.confirmed = true;
            host.last_seen = timestamp;
            if let Some(source) =
                source.filter(|source| !host.sources.iter().any(|old| old == source))
            {
                host.sources.push(source.to_owned());
            }
            if manual.is_some() {
                host.manual = manual;
                host.alias = None;
            }
            let public = discovery.present(host);
            config::write_json(&discovery.path, &next).context("写入主机记录失败")?;
            *hosts = next;
            Ok(Some(public))
        })
        .await?
    }

    pub async fn remove(self: &Arc<Self>, id: &str) -> Result<()> {
        let discovery = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut hosts = discovery.hosts.lock().unwrap();
            let mut next = hosts.clone();
            if next.remove(&id).is_some() {
                config::write_json(&discovery.path, &next).context("写入主机记录失败")?;
                *hosts = next;
            }
            Ok(())
        })
        .await?
    }

    pub async fn rename(self: &Arc<Self>, id: &str, alias: &str) -> Result<Option<PublicHost>> {
        let discovery = self.clone();
        let id = id.to_owned();
        let alias = alias.trim().to_owned();
        tokio::task::spawn_blocking(move || {
            let mut hosts = discovery.hosts.lock().unwrap();
            let mut next = hosts.clone();
            let Some(host) = next
                .get_mut(&id)
                .filter(|host| host.manual.is_some() || discovery.allowed(host.info.ip))
            else {
                return Ok(None);
            };
            if let Some(manual) = &mut host.manual {
                manual.alias = alias;
                host.alias = None;
            } else {
                host.alias = (!alias.is_empty()).then_some(alias);
            }
            let result = discovery.present(host);
            config::write_json(&discovery.path, &next).context("写入主机记录失败")?;
            *hosts = next;
            Ok(Some(result))
        })
        .await?
    }

    async fn resolve_manual(&self, name: &str, port: u16) -> Vec<SocketAddr> {
        let mut seen = HashSet::new();
        let Ok(Ok(addresses)) = timeout(Duration::from_secs(3), lookup_host((name, port))).await
        else {
            return Vec::new();
        };
        addresses
            .map(|address| SocketAddr::new(address.ip().to_canonical(), port))
            .filter(|address| self.can_probe(address.ip(), true) && seen.insert(*address))
            .take(8)
            .collect()
    }

    async fn probe(&self, endpoint: SocketAddr, manual: bool) -> Option<Info> {
        let _permit = self.probes.acquire().await.ok()?;
        if !self.can_probe(endpoint.ip(), manual) || !valid_port(endpoint.port()) {
            return None;
        }
        let socket = timeout(Duration::from_millis(200), TcpStream::connect(endpoint))
            .await
            .ok()?
            .ok()?;
        let request = wire::request(endpoint, "/serverinfo")
            .body(Full::default())
            .ok()?;
        let (status, bytes) = wire::exchange(
            socket,
            request,
            Duration::from_millis(1500),
            wire::MAX_RESPONSE,
        )
        .await
        .ok()?;
        (status == 200)
            .then(|| parse_serverinfo(&bytes, endpoint))
            .flatten()
    }

    pub async fn add(
        self: &Arc<Self>,
        address: &str,
        port: u16,
        alias: &str,
    ) -> Result<Option<PublicHost>> {
        for endpoint in self.resolve_manual(address, port).await {
            if let Some(info) = self.probe(endpoint, true).await {
                let manual = Manual {
                    address: address.into(),
                    port,
                    alias: alias.trim().into(),
                };
                return self
                    .remember(info, Some("manual"), Some(manual), false, None)
                    .await;
            }
        }
        Ok(None)
    }

    async fn check(
        self: &Arc<Self>,
        endpoint: SocketAddr,
        source: Option<&'static str>,
        expected: Option<&str>,
    ) -> Option<PublicHost> {
        let info = self
            .probe(endpoint, source == Some("manual"))
            .await
            .filter(|info| expected.is_none_or(|id| id == info.id))?;
        let preferred = expected
            .is_none()
            .then(|| self.get(&info.id))
            .flatten()
            .filter(|host| host.manual)
            .map(|host| SocketAddr::new(host.ip, host.http_port))
            .filter(|preferred| *preferred != endpoint);
        if let Some(preferred) = preferred {
            if self
                .probe(preferred, true)
                .await
                .is_some_and(|current| current.id == info.id)
            {
                return self.get(&info.id);
            }
        }
        match self
            .remember(info, source, None, expected.is_some(), preferred)
            .await
        {
            Ok(host) => host,
            Err(error) => {
                eprintln!("{error:#}");
                None
            }
        }
    }

    async fn refresh(self: &Arc<Self>) {
        let hosts: Vec<_> = self.hosts.lock().unwrap().values().cloned().collect();
        stream::iter(hosts)
            .for_each_concurrent(PROBES, |host| async move {
                let endpoint = host.info.endpoint();
                let mut manual = match &host.manual {
                    Some(manual) => self.resolve_manual(&manual.address, manual.port).await,
                    None => Vec::new(),
                };
                let tried_saved_address = manual.contains(&endpoint);
                manual.sort_by_key(|address| *address != endpoint);
                for address in manual {
                    if self
                        .check(address, Some("manual"), Some(&host.info.id))
                        .await
                        .is_some()
                    {
                        return;
                    }
                }
                if !tried_saved_address {
                    self.check(
                        endpoint,
                        host.manual.is_some().then_some("manual"),
                        Some(&host.info.id),
                    )
                    .await;
                }
            })
            .await;
    }

    pub fn scan(self: &Arc<Self>) -> bool {
        self.refresh_networks();
        let networks = self.networks.read().unwrap().effective.clone();
        if networks.is_empty() || self.scanning.swap(true, Relaxed) {
            return false;
        }
        let discovery = self.clone();
        tokio::spawn(async move {
            let addresses: BTreeSet<_> = networks.iter().flat_map(|net| net.hosts()).collect();
            stream::iter(addresses)
                .for_each_concurrent(PROBES, |ip| {
                    let probe = discovery.check(
                        SocketAddr::new(ip.into(), DEFAULT_PORT),
                        Some("scan"),
                        None,
                    );
                    async move {
                        probe.await;
                    }
                })
                .await;
            discovery.last_scan.store(now(), Relaxed);
            discovery.scanning.store(false, Relaxed);
        });
        true
    }

    pub fn scanning(&self) -> bool {
        self.scanning.load(Relaxed)
    }

    pub fn last_scan(&self) -> Option<u64> {
        let timestamp = self.last_scan.load(Relaxed);
        (timestamp != 0).then_some(timestamp)
    }

    pub fn mdns_status(&self) -> &str {
        let mdns = self.mdns.lock().unwrap();
        if !mdns.enabled {
            return "disabled";
        }
        match &mdns.listener {
            Some((_, task)) if !task.is_finished() => "listening",
            _ => "unavailable",
        }
    }

    pub fn methods(&self) -> (bool, bool) {
        (
            self.mdns.lock().unwrap().enabled,
            self.auto_scan.load(Relaxed),
        )
    }

    pub fn network_settings(&self) -> NetworkSettings {
        self.networks.read().unwrap().clone()
    }

    fn refresh_networks(&self) {
        let mut networks = self.networks.write().unwrap();
        if networks.automatic {
            networks.refresh();
        }
    }

    pub fn set_methods(
        self: &Arc<Self>,
        mdns_enabled: bool,
        auto_scan: bool,
        networks: Option<NetworkSettings>,
    ) {
        let mut networks_changed = false;
        if let Some(updated) = networks {
            let mut current = self.networks.write().unwrap();
            networks_changed = current.effective != updated.effective;
            *current = updated;
        }
        self.set_mdns(mdns_enabled);
        let was_scanning_automatically = self.auto_scan.swap(auto_scan, Relaxed);
        if auto_scan && (!was_scanning_automatically || networks_changed) {
            self.scan();
        }
    }

    fn set_mdns(self: &Arc<Self>, enabled: bool) {
        let mut mdns = self.mdns.lock().unwrap();
        mdns.enabled = enabled;
        if enabled
            && mdns
                .listener
                .as_ref()
                .is_some_and(|(_, task)| !task.is_finished())
        {
            return;
        }
        if let Some((daemon, task)) = mdns.listener.take() {
            task.abort();
            let _ = daemon.shutdown();
        }
        if enabled {
            match self.start_mdns() {
                Ok(listener) => mdns.listener = Some(listener),
                Err(error) => eprintln!("mDNS 无法启动：{error}。可通过扫描或手动添加发现主机。"),
            }
        }
    }

    pub fn start(self: &Arc<Self>) {
        let (mdns, auto_scan) = self.methods();
        self.set_mdns(mdns);
        let discovery = self.clone();
        tokio::spawn(async move {
            let mut interval = time::interval(Duration::from_secs(25));
            interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                discovery.refresh_networks();
                discovery.refresh().await;
            }
        });
        if auto_scan {
            self.scan();
        }
        let discovery = self.clone();
        tokio::spawn(async move {
            let delay = Duration::from_secs(60);
            let mut interval = time::interval_at(time::Instant::now() + delay, delay);
            interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if discovery.auto_scan.load(Relaxed) {
                    discovery.scan();
                }
            }
        });
    }

    fn start_mdns(self: &Arc<Self>) -> Result<(ServiceDaemon, JoinHandle<()>)> {
        let daemon = ServiceDaemon::new()?;
        let browse = (|| {
            match &self.interfaces {
                Some(interfaces) if !interfaces.is_empty() => {
                    daemon.disable_interface(IfKind::All)?;
                    for ip in interfaces {
                        daemon.enable_interface(IfKind::Addr(*ip))?;
                    }
                }
                _ if self.ipv6_networks.is_empty() => daemon.disable_interface(IfKind::IPv6)?,
                _ => {}
            }
            daemon.browse(SERVICE)
        })();
        let receiver = match browse {
            Ok(receiver) => receiver,
            Err(error) => {
                let _ = daemon.shutdown();
                return Err(error.into());
            }
        };
        let discovery = self.clone();
        let task = tokio::spawn(async move {
            let mut endpoints = HashMap::new();
            while let Ok(event) = receiver.recv_async().await {
                match event {
                    ServiceEvent::ServiceResolved(service) if valid_port(service.get_port()) => {
                        let mut addresses: Vec<_> = service
                            .get_addresses()
                            .iter()
                            .map(|address| address.to_ip_addr().to_canonical())
                            .filter(|ip| discovery.allowed(*ip))
                            .collect();
                        addresses.sort_unstable();
                        addresses.dedup();
                        for ip in addresses {
                            let endpoint = SocketAddr::new(ip, service.get_port());
                            if discovery
                                .check(endpoint, Some("mdns"), None)
                                .await
                                .is_some()
                            {
                                endpoints.insert(service.get_fullname().to_owned(), endpoint);
                                break;
                            }
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, name) => {
                        if let Some(endpoint) = endpoints.remove(&name) {
                            discovery.check(endpoint, Some("mdns"), None).await;
                        }
                    }
                    _ => {}
                }
            }
        });
        Ok((daemon, task))
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeMap, NetworkSettings, ScanInterface, network, parse_serverinfo};

    #[tokio::test]
    async fn refreshing_runtime_state_updates_memory_and_only_address_changes_write_the_file() {
        use super::{Arc, Config, Discovery};
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("hosts.json");
        let discovery = Arc::new(
            Discovery::load(
                &Config {
                    networks: vec!["127.0.0.0/24".into()],
                    ..Config::default()
                },
                file.clone(),
            )
            .unwrap(),
        );
        let xml = br#"<root status_code="200"><uniqueid>fixture-id</uniqueid><hostname>PC</hostname><appversion>7.1.431.-1</appversion></root>"#;
        let mut info = parse_serverinfo(xml, "127.0.0.1:47989".parse().unwrap()).unwrap();
        discovery
            .remember(info.clone(), Some("scan"), None, false, None)
            .await
            .unwrap();
        let saved = std::fs::read(&file).unwrap();
        info.state = "busy".into();
        info.currentgame = Some(7);
        let updated = discovery
            .remember(info.clone(), None, None, true, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.currentgame, Some(7));
        assert_eq!(std::fs::read(&file).unwrap(), saved);
        info.ip = "127.0.0.2".parse().unwrap();
        discovery
            .remember(info, Some("scan"), None, false, None)
            .await
            .unwrap();
        let actual: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(actual["fixture-id"]["ip"], "127.0.0.2");
    }

    #[test]
    fn automatic_ranges_follow_the_selected_interface() {
        let wired = "192.168.20.0/24".parse().unwrap();
        let moved = "192.168.21.0/24".parse().unwrap();
        let wifi = "192.168.30.0/24".parse().unwrap();
        let manual = "10.0.0.0/24".parse().unwrap();
        let mut interfaces = BTreeMap::from([
            (
                "wired".into(),
                ScanInterface {
                    name: "Ethernet".into(),
                    networks: BTreeMap::from([(wired, "192.168.20.2".parse().unwrap())]),
                },
            ),
            (
                "wifi".into(),
                ScanInterface {
                    name: "Wi-Fi".into(),
                    networks: BTreeMap::from([(wifi, "192.168.30.2".parse().unwrap())]),
                },
            ),
        ]);
        let mut settings = NetworkSettings {
            automatic: true,
            interface: Some("wired".into()),
            manual: vec![manual],
            effective: Vec::new(),
        };
        settings.apply_interfaces(&interfaces);
        assert_eq!(settings.effective, [manual, wired]);
        interfaces.get_mut("wired").unwrap().networks =
            BTreeMap::from([(moved, "192.168.21.2".parse().unwrap())]);
        settings.apply_interfaces(&interfaces);
        assert_eq!(settings.effective, [manual, moved]);
        interfaces.remove("wired");
        settings.apply_interfaces(&interfaces);
        assert_eq!(settings.effective, [manual]);
        settings.interface = None;
        settings.apply_interfaces(&interfaces);
        assert_eq!(settings.effective, [manual, wifi]);
    }

    #[test]
    fn accepts_legacy_network_notation() {
        assert_eq!(
            network("192.168.1.0/0.0.0.255", true).unwrap().to_string(),
            "192.168.1.0/24"
        );
        assert_eq!(
            network("192.168.1.1/255.255.255.0", false)
                .unwrap()
                .to_string(),
            "192.168.1.0/24"
        );
        assert!(network("192.168.1.1/24", true).is_err());
        assert_eq!(
            network("127.0.0.1", true).unwrap().to_string(),
            "127.0.0.1/32"
        );
    }

    #[test]
    fn reads_sunshine_compatibility_version_and_custom_ports() {
        let endpoint = "127.0.0.1:48989".parse().unwrap();
        let xml = br#"<root status_code="200"><uniqueid>fixture-id</uniqueid><appversion>7.1.431.-1</appversion><HttpsPort>49000</HttpsPort></root>"#;
        let info = parse_serverinfo(xml, endpoint).unwrap();
        assert_eq!(info.hostname, "127.0.0.1");
        assert_eq!(info.state, "unknown");
        assert_eq!(info.currentgame, None);
        assert_eq!(info.web_ui_port, 48990);
        assert_eq!(info.gamestream_https_port, 49000);
        assert!(
            parse_serverinfo(b"<root><uniqueid>fixture-id</uniqueid></root>", endpoint).is_none()
        );
    }
}
