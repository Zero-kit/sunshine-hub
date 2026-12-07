use crate::{config, wire};
use anyhow::{Context, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::{HeaderMap, header};
use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::IpAddr,
    num::NonZeroU32,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

const COOKIE: &str = "moonlight_hub_session";
const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const ATTEMPT_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
struct State {
    account: Option<Account>,
    verified: Option<[u8; 32]>,
    sessions: HashMap<[u8; 32], Session>,
    failures: HashMap<IpAddr, (Instant, u8)>,
}

pub struct Access {
    path: PathBuf,
    setup_code: Option<String>,
    state: Mutex<State>,
}

#[derive(Serialize, Deserialize)]
struct Account {
    username: String,
    #[serde(flatten)]
    secret: Secret,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Secret {
    Hashed { salt: [u8; 16], verifier: [u8; 32] },
    Legacy { password: String },
}

const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

impl Account {
    fn hashed(username: String, password: &str) -> anyhow::Result<Self> {
        let mut salt = [0; 16];
        getrandom::fill(&mut salt).map_err(|error| anyhow::anyhow!("{error}"))?;
        let mut verifier = [0; 32];
        let basic = wire::basic_auth(&username, password);
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ITERATIONS,
            &salt,
            basic.as_bytes(),
            &mut verifier,
        );
        Ok(Self {
            username,
            secret: Secret::Hashed { salt, verifier },
        })
    }

    fn accepts(&self, value: &[u8]) -> bool {
        match &self.secret {
            Secret::Legacy { password } => bool::from(
                wire::basic_auth(&self.username, password)
                    .as_bytes()
                    .ct_eq(value),
            ),
            Secret::Hashed { salt, verifier } => pbkdf2::verify(
                pbkdf2::PBKDF2_HMAC_SHA256,
                ITERATIONS,
                salt,
                value,
                verifier,
            )
            .is_ok(),
        }
    }
}

impl State {
    fn authenticate(&mut self, value: &[u8], peer: IpAddr) -> bool {
        let digest: [u8; 32] = Sha256::digest(value).into();
        if self
            .verified
            .as_ref()
            .is_some_and(|old| bool::from(old.ct_eq(&digest)))
        {
            return true;
        }
        let now = Instant::now();
        self.failures.retain(|_, (until, _)| *until > now);
        if self.limited(peer) {
            return false;
        }
        if self
            .account
            .as_ref()
            .is_some_and(|account| account.accepts(value))
        {
            self.verified = Some(digest);
            self.failures.remove(&peer);
            return true;
        }
        if self.failures.len() < 1024 || self.failures.contains_key(&peer) {
            self.failures
                .entry(peer)
                .or_insert((now + ATTEMPT_WINDOW, 0))
                .1 += 1;
        }
        false
    }

    fn limited(&self, peer: IpAddr) -> bool {
        self.failures
            .get(&peer)
            .is_some_and(|(until, count)| *until > Instant::now() && *count >= 12)
    }
}

struct Session {
    expires: Instant,
    authority: String,
    revoked: watch::Sender<()>,
}

pub struct SessionLease {
    expires: Instant,
    revoked: watch::Receiver<()>,
}

impl SessionLease {
    pub async fn end(mut self) {
        tokio::select! {
            _ = tokio::time::sleep_until(self.expires.into()) => {}
            _ = self.revoked.changed() => {}
        }
    }
}

pub enum SignIn {
    Accepted(String),
    Invalid,
    Limited,
}

pub enum AccountUpdate {
    Invalid,
    Unchanged,
    Updated,
}

impl Access {
    pub fn load(
        path: PathBuf,
        managed: bool,
        legacy: Option<(String, String)>,
        remote: bool,
    ) -> anyhow::Result<Option<Self>> {
        if !managed && legacy.is_none() {
            return Ok(None);
        }
        let saved: Option<Account> = config::read_private_json(&path)?;
        let account = match (saved, legacy) {
            (
                Some(
                    account @ Account {
                        secret: Secret::Hashed { .. },
                        ..
                    },
                ),
                _,
            ) => Some(account),
            (_, Some((username, password))) => Some(Account {
                username,
                secret: Secret::Legacy { password },
            }),
            (saved, None) => saved,
        };
        if let Some(account) = &account {
            ensure!(
                config::valid_username(&account.username),
                "Hub 登录账号无效"
            );
            if let Secret::Legacy { password } = &account.secret {
                ensure!(!password.is_empty(), "Hub 登录密码无效");
            }
        }
        let setup_code = if remote && account.is_none() {
            let mut bytes = [0; 12];
            getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
            let code = URL_SAFE_NO_PAD.encode(bytes);
            eprintln!("Hub 首次设置验证码：{code}");
            Some(code)
        } else {
            None
        };
        Ok(Some(Self {
            path,
            setup_code,
            state: Mutex::new(State {
                account,
                ..State::default()
            }),
        }))
    }

    pub fn pending(&self) -> bool {
        self.state.lock().unwrap().account.is_none()
    }

    pub fn permits_setup(&self, local: bool, code: &str) -> bool {
        local
            || self
                .setup_code
                .as_deref()
                .is_some_and(|expected| bool::from(expected.as_bytes().ct_eq(code.as_bytes())))
    }

    pub fn initialize(&self, username: String, password: &str) -> anyhow::Result<bool> {
        let mut state = self.state.lock().unwrap();
        if state.account.is_some() {
            return Ok(false);
        }
        let account = Account::hashed(username, password)?;
        config::write_json(&self.path, &account)?;
        state.account = Some(account);
        Ok(true)
    }

    pub fn username(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .account
            .as_ref()
            .map(|account| account.username.clone())
    }

    pub fn change_account(
        &self,
        current: &str,
        username: Option<&str>,
        next: Option<&str>,
        peer: IpAddr,
    ) -> anyhow::Result<AccountUpdate> {
        let mut state = self.state.lock().unwrap();
        let Some(account) = state.account.as_ref() else {
            return Ok(AccountUpdate::Invalid);
        };
        let previous = account.username.clone();
        if !state.authenticate(wire::basic_auth(&previous, current).as_bytes(), peer) {
            return Ok(AccountUpdate::Invalid);
        }
        let username = username.unwrap_or(&previous);
        let next = next.unwrap_or(current);
        if username == previous && next == current {
            return Ok(AccountUpdate::Unchanged);
        }
        let account = Account::hashed(username.to_owned(), next)?;
        config::write_json(&self.path, &account)?;
        *state = State {
            account: Some(account),
            ..State::default()
        };
        Ok(AccountUpdate::Updated)
    }

    pub fn accepts_basic(&self, value: &[u8], peer: IpAddr) -> bool {
        self.state.lock().unwrap().authenticate(value, peer)
    }

    pub fn session(&self, headers: &HeaderMap, authority: &str) -> Option<SessionLease> {
        let key = cookie_key(headers)?;
        let state = self.state.lock().unwrap();
        let session = state.sessions.get(&key)?;
        if session.expires <= Instant::now() || session.authority != authority {
            return None;
        }
        Some(SessionLease {
            expires: session.expires,
            revoked: session.revoked.subscribe(),
        })
    }

    pub fn sign_in(
        &self,
        credentials: &str,
        headers: &HeaderMap,
        authority: &str,
        peer: IpAddr,
    ) -> anyhow::Result<SignIn> {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        if !state.authenticate(credentials.as_bytes(), peer) {
            return Ok(if state.limited(peer) {
                SignIn::Limited
            } else {
                SignIn::Invalid
            });
        }
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)
            .map_err(|error| anyhow::anyhow!("{error}"))
            .context("无法生成 Hub 会话")?;
        let value = URL_SAFE_NO_PAD.encode(secret);
        state.failures.remove(&peer);
        remove_session(&mut state, headers, authority);
        state.sessions.retain(|_, session| session.expires > now);
        if state.sessions.len() >= 128 {
            let oldest = *state
                .sessions
                .iter()
                .min_by_key(|(_, session)| session.expires)
                .expect("session limit is positive")
                .0;
            state.sessions.remove(&oldest);
        }
        state.sessions.insert(
            Sha256::digest(value.as_bytes()).into(),
            Session {
                expires: now + LIFETIME,
                authority: authority.to_owned(),
                revoked: watch::channel(()).0,
            },
        );
        Ok(SignIn::Accepted(value))
    }

    pub fn sign_out(&self, headers: &HeaderMap, authority: &str) {
        remove_session(&mut self.state.lock().unwrap(), headers, authority);
    }
}

fn remove_session(state: &mut State, headers: &HeaderMap, authority: &str) {
    if let Some(key) = cookie_key(headers) {
        if state
            .sessions
            .get(&key)
            .is_some_and(|session| session.authority == authority)
        {
            state.sessions.remove(&key);
        }
    }
}

fn cookie_key(headers: &HeaderMap) -> Option<[u8; 32]> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(value) = value.to_str() else { continue };
        for part in value.split(';') {
            if let Some((name, token)) = part.trim().split_once('=') {
                if name == COOKIE && token.len() == 43 {
                    return Some(Sha256::digest(token.as_bytes()).into());
                }
            }
        }
    }
    None
}

pub fn cookie(token: Option<&str>, secure: bool) -> String {
    let age = token.map_or(0, |_| LIFETIME.as_secs());
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={age}{secure}",
        token.unwrap_or_default(),
    )
}
