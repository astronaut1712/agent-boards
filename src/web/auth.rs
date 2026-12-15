//! Who may use the web view: whoever has the link with its random token, or, once a password
//! is set, whoever signs in with it.
//!
//! The password is kept as a salted PBKDF2-SHA256 hash in `~/.config/agent-boards/web.json`,
//! set with `agent-boards serve password`. Signing in gives the browser a random session id in
//! an HttpOnly cookie. Sessions are kept in `web-sessions.json` next to it, as hashes of their
//! ids, so a restart keeps browsers signed in; a new password signs them all out. Wrong
//! passwords are slowed down, and after a few in a row signing in is refused for a while,
//! whoever tries.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::jira;
use crate::util;

/// Shorter passwords are refused: the page may be reachable from the internet.
pub const MIN_LEN: usize = 10;
/// PBKDF2 rounds for a new password (OWASP's advice for PBKDF2-SHA256).
const ROUNDS: u32 = 600_000;
/// A session ends after this long without a visit.
pub const SESSION_IDLE: Duration = Duration::from_secs(7 * 86_400);
const MAX_SESSIONS: usize = 64;
/// This many wrong passwords within `WINDOW`, and signing in is refused until the oldest of
/// them is that old.
const MAX_FAILURES: usize = 5;
const WINDOW: Duration = Duration::from_secs(600);
/// The session cookie.
pub const COOKIE: &str = "agent_boards";

/// A password as it is kept: never the password itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Password {
    /// `pbkdf2-sha256`.
    kdf: String,
    rounds: u32,
    /// Hex.
    salt: String,
    /// Hex.
    hash: String,
}

/// `~/.config/agent-boards/web.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<Password>,
}

pub fn path() -> PathBuf {
    jira::config_dir().join("web.json")
}

impl Password {
    pub fn new(password: &str) -> Result<Password> {
        let salt = random(16)?;
        Ok(Password {
            kdf: "pbkdf2-sha256".into(),
            rounds: ROUNDS,
            salt: hex(&salt),
            hash: hex(&derive(password, &salt, ROUNDS)),
        })
    }

    /// A short digest of the hash, which changes with the password: what the browsers and
    /// devices signed in with it are kept under.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(format!("{}:{}", self.salt, self.hash).as_bytes());
        hex(&digest[..8])
    }

    pub fn verify(&self, password: &str) -> bool {
        let (Some(salt), Some(want)) = (unhex(&self.salt), unhex(&self.hash)) else {
            return false;
        };
        if self.kdf != "pbkdf2-sha256" || self.rounds == 0 || want.len() != 32 {
            return false;
        }
        ct_eq(&derive(password, &salt, self.rounds), &want)
    }
}

fn derive(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.as_bytes(), salt, rounds)
}

/// The saved password, if one is set.
pub fn load() -> Result<Option<Password>> {
    let path = path();
    let shown = util::short_path(&path);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {shown}")),
    };
    let settings: Settings = serde_json::from_str(&text).with_context(|| {
        format!(
            "reading {shown}; fix it, or set the password again with `agent-boards serve password`"
        )
    })?;
    Ok(settings.password)
}

/// Saves the password, or removes it; the file is readable by you only.
pub fn save(password: Option<Password>) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let path = path();
    if password.is_none() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&Settings { password })? + "\n";
    // Written next to it, then moved over it: never half a file.
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("writing {}", util::short_path(&tmp)))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Asks for a new password on the terminal, twice, without showing it.
pub fn ask_new() -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!("run it in a terminal: it asks for the password");
    }
    loop {
        let first = ask(&format!(
            "New password for the web view ({MIN_LEN} characters or more): "
        ))?;
        if first.chars().count() < MIN_LEN {
            eprintln!("That's shorter than {MIN_LEN} characters. The page may be on the internet.");
            continue;
        }
        if ask("Once more: ")? != first {
            eprintln!("They don't match. Try again.");
            continue;
        }
        return Ok(first);
    }
}

/// Reads a line from the terminal without echoing it.
pub(super) fn ask(prompt: &str) -> Result<String> {
    use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal;
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    terminal::enable_raw_mode()?;
    let read = || -> Result<Option<String>> {
        let mut s = String::new();
        loop {
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Enter => return Ok(Some(s)),
                KeyCode::Esc => return Ok(None),
                KeyCode::Char('c' | 'd') if ctrl => return Ok(None),
                KeyCode::Char('u') if ctrl => s.clear(),
                KeyCode::Backspace => {
                    s.pop();
                }
                KeyCode::Char(c) if !ctrl => s.push(c),
                _ => {}
            }
        }
    };
    let result = read();
    let _ = terminal::disable_raw_mode();
    eprintln!();
    result?.ok_or_else(|| anyhow!("cancelled"))
}

/// The browsers signed in, and when each was last seen.
#[derive(Default)]
pub struct Sessions {
    /// By the SHA-256 of their id: when each was last seen, and when that was last saved, in
    /// Unix seconds.
    seen: HashMap<String, (i64, i64)>,
    /// Those closed or let go here: never saved again, whatever another server saved meanwhile.
    gone: HashSet<String>,
    /// The fingerprint of the password they signed in with; without one they aren't saved.
    password: Option<String>,
}

/// `~/.config/agent-boards/web-sessions.json`.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// `Password::fingerprint` of the password they signed in with.
    password: String,
    /// The SHA-256 of each session's id, and when it was last seen, in Unix seconds.
    sessions: BTreeMap<String, i64>,
}

/// A session's last visit is saved again at most this often, in seconds.
const SAVE_SEEN: i64 = 3600;

fn sessions_path() -> PathBuf {
    jira::config_dir().join("web-sessions.json")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn idle() -> i64 {
    SESSION_IDLE.as_secs() as i64
}

/// What the cookie holds stays out of the file: only its digest is kept.
fn digest(id: &str) -> String {
    hex(&Sha256::digest(id.as_bytes()))
}

impl Sessions {
    /// The sessions saved for this password that are still alive.
    pub fn load(password: &Password) -> Sessions {
        let password = password.fingerprint();
        let now = now();
        let seen = read_saved()
            .filter(|s| s.password == password)
            .map(|s| {
                s.sessions
                    .into_iter()
                    .filter(|(_, at)| now - at < idle())
                    .map(|(key, at)| (key, (at, at)))
                    .collect()
            })
            .unwrap_or_default();
        Sessions {
            seen,
            gone: HashSet::new(),
            password: Some(password),
        }
    }

    /// A new session; the least recently seen goes when there are too many.
    pub fn open(&mut self) -> Result<String> {
        let now = now();
        let expired: Vec<String> = self
            .seen
            .iter()
            .filter(|(_, (at, _))| now - at >= idle())
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.seen.remove(&key);
        }
        while self.seen.len() >= MAX_SESSIONS {
            let oldest = self
                .seen
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    self.seen.remove(&key);
                    self.gone.insert(key);
                }
                None => break,
            };
        }
        let id = hex(&random(32)?);
        self.seen.insert(digest(&id), (now, 0));
        self.save();
        Ok(id)
    }

    /// Whether `id` is a live session. A visit keeps it alive.
    pub fn touch(&mut self, id: &str) -> bool {
        let key = digest(id);
        let now = now();
        let stale = match self.seen.get_mut(&key) {
            Some((at, saved)) if now - *at < idle() => {
                *at = now;
                now - *saved >= SAVE_SEEN
            }
            Some(_) => {
                self.seen.remove(&key);
                return false;
            }
            None => return false,
        };
        if stale {
            self.save();
        }
        true
    }

    pub fn close(&mut self, id: &str) {
        let key = digest(id);
        self.seen.remove(&key);
        self.gone.insert(key);
        self.save();
    }

    /// Saves them with those another server (the dashboard's, say) saved, if it has the same
    /// password. A session that can't be saved just won't outlive the server.
    fn save(&mut self) {
        let Some(password) = &self.password else {
            return;
        };
        let now = now();
        let mut sessions = read_saved()
            .filter(|s| &s.password == password)
            .map(|s| s.sessions)
            .unwrap_or_default();
        for (key, (at, _)) in &self.seen {
            let kept = sessions.entry(key.clone()).or_insert(*at);
            *kept = (*kept).max(*at);
        }
        sessions.retain(|key, at| now - *at < idle() && !self.gone.contains(key));
        while sessions.len() > MAX_SESSIONS {
            let oldest = sessions
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => sessions.remove(&key),
                None => break,
            };
        }
        let saved = Saved {
            password: password.clone(),
            sessions,
        };
        let Ok(text) = serde_json::to_string_pretty(&saved) else {
            return;
        };
        if util::write_private(&sessions_path(), (text + "\n").as_bytes()).is_ok() {
            for (_, saved) in self.seen.values_mut() {
                *saved = now;
            }
        }
    }
}

fn read_saved() -> Option<Saved> {
    let text = std::fs::read_to_string(sessions_path()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Counts wrong passwords, whoever sends them.
#[derive(Default)]
pub struct Limiter {
    failures: VecDeque<Instant>,
}

impl Limiter {
    /// How long until signing in is allowed again, when too many passwords were wrong lately.
    pub fn wait(&mut self) -> Option<Duration> {
        while self.failures.front().is_some_and(|t| t.elapsed() >= WINDOW) {
            self.failures.pop_front();
        }
        let oldest = self.failures.front()?;
        (self.failures.len() >= MAX_FAILURES).then(|| WINDOW.saturating_sub(oldest.elapsed()))
    }

    pub fn failed(&mut self) {
        self.failures.push_back(Instant::now());
    }
}

/// The session cookie for `id`; `Secure` when the browser came over HTTPS (a tunnel).
pub fn cookie(id: &str, https: bool) -> String {
    let secure = if https { "; Secure" } else { "" };
    format!(
        "{COOKIE}={id}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{secure}",
        SESSION_IDLE.as_secs()
    )
}

/// Tells the browser to forget the session cookie.
pub fn cookie_gone() -> String {
    format!("{COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax")
}

/// A random 128-bit token as hex, for the link.
pub fn token() -> Result<String> {
    Ok(hex(&random(16)?))
}

/// `n` bytes from the system's randomness.
fn random(n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Compares two byte strings without giving away where they differ.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}
