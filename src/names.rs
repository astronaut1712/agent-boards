//! Names given to agents (`e` on the dashboard, the pencil on the web page), kept in
//! `~/.config/agent-boards/names.json` for as long as the process runs.
//!
//! A name belongs to one process: it is filed under the pid and the time the process started,
//! so a new agent that gets a reused pid starts without it. A session id would not do: Claude
//! Code's `/clear` starts a new session in the same process.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::model::Agent;
use crate::{jira, util};

/// A name is cut to this many characters.
pub const MAX: usize = 60;
/// Names of processes started longer ago than this are dropped when the file is written.
const KEEP_DAYS: i64 = 30;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    /// `<pid>@<start time in Unix seconds>` → the name.
    names: BTreeMap<String, String>,
}

pub fn path() -> PathBuf {
    jira::config_dir().join("names.json")
}

fn key(pid: u32, started: i64) -> String {
    format!("{pid}@{started}")
}

fn load() -> File {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Gives each agent the name it was given, if it has one.
pub fn apply(agents: &mut [Agent]) {
    let file = load();
    for a in agents {
        a.label = file
            .names
            .get(&key(a.pid, a.started_at.timestamp()))
            .cloned();
    }
}

/// A name as it is kept: one line of printable text, cut to `MAX` characters.
pub fn clean(name: &str) -> String {
    let one: String = name
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let words: Vec<&str> = one.split_whitespace().collect();
    words.join(" ").chars().take(MAX).collect()
}

/// Names the agent with this pid and start time, or takes its name away when `name` is
/// empty. Gives the name as kept.
pub fn set(pid: u32, started: i64, name: &str) -> Result<Option<String>> {
    let name = clean(name);
    let mut file = load();
    let oldest = Utc::now().timestamp() - KEEP_DAYS * 86_400;
    file.names.retain(|k, _| {
        k.split_once('@')
            .and_then(|(_, t)| t.parse::<i64>().ok())
            .is_some_and(|t| t >= oldest)
    });
    let key = key(pid, started);
    if name.is_empty() {
        file.names.remove(&key);
    } else {
        file.names.insert(key, name.clone());
    }
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written aside and moved in place, so a reader never sees half a file.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&file)? + "\n")
        .with_context(|| format!("writing {}", util::short_path(&tmp)))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", util::short_path(&path)))?;
    Ok(Some(name).filter(|n| !n.is_empty()))
}
