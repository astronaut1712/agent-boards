//! Web Push: the notices of the page (an agent needs you, finished or failed; the guard raised
//! an alert) sent to a phone or a browser even while the page is closed or the phone locked.
//!
//! A device turns pushes on from the page's settings: the browser makes a subscription with the
//! push service it uses (Google's for Chrome, Apple's for Safari, Mozilla's for Firefox) and
//! the page hands it to the server. The server then posts each notice to that service,
//! encrypted for the browser alone (RFC 8291) and signed with a key of its own (VAPID, RFC
//! 8292), and the service delivers it. Sending needs no account anywhere; it needs the server
//! running, and `curl`.
//!
//! The key and the devices are kept in `~/.config/agent-boards/push.json`, readable by you
//! only. A subscription lives at the page's address, so pushes are offered only at an address
//! that stays the same: your own domain's tunnel, or this machine. Devices are tied to the
//! password they signed in with: a new password stops pushes to all of them.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, KeyInit, Mac};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::lock;
use crate::collector::Snapshot;
use crate::guard::Level;
use crate::model::{Agent, Status};
use crate::view::{self, Sort};
use crate::{jira, output, util};

/// Who the push services may contact about the pushes (VAPID's `sub`).
const CONTACT: &str = "https://github.com/astronaut1712/agent-boards";
/// The record size of the encrypted body: one record holds any notice.
const RECORD: u32 = 4096;

type HmacSha256 = Hmac<Sha256>;

/// HMAC-SHA-256 of the parts, one after another.
fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC takes any key");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

/// A secret key from the system's randomness.
fn new_key() -> Result<SecretKey> {
    // A random 32 bytes are a valid key but for odds of about 2^-128; try again then.
    for _ in 0..8 {
        if let Ok(key) = SecretKey::from_slice(&random::<32>()?) {
            return Ok(key);
        }
    }
    bail!("couldn't make a key")
}

/// `N` bytes from the system's randomness.
fn random<const N: usize>() -> Result<[u8; N]> {
    use std::io::Read;
    let mut buf = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf)
}

/// A public key as the 65 bytes of its uncompressed point.
fn point(key: &PublicKey) -> Vec<u8> {
    key.to_sec1_point(false).as_bytes().to_vec()
}

/// Encrypts a push message for the browser whose public key (`p256dh`, 65 bytes) and secret
/// (`auth`, 16 bytes) its subscription gave: the body of the request to the push service.
fn encrypt(ua_public: &[u8], auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    encrypt_with(&new_key()?, &random::<16>()?, ua_public, auth, plaintext)
}

/// RFC 8291 with this sender key and salt: one `aes128gcm` record (RFC 8188).
fn encrypt_with(
    sender: &SecretKey,
    salt: &[u8; 16],
    ua_public: &[u8],
    auth: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    use aes_gcm::aead::Aead;
    use aes_gcm::{Aes128Gcm, KeyInit as _, Nonce};
    let ua = PublicKey::from_sec1_bytes(ua_public).map_err(|_| anyhow!("not a P-256 key"))?;
    let shared =
        p256::elliptic_curve::ecdh::diffie_hellman(sender.to_nonzero_scalar(), ua.as_affine());
    let as_public = point(&sender.public_key());
    // The shared secret and the browser's secret make the input key; the salt, the key for
    // this message and its nonce.
    let prk_key = hmac(auth, &[shared.raw_secret_bytes().as_slice()]);
    let ikm = hmac(&prk_key, &[b"WebPush: info\0", ua_public, &as_public, &[1]]);
    let prk = hmac(salt, &[&ikm]);
    let cek = hmac(&prk, &[b"Content-Encoding: aes128gcm\0", &[1]]);
    let nonce = hmac(&prk, &[b"Content-Encoding: nonce\0", &[1]]);
    // The last (and only) record ends with 2, and no padding.
    let mut record = plaintext.to_vec();
    record.push(2);
    if record.len() + 16 > RECORD as usize {
        bail!("the notice is too long to push");
    }
    let cipher = Aes128Gcm::new_from_slice(&cek[..16]).map_err(|_| anyhow!("bad key size"))?;
    let nonce = Nonce::try_from(&nonce[..12]).map_err(|_| anyhow!("bad nonce size"))?;
    let sealed = cipher
        .encrypt(&nonce, record.as_slice())
        .map_err(|_| anyhow!("couldn't encrypt the notice"))?;
    // The header: the salt, the record size, the sender's key (as the key id); then the record.
    let mut body = Vec::with_capacity(16 + 4 + 1 + 65 + sealed.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(&as_public);
    body.extend_from_slice(&sealed);
    Ok(body)
}

/// The `Authorization` header for a push to `endpoint`: a JWT that the server signs with its
/// key, good for 12 hours, and the key to check it with (RFC 8292).
fn vapid(key: &SecretKey, endpoint: &str, now: i64) -> Result<String> {
    use p256::ecdsa::signature::Signer;
    let audience = origin(endpoint).ok_or_else(|| anyhow!("not an https address"))?;
    let header = util::base64url(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = util::base64url(
        serde_json::json!({ "aud": audience, "exp": now + 12 * 3600, "sub": CONTACT })
            .to_string()
            .as_bytes(),
    );
    let signing = p256::ecdsa::SigningKey::from(key);
    let input = format!("{header}.{claims}");
    let signature: p256::ecdsa::Signature = signing.sign(input.as_bytes());
    Ok(format!(
        "vapid t={input}.{}, k={}",
        util::base64url(&signature.to_bytes()),
        util::base64url(&point(&key.public_key()))
    ))
}

/// `https://host` of an https address.
fn origin(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .filter(|h| !h.is_empty())?;
    Some(format!("https://{host}"))
}

/// The push services a subscription may name, with their subdomains: any other address is
/// refused, so the server can't be made to post elsewhere.
const SERVICES: [&str; 4] = [
    "fcm.googleapis.com",
    "push.services.mozilla.com",
    "push.apple.com",
    "notify.windows.com",
];
/// The most devices kept; the one turned on longest ago goes for a new one.
const MAX_DEVICES: usize = 20;
const MAX_ENDPOINT: usize = 2048;
/// A device whose page asked this lately is watching the page, which shows what changes; what
/// it hasn't seen once it stops asking is pushed then.
const WATCHING: Duration = Duration::from_secs(12);
/// How long a push service keeps a notice for a device that is off, in seconds.
const TTL: u32 = 12 * 3600;

/// A notice, as it is pushed.
#[derive(Debug, Clone)]
struct Notice {
    /// The agent's pid; 0 for the notice that pushes are on.
    pid: u32,
    /// `input`, `waiting`, `failed`, `guard`, or `test`.
    kind: &'static str,
    title: String,
    body: String,
}

impl Notice {
    /// What the service worker shows: one notification per agent, replaced by its next one.
    fn payload(&self, at: i64) -> Vec<u8> {
        let (tag, url) = match self.pid {
            0 => ("ab-test".to_owned(), "/".to_owned()),
            pid => (format!("ab-{pid}"), format!("/#a{pid}")),
        };
        serde_json::json!({
            "title": self.title,
            "body": self.body,
            "tag": tag,
            "url": url,
            "kind": self.kind,
            "at": at,
        })
        .to_string()
        .into_bytes()
    }

    /// Delivered as soon as can be, unless it only says an agent finished.
    fn urgency(&self) -> &'static str {
        if self.kind == "waiting" {
            "normal"
        } else {
            "high"
        }
    }

    /// A newer notice of the same agent replaces one the service still holds.
    fn topic(&self) -> String {
        match self.pid {
            0 => "ab-test".to_owned(),
            pid => format!("ab-{pid}"),
        }
    }
}

/// `~/.config/agent-boards/push.json`.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// The server's key, its 32 bytes in base64url: the subscriptions are made for it.
    key: String,
    /// `Password::fingerprint` of the password the devices signed in with.
    password: String,
    devices: Vec<Device>,
}

/// A browser that takes pushes: its subscription.
#[derive(Clone, Serialize, Deserialize)]
struct Device {
    /// Ours, random: how the page names its device.
    id: String,
    /// Where to post its pushes, at its push service; a secret of sorts, never logged.
    endpoint: String,
    /// Its key and secret to encrypt for, base64url.
    p256dh: String,
    auth: String,
    /// When pushes were turned on, in Unix seconds.
    added: i64,
}

/// A subscription as the browser gives it (`PushSubscription.toJSON()`).
#[derive(Deserialize)]
pub struct Subscription {
    pub endpoint: String,
    keys: Keys,
}

#[derive(Deserialize)]
struct Keys {
    p256dh: String,
    auth: String,
}

fn path() -> PathBuf {
    jira::config_dir().join("push.json")
}

/// Where the lock is that one server holds while it sends the pushes.
fn lock_path() -> PathBuf {
    jira::config_dir().join("push.lock")
}

/// What goes to the log: the dashboard's footer, or stderr.
pub type Log = Box<dyn Fn(String) + Send>;

/// The pushes of one server.
pub struct Push {
    inner: Arc<Inner>,
    /// The pushes to send, in order, by a thread of their own; it ends when this goes.
    queue: Mutex<Option<Sender<(String, Notice)>>>,
}

struct Inner {
    /// `Password::fingerprint` of the server's password.
    password: String,
    state: Mutex<State>,
    /// The agents as of the last snapshot; none before the first.
    last: Mutex<Option<Last>>,
    /// Held while this server is the one that sends: a second agent-boards serving at the same
    /// time would push each notice again. And whether it said that another one sends.
    sender: Mutex<(Option<File>, bool)>,
}

#[derive(Default)]
struct State {
    /// The key, once someone turned pushes on.
    key: Option<SecretKey>,
    devices: Vec<Device>,
    /// The devices whose page asked lately: when, and what was told since.
    watching: HashMap<String, (Instant, Vec<Notice>)>,
}

/// The agents as of a snapshot.
struct Last {
    /// Each agent's status, by pid and start.
    status: HashMap<(u32, i64), Status>,
    /// The ids of the guard's findings.
    findings: HashSet<String>,
}

impl Push {
    /// Pushes for the devices signed in with this password (its fingerprint).
    pub fn new(password: String) -> Push {
        let inner = Inner {
            password,
            state: Mutex::default(),
            last: Mutex::new(None),
            sender: Mutex::new((None, false)),
        };
        // The devices that turned pushes on before; what can't be read is said when a page
        // asks for pushes, or one is sent.
        let _ = inner.reload(&mut lock(&inner.state));
        Push {
            inner: Arc::new(inner),
            queue: Mutex::new(None),
        }
    }

    /// The server's public key, base64url, for the browser to subscribe with: made the first
    /// time it is asked for.
    pub fn key(&self) -> Result<String> {
        let mut state = lock(&self.inner.state);
        self.inner.reload(&mut state)?;
        if state.key.is_none() {
            state.key = Some(new_key()?);
            self.inner.save(&state)?;
        }
        let key = state.key.as_ref().expect("made above");
        Ok(util::base64url(&point(&key.public_key())))
    }

    /// Takes a device's subscription, or takes it again; gives the device's id, its push
    /// service, and whether it is new.
    pub fn add(&self, sub: &Subscription) -> Result<(String, String, bool)> {
        let service = service(&sub.endpoint)?.to_owned();
        let p256dh = util::base64_decode(&sub.keys.p256dh)
            .filter(|k| k.len() == 65 && PublicKey::from_sec1_bytes(k).is_ok())
            .ok_or_else(|| anyhow!("the subscription's p256dh isn't a P-256 key"))?;
        let auth = util::base64_decode(&sub.keys.auth)
            .filter(|a| a.len() == 16)
            .ok_or_else(|| anyhow!("the subscription's auth isn't 16 bytes"))?;
        let mut state = lock(&self.inner.state);
        self.inner.reload(&mut state)?;
        if state.key.is_none() {
            bail!("ask for the key first (GET /api/push)");
        }
        let (id, new) = match state
            .devices
            .iter()
            .position(|d| d.endpoint == sub.endpoint)
        {
            Some(i) => {
                let d = &mut state.devices[i];
                d.p256dh = util::base64url(&p256dh);
                d.auth = util::base64url(&auth);
                (d.id.clone(), false)
            }
            None => {
                while state.devices.len() >= MAX_DEVICES {
                    let oldest = (0..state.devices.len()).min_by_key(|&i| state.devices[i].added);
                    match oldest {
                        Some(i) => state.devices.remove(i),
                        None => break,
                    };
                }
                let id: String = random::<16>()?.iter().map(|b| format!("{b:02x}")).collect();
                state.devices.push(Device {
                    id: id.clone(),
                    endpoint: sub.endpoint.clone(),
                    p256dh: util::base64url(&p256dh),
                    auth: util::base64url(&auth),
                    added: chrono::Utc::now().timestamp(),
                });
                (id, true)
            }
        };
        self.inner.save(&state)?;
        Ok((id, service, new))
    }

    /// Stops pushes to the device with this subscription; gives its push service, if it had
    /// pushes on.
    pub fn remove(&self, endpoint: &str) -> Result<Option<String>> {
        let mut state = lock(&self.inner.state);
        self.inner.reload(&mut state)?;
        let Some(i) = state.devices.iter().position(|d| d.endpoint == endpoint) else {
            return Ok(None);
        };
        let gone = state.devices.remove(i);
        state.watching.remove(&gone.id);
        self.inner.save(&state)?;
        Ok(service(&gone.endpoint).ok().map(str::to_owned))
    }

    /// Pushes a notice that pushes are on to the device, and waits for its push service to take
    /// it: what goes wrong is what the page then says.
    pub fn test(&self, id: &str) -> Result<()> {
        let notice = Notice {
            pid: 0,
            kind: "test",
            title: "agent-boards".into(),
            body: "Pushes are on: agents tell you here when they need you, finish or fail.".into(),
        };
        self.inner.send(id, &notice).map(|_| ())
    }

    /// The device's page is watching: what changes shows there, so it isn't pushed for now.
    pub fn watched(&self, id: &str) {
        let mut state = lock(&self.inner.state);
        if state.devices.iter().any(|d| d.id == id) {
            state
                .watching
                .insert(id.to_owned(), (Instant::now(), Vec::new()));
        }
    }

    /// Tells the devices what changed since the last snapshot. `log` makes the logger for the
    /// thread that sends, the first time there is something to send.
    pub fn publish(&self, snapshot: &Snapshot, log: impl FnOnce() -> Log) {
        let notices = {
            let mut last = lock(&self.inner.last);
            let notices = last
                .as_ref()
                .map(|l| notices(l, &snapshot.agents))
                .unwrap_or_default();
            *last = Some(Last::of(&snapshot.agents));
            notices
        };
        let mut send = Vec::new();
        {
            let mut state = lock(&self.inner.state);
            // The devices as saved: turned on before a restart, or through another server. What
            // can't be read is said when a push is sent.
            if !notices.is_empty() {
                let _ = self.inner.reload(&mut state);
            }
            let State {
                devices, watching, ..
            } = &mut *state;
            for d in devices.iter() {
                match watching.get_mut(&d.id) {
                    Some((at, held)) if at.elapsed() < WATCHING => {
                        held.extend(notices.iter().cloned())
                    }
                    _ => send.extend(notices.iter().map(|n| (d.id.clone(), n.clone()))),
                }
            }
            // A page that stopped asking didn't see what it was holding.
            watching.retain(|id, (at, held)| {
                if at.elapsed() < WATCHING {
                    return true;
                }
                send.extend(held.drain(..).map(|n| (id.clone(), n)));
                false
            });
        }
        if send.is_empty() {
            return;
        }
        let mut queue = lock(&self.queue);
        if queue.is_none() {
            let (tx, rx) = mpsc::channel();
            let (inner, log) = (Arc::clone(&self.inner), log());
            let started = std::thread::Builder::new()
                .name("web-push".into())
                .spawn(move || inner.run(rx, log));
            if started.is_err() {
                return;
            }
            *queue = Some(tx);
        }
        if let Some(tx) = queue.as_ref() {
            for job in send {
                let _ = tx.send(job);
            }
        }
    }
}

impl Last {
    fn of(agents: &[Agent]) -> Last {
        Last {
            status: agents
                .iter()
                .map(|a| ((a.pid, a.started_at.timestamp()), a.status))
                .collect(),
            findings: agents
                .iter()
                .flat_map(|a| a.guard.iter().map(|f| f.id.clone()))
                .collect(),
        }
    }
}

/// What changed since `last`, as the page tells it: an agent needs you, finished its turn or
/// failed; the guard raised alerts.
fn notices(last: &Last, agents: &[Agent]) -> Vec<Notice> {
    let mut agents: Vec<&Agent> = agents.iter().collect();
    view::sort(&mut agents, Sort::Attention);
    let title = |a: &Agent, says: &str| util::one_line(&format!("{} {says}", a.name()), 120);
    let mut out = Vec::new();
    for a in &agents {
        let Some(was) = last.status.get(&(a.pid, a.started_at.timestamp())) else {
            continue;
        };
        if *was == a.status {
            continue;
        }
        let (kind, says) = match (was, a.status) {
            (_, Status::Input) => ("input", "needs you"),
            (Status::Working, Status::Waiting) => ("waiting", "finished"),
            (_, Status::Failed) => ("failed", "failed"),
            _ => continue,
        };
        out.push(Notice {
            pid: a.pid,
            kind,
            title: title(a, says),
            body: output::what(a).unwrap_or_default(),
        });
    }
    let alerts: Vec<(&Agent, &crate::guard::Finding)> = agents
        .iter()
        .flat_map(|a| a.guard.iter().map(move |f| (*a, f)))
        .filter(|(_, f)| f.level == Level::Alert && !last.findings.contains(&f.id))
        .collect();
    if let Some((a, f)) = alerts.first() {
        let more = match alerts.len() {
            1 => String::new(),
            n => format!(" (+{})", n - 1),
        };
        out.push(Notice {
            pid: a.pid,
            kind: "guard",
            title: util::one_line(&format!("{}: {}{more}", a.name(), f.why), 120),
            body: util::truncate(&f.what, 160),
        });
    }
    out
}

/// The push service of a subscription's address, when it is one of `SERVICES`.
fn service(endpoint: &str) -> Result<&str> {
    let refuse = || anyhow!("that isn't the address of a push service agent-boards knows");
    if endpoint.len() > MAX_ENDPOINT
        || !endpoint
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    {
        return Err(refuse());
    }
    let rest = endpoint.strip_prefix("https://").ok_or_else(refuse)?;
    let host = rest.split('/').next().unwrap_or_default();
    let known = SERVICES
        .iter()
        .any(|s| host == *s || host.strip_suffix(s).is_some_and(|sub| sub.ends_with('.')));
    if !known || rest.len() == host.len() {
        return Err(refuse());
    }
    Ok(host)
}

impl Inner {
    /// Sends what comes in the queue, in order, until the server goes.
    fn run(&self, rx: Receiver<(String, Notice)>, log: Log) {
        for (id, notice) in rx {
            if !self.may_send(&log) {
                continue;
            }
            if let Err(e) = self.send(&id, &notice) {
                log(format!("web: {e:#}"));
            }
        }
    }

    /// Whether this server is the one that sends: the first to take the lock, until it stops.
    fn may_send(&self, log: &Log) -> bool {
        use std::os::unix::fs::OpenOptionsExt;
        let mut held = lock(&self.sender);
        if held.0.is_some() {
            return true;
        }
        let path = lock_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(file) = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
        else {
            return true;
        };
        match file.try_lock() {
            Ok(()) => {
                *held = (Some(file), false);
                true
            }
            Err(_) => {
                if !held.1 {
                    log("web: another agent-boards that serves the page sends the pushes".into());
                    held.1 = true;
                }
                false
            }
        }
    }

    /// Pushes the notice to the device, unless it is gone; drops a device its push service
    /// no longer knows.
    fn send(&self, id: &str, notice: &Notice) -> Result<()> {
        let (key, device) = {
            let mut state = lock(&self.state);
            self.reload(&mut state)?;
            let device = state.devices.iter().find(|d| d.id == id).cloned();
            match (state.key.clone(), device) {
                (Some(key), Some(device)) => (key, device),
                _ => return Ok(()),
            }
        };
        let host = service(&device.endpoint)?.to_owned();
        let (Some(p256dh), Some(auth)) = (
            util::base64_decode(&device.p256dh),
            util::base64_decode(&device.auth),
        ) else {
            bail!(
                "a device's keys are damaged in {}",
                util::short_path(&path())
            );
        };
        let now = chrono::Utc::now().timestamp();
        let body = encrypt(&p256dh, &auth, &notice.payload(now))?;
        let headers = [
            ("Authorization", vapid(&key, &device.endpoint, now)?),
            ("TTL", TTL.to_string()),
            ("Urgency", notice.urgency().to_owned()),
            ("Topic", notice.topic()),
            ("Content-Encoding", "aes128gcm".to_owned()),
            ("Content-Type", "application/octet-stream".to_owned()),
        ];
        let (code, said) = post(&device.endpoint, &headers, &body)
            .with_context(|| format!("couldn't push to {host}"))?;
        match code {
            200..=299 => Ok(()),
            // It unsubscribed, or the subscription ran out.
            404 | 410 => {
                let mut state = lock(&self.state);
                state.devices.retain(|d| d.id != id);
                state.watching.remove(id);
                self.save(&state)?;
                bail!("{host} no longer takes pushes for a device ({code}); dropped it")
            }
            _ => bail!(
                "{host} refused a push ({code}{})",
                match said.is_empty() {
                    true => String::new(),
                    false => format!(": {said}"),
                }
            ),
        }
    }

    /// Reads push.json again, for what another server changed; devices signed in with another
    /// password are dropped.
    fn reload(&self, state: &mut State) -> Result<()> {
        let path = path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                state.key = None;
                state.devices.clear();
                return Ok(());
            }
            Err(e) => {
                return Err(e).with_context(|| format!("reading {}", util::short_path(&path)));
            }
        };
        let saved: Saved = serde_json::from_str(&text)
            .with_context(|| format!("reading {}; fix or remove it", util::short_path(&path)))?;
        let key = util::base64_decode(&saved.key)
            .and_then(|k| SecretKey::from_slice(&k).ok())
            .ok_or_else(|| anyhow!("the key in {} is damaged", util::short_path(&path)))?;
        state.key = Some(key);
        state.devices = match saved.password == self.password {
            true => saved.devices,
            false => Vec::new(),
        };
        Ok(())
    }

    fn save(&self, state: &State) -> Result<()> {
        let Some(key) = &state.key else {
            return Ok(());
        };
        let saved = Saved {
            key: util::base64url(&key.to_bytes()),
            password: self.password.clone(),
            devices: state.devices.clone(),
        };
        let text = serde_json::to_string_pretty(&saved)? + "\n";
        util::write_private(&path(), text.as_bytes())
    }
}

/// Posts the body to a push service with `curl`, which gets the address and the headers on its
/// stdin, so they stay out of the process list; the body is in a file of its own while it
/// runs. Gives the status and the start of what the service said.
fn post(endpoint: &str, headers: &[(&str, String)], body: &[u8]) -> Result<(u16, String)> {
    use std::io::{Read, Write};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let file =
        std::env::temp_dir().join(format!("agent-boards-push.{}.{nanos}", std::process::id()));
    util::write_private(&file, body)?;
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let mut config = format!("url = {}\n", quote(endpoint));
    for (name, value) in headers {
        config.push_str(&format!(
            "header = {}\n",
            quote(&format!("{name}: {value}"))
        ));
    }
    config.push_str(&format!(
        "data-binary = {}\n",
        quote(&format!("@{}", file.display()))
    ));
    let result = (|| -> Result<(u16, String)> {
        let mut child = Command::new("curl")
            .args(["-sS", "--max-time", "15", "--proto", "=https"])
            .args(["-o", "-", "-w", "\n%{http_code}", "-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running curl")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(config.as_bytes())?;
        }
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            stdout.take(64 * 1024).read_to_end(&mut out)?;
        }
        let mut err = String::new();
        if let Some(stderr) = child.stderr.take() {
            let _ = stderr.take(4096).read_to_string(&mut err);
        }
        let status = child.wait()?;
        let out = String::from_utf8_lossy(&out);
        let (said, code) = out.rsplit_once('\n').unwrap_or(("", &out));
        match code.trim().parse::<u16>() {
            Ok(code) if code > 0 => Ok((code, util::one_line(&util::redact(said), 200))),
            _ if !status.success() => bail!("{}", util::one_line(err.trim(), 200)),
            _ => bail!("no answer"),
        }
    })();
    let _ = std::fs::remove_file(&file);
    result
}
