//! Whether a newer agent-boards is out. The dashboard and `agent-boards stream` (which the
//! notch app reads) ask GitHub for the latest release at most once a day, with `curl`, in the
//! background, and keep the answer in `~/.config/agent-boards/update.json`. Nothing is sent
//! but the request itself. `AGENT_BOARDS_NO_UPDATE_CHECK=1` turns the check off.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{jira, util};

/// Where the releases are.
const REPO: &str = "astronaut1712/agent-boards";
/// How old the last answer may get before GitHub is asked again.
const FRESH_HOURS: i64 = 24;
/// How often a long-running dashboard or stream looks again (the file, mostly).
const EVERY: Duration = Duration::from_secs(3600);

/// A newer release, and how to get it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Update {
    pub version: String,
    /// Its release page.
    pub url: String,
    /// How to update, for the way this copy was installed.
    pub how: String,
}

/// What the last check found.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    checked: Option<DateTime<Utc>>,
    latest: Option<String>,
    url: Option<String>,
    /// The newest version the dashboard told about already.
    told: Option<String>,
}

impl Saved {
    fn load() -> Saved {
        std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let path = path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, text + "\n");
        }
    }
}

fn path() -> std::path::PathBuf {
    jira::config_dir().join("update.json")
}

fn off() -> bool {
    std::env::var_os("AGENT_BOARDS_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Looks for a newer release now and every hour after, in the background, and hands over the
/// first one found (and any newer one later).
pub fn watch(tx: Sender<Update>) {
    if off() {
        return;
    }
    thread::spawn(move || {
        let mut last: Option<String> = None;
        loop {
            if let Some(u) = check()
                && last.as_deref() != Some(u.version.as_str())
            {
                last = Some(u.version.clone());
                if tx.send(u).is_err() {
                    return;
                }
            }
            thread::sleep(EVERY);
        }
    });
}

/// The newer release, if there is one: as last seen, asking GitHub again when that was a day
/// ago or more, which can take a few seconds.
fn check() -> Option<Update> {
    let mut saved = Saved::load();
    let due = saved
        .checked
        .is_none_or(|t| (Utc::now() - t).num_hours() >= FRESH_HOURS);
    if due && let Some((latest, url)) = fetch() {
        saved.checked = Some(Utc::now());
        saved.latest = Some(latest);
        saved.url = Some(url);
        saved.save();
    }
    newer(saved.latest.as_deref()?, saved.url.as_deref())
}

/// `latest` as an update, when it is newer than this one.
fn newer(latest: &str, url: Option<&str>) -> Option<Update> {
    let this = parse(env!("CARGO_PKG_VERSION"))?;
    if parse(latest)? <= this {
        return None;
    }
    Some(Update {
        version: latest.to_owned(),
        url: url.map_or_else(
            || format!("https://github.com/{REPO}/releases/latest"),
            str::to_owned,
        ),
        how: how(),
    })
}

/// Whether the dashboard hasn't told about this version yet; from now on it has.
pub fn first_time(version: &str) -> bool {
    let mut saved = Saved::load();
    if saved.told.as_deref() == Some(version) {
        return false;
    }
    saved.told = Some(version.to_owned());
    saved.save();
    true
}

/// The latest release's version and page, from GitHub.
fn fetch() -> Option<(String, String)> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "10"])
        .args(["-H", "Accept: application/vnd.github+json"])
        .args(["-A", concat!("agent-boards/", env!("CARGO_PKG_VERSION"))])
        .arg(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let tag = v.get("tag_name")?.as_str()?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    // Only a plain version, which is all that gets shown.
    parse(version)?;
    let page = format!("https://github.com/{REPO}/releases/tag/v{version}");
    Some((version.to_owned(), page))
}

/// `X.Y.Z` as numbers to compare; anything else isn't a release.
fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.trim().split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// How to get the new version, by where this copy lives.
fn how() -> String {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_default();
    how_for(&exe, &util::home())
}

fn how_for(exe: &Path, home: &Path) -> String {
    let path = exe.to_string_lossy();
    if path.contains("/Caskroom/") || path.contains("/Cellar/") {
        "brew upgrade agent-boards".into()
    } else if path.contains("/_npx/") {
        "npx agent-boards@latest".into()
    } else if path.contains("/node_modules/") {
        "npm update -g agent-boards".into()
    } else if exe.starts_with(home.join(".cargo")) {
        // Built from the source, with `make install`.
        "git pull && make install".into()
    } else {
        "download it from the release page".into()
    }
}
