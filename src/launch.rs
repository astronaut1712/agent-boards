//! Starting a new agent: which folders to offer, which command to run, and a new terminal tab
//! (WezTerm or tmux, else a Terminal.app window) that runs it.
//!
//! The command is typed into the new tab's shell rather than run directly, so it gets the
//! user's own `PATH` and shell setup, ends up in the shell history, and the tab stays open
//! when the agent exits.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration as StdDuration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::model::{Agent, AgentKind, Status};
use crate::send;
use crate::util::{self, str_field};

/// How far back past sessions count as recent.
const RECENT_DAYS: i64 = 90;

/// A folder agents have worked in.
#[derive(Debug, Clone, Serialize)]
pub struct Folder {
    pub path: PathBuf,
    /// When an agent last worked there.
    pub last: Option<DateTime<Utc>>,
    /// Which agents did, most recent first.
    pub agents: Vec<AgentKind>,
    /// An agent is running there now.
    pub running: bool,
}

/// The CLI each agent is started with.
pub fn program(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Kiro => "kiro-cli",
        AgentKind::Gemini => "gemini",
        AgentKind::Antigravity => "agy",
        AgentKind::OpenCode => "opencode",
        AgentKind::Copilot => "copilot",
        AgentKind::CursorAgent => "cursor-agent",
        AgentKind::Aider => "aider",
        AgentKind::Amp => "amp",
        AgentKind::Qwen => "qwen",
        AgentKind::Crush => "crush",
        AgentKind::Droid => "droid",
    }
}

/// The command for a new session: the CLI plus the on/off switches (`--v3`, `--yolo`…) a
/// running session of the same agent was started with. Switches that take a value, and
/// session-specific ones (resume, print…), are left out.
pub fn default_command(kind: AgentKind, running: &[Agent]) -> String {
    const SKIP: [&str; 9] = [
        "--resume",
        "--continue",
        "--print",
        "--session-id",
        "--fork-session",
        "--version",
        "--help",
        "--last",
        "--json",
    ];
    let flags: Vec<String> = running
        .iter()
        .find(|a| a.kind == kind)
        .map(|a| {
            let words: Vec<&str> = a.command.split_whitespace().skip(1).collect();
            words
                .iter()
                .enumerate()
                .filter(|(i, w)| {
                    let valued = words.get(i + 1).is_some_and(|next| !next.starts_with('-'));
                    w.starts_with("--") && w.len() > 2 && !w.contains('=') && !valued
                })
                .map(|(_, w)| *w)
                .filter(|w| !SKIP.contains(w))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    std::iter::once(program(kind).to_owned())
        .chain(flags)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Agents to offer: running ones and those with their data on this machine, in the usual
/// order.
pub fn available(running: &[Agent]) -> Vec<AgentKind> {
    let home = util::home();
    let has = |p: PathBuf| p.exists();
    let mut kinds: Vec<AgentKind> = running.iter().map(|a| a.kind).collect();
    let dirs = [
        (
            AgentKind::Claude,
            util::env_dir("CLAUDE_CONFIG_DIR", ".claude"),
        ),
        (AgentKind::Codex, util::env_dir("CODEX_HOME", ".codex")),
        (AgentKind::Kiro, home.join(".kiro")),
        (AgentKind::Gemini, home.join(".gemini").join("tmp")),
        (
            AgentKind::Antigravity,
            home.join(".gemini").join("antigravity-cli"),
        ),
        (
            AgentKind::OpenCode,
            home.join(".local").join("share").join("opencode"),
        ),
        (AgentKind::Copilot, home.join(".copilot")),
        (AgentKind::Qwen, home.join(".qwen")),
        (AgentKind::Droid, home.join(".factory")),
    ];
    kinds.extend(
        dirs.into_iter()
            .filter(|(_, d)| has(d.clone()))
            .map(|(k, _)| k),
    );
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Folders agents worked in, most recent first: where agents run now, then past sessions
/// from each agent's own records.
pub fn folders(running: &[Agent]) -> Vec<Folder> {
    let since = Utc::now() - Duration::days(RECENT_DAYS);
    let mut seen: Vec<(PathBuf, DateTime<Utc>, AgentKind)> = Vec::new();
    let now = Utc::now();
    for a in running {
        if let Some(cwd) = &a.cwd {
            seen.push((cwd.clone(), now, a.kind));
        }
    }
    claude(&mut seen, since);
    codex(&mut seen, since);
    kiro(&mut seen, since);
    gemini(&mut seen, since);
    antigravity(&mut seen, since);

    let running_dirs: Vec<&PathBuf> = running.iter().filter_map(|a| a.cwd.as_ref()).collect();
    let mut by_path: HashMap<PathBuf, Folder> = HashMap::new();
    seen.sort_by_key(|(_, t, _)| std::cmp::Reverse(*t));
    for (path, t, kind) in seen {
        let f = by_path.entry(path.clone()).or_insert_with(|| Folder {
            running: running_dirs.contains(&&path),
            path,
            last: Some(t),
            agents: Vec::new(),
        });
        if !f.agents.contains(&kind) {
            f.agents.push(kind);
        }
    }
    let home = util::home();
    let mut out: Vec<Folder> = by_path
        .into_values()
        .filter(|f| f.path != home && f.path.is_dir())
        .collect();
    out.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.path.cmp(&b.path)));
    out
}

fn modified(p: &Path) -> Option<DateTime<Utc>> {
    let t: SystemTime = fs::metadata(p).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(t))
}

/// The first `cwd` among the first lines of a JSONL file.
fn cwd_in(path: &Path, lines: usize) -> Option<PathBuf> {
    let file = fs::File::open(path).ok()?;
    BufReader::new(file.take(256 * 1024))
        .lines()
        .take(lines)
        .map_while(Result::ok)
        .filter(|l| l.contains("\"cwd\""))
        .find_map(|l| {
            let v: Value = serde_json::from_str(&l).ok()?;
            let cwd = str_field(&v, "cwd")
                .or_else(|| v.get("payload").and_then(|p| str_field(p, "cwd")))?;
            Some(PathBuf::from(cwd))
        })
}

/// Claude Code: the newest transcript of each project directory says where it ran.
fn claude(out: &mut Vec<(PathBuf, DateTime<Utc>, AgentKind)>, since: DateTime<Utc>) {
    let root = util::env_dir("CLAUDE_CONFIG_DIR", ".claude").join("projects");
    for dir in util::read_dir(&root) {
        let newest = util::read_dir(&dir)
            .into_iter()
            .filter(|f| f.extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|f| Some((modified(&f)?, f)))
            .max_by_key(|(t, _)| *t);
        let Some((t, file)) = newest.filter(|(t, _)| *t >= since) else {
            continue;
        };
        if let Some(cwd) = cwd_in(&file, 40) {
            out.push((cwd, t, AgentKind::Claude));
        }
    }
}

/// Codex: each rollout starts with the session's `cwd`.
fn codex(out: &mut Vec<(PathBuf, DateTime<Utc>, AgentKind)>, since: DateTime<Utc>) {
    let root = util::env_dir("CODEX_HOME", ".codex").join("sessions");
    for year in util::read_dir(&root) {
        for month in util::read_dir(&year) {
            for day in util::read_dir(&month) {
                for f in util::read_dir(&day) {
                    let Some(t) = modified(&f).filter(|t| *t >= since) else {
                        continue;
                    };
                    if let Some(cwd) = cwd_in(&f, 2) {
                        out.push((cwd, t, AgentKind::Codex));
                    }
                }
            }
        }
    }
}

/// Kiro: `session.json` lists the session's workspace folders.
fn kiro(out: &mut Vec<(PathBuf, DateTime<Utc>, AgentKind)>, since: DateTime<Utc>) {
    let root = util::home().join(".kiro").join("sessions");
    for ws in util::read_dir(&root) {
        for dir in util::read_dir(&ws) {
            let f = dir.join("session.json");
            let Some(t) = modified(&f).filter(|t| *t >= since) else {
                continue;
            };
            let Some(v) = fs::read(&f)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            else {
                continue;
            };
            let paths = ["workspacePaths", "rootPaths"].iter().find_map(|k| {
                v.get(*k)
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
            });
            for p in paths.into_iter().flatten().filter_map(Value::as_str) {
                out.push((PathBuf::from(p), t, AgentKind::Kiro));
            }
        }
    }
}

/// Gemini CLI: each project's temp directory names its folder in `.project_root`.
fn gemini(out: &mut Vec<(PathBuf, DateTime<Utc>, AgentKind)>, since: DateTime<Utc>) {
    let root = util::home().join(".gemini").join("tmp");
    for dir in util::read_dir(&root) {
        let Ok(path) = fs::read_to_string(dir.join(".project_root")) else {
            continue;
        };
        let t = modified(&dir.join("chats")).or_else(|| modified(&dir));
        if let Some(t) = t.filter(|t| *t >= since) {
            out.push((PathBuf::from(path.trim()), t, AgentKind::Gemini));
        }
    }
}

/// Antigravity: every prompt in `history.jsonl` carries its workspace.
fn antigravity(out: &mut Vec<(PathBuf, DateTime<Utc>, AgentKind)>, since: DateTime<Utc>) {
    let path = util::home()
        .join(".gemini")
        .join("antigravity-cli")
        .join("history.jsonl");
    let Ok(mut file) = fs::File::open(&path) else {
        return;
    };
    // Recent prompts are at the end.
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(512 * 1024)));
    let mut latest: HashMap<String, DateTime<Utc>> = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (Some(ws), Some(t)) = (
            str_field(&v, "workspace"),
            v.get("timestamp").and_then(util::parse_ts),
        ) else {
            continue;
        };
        let e = latest.entry(ws.to_owned()).or_insert(t);
        *e = (*e).max(t);
    }
    for (ws, t) in latest {
        if t >= since {
            out.push((PathBuf::from(ws), t, AgentKind::Antigravity));
        }
    }
}

/// Where a new tab opened.
pub struct Launched {
    pub place: String,
}

/// How long a new session gets to come up before its prompt is given up on.
const START_TIMEOUT: StdDuration = StdDuration::from_secs(90);

/// New sessions that get a prompt once they are up. Each carries a `T` of the caller's (a
/// ticket key, say) to tell them apart.
pub struct Handoffs<T> {
    pending: Vec<Handoff<T>>,
}

pub struct Handoff<T> {
    pub kind: AgentKind,
    pub dir: PathBuf,
    pub prompt: String,
    pub tag: T,
    /// Sessions already running when it started, so they aren't taken for it.
    known: HashSet<u32>,
    since: Instant,
}

/// What became of a hand-off.
pub enum Handed<T> {
    /// The prompt went to the new session.
    Sent {
        handoff: Handoff<T>,
        pid: u32,
        place: String,
    },
    Failed {
        handoff: Handoff<T>,
        error: String,
    },
    /// No session came up in time.
    Lost {
        handoff: Handoff<T>,
    },
}

impl<T> Default for Handoffs<T> {
    fn default() -> Self {
        Handoffs {
            pending: Vec::new(),
        }
    }
}

impl<T> Handoffs<T> {
    /// Starts `kind` in a new tab in `dir`; `prompt` follows once the session is up.
    pub fn start(
        &mut self,
        kind: AgentKind,
        dir: &Path,
        prompt: String,
        tag: T,
        running: &[Agent],
    ) -> Result<Launched> {
        // Sessions report their folder with symlinks resolved (`/tmp` is `/private/tmp`).
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let launched = spawn(&dir, &default_command(kind, running))?;
        self.pending.push(Handoff {
            kind,
            dir,
            prompt,
            tag,
            known: running.iter().map(|a| a.pid).collect(),
            since: Instant::now(),
        });
        Ok(launched)
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Handoff<T>> {
        self.pending.iter()
    }

    /// Types each prompt into its session once that is up; call it with every snapshot.
    pub fn poll(&mut self, agents: &[Agent]) -> Vec<Handed<T>> {
        let mut done = Vec::new();
        for h in std::mem::take(&mut self.pending) {
            // A new session may have no session data yet ("running"); give it a few seconds
            // to draw its prompt.
            let up = agents.iter().find(|a| {
                a.kind == h.kind
                    && !h.known.contains(&a.pid)
                    && a.cwd.as_deref() == Some(h.dir.as_path())
                    && matches!(a.status, Status::Waiting | Status::Idle | Status::Running)
                    && (Utc::now() - a.started_at).num_seconds() >= 6
            });
            match up.map(|a| a.pid) {
                Some(pid) => {
                    let sent = send::locate(pid).and_then(|pane| {
                        send::send(&pane, &h.prompt)?;
                        Ok(pane.describe())
                    });
                    done.push(match sent {
                        Ok(place) => Handed::Sent {
                            handoff: h,
                            pid,
                            place,
                        },
                        Err(e) => Handed::Failed {
                            handoff: h,
                            error: e.to_string(),
                        },
                    });
                }
                None if h.since.elapsed() > START_TIMEOUT => done.push(Handed::Lost { handoff: h }),
                None => self.pending.push(h),
            }
        }
        done
    }
}

/// Which terminal gets the new tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    Tmux,
    WezTerm,
    Terminal,
}

fn ok(cmd: &mut Command) -> bool {
    cmd.output().is_ok_and(|o| o.status.success())
}

/// The terminal agent-boards runs in, or else a running WezTerm, or Terminal.app.
fn host() -> Host {
    if std::env::var_os("TMUX").is_some() {
        Host::Tmux
    } else if std::env::var_os("WEZTERM_PANE").is_some()
        || ok(Command::new("wezterm").args(["cli", "list"]))
    {
        Host::WezTerm
    } else {
        Host::Terminal
    }
}

fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A string as one shell word.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Opens a new tab in `dir` and types `command` into it.
pub fn spawn(dir: &Path, command: &str) -> Result<Launched> {
    open_tab(dir, command, true)
}

/// Opens a new tab in the home folder that runs the dashboard (this program).
pub fn board() -> Result<Launched> {
    let me = std::env::current_exe().context("finding agent-boards itself")?;
    open_tab(&util::home(), &quote(&me.to_string_lossy()), false)
}

/// `spawn`; `agent` says whether it is an agent, which goes through `agent-boards run` in
/// Terminal.app so that it can be read and typed into there too.
fn open_tab(dir: &Path, command: &str, agent: bool) -> Result<Launched> {
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    // Only printable text gets typed, as with `send`.
    let command: String = command.chars().filter(|c| !c.is_control()).collect();
    let command = command.trim();
    if command.is_empty() {
        bail!("no command to run");
    }
    let cwd = dir.to_string_lossy().into_owned();
    match host() {
        Host::Tmux => {
            let pane = output(Command::new("tmux").args([
                "new-window",
                "-c",
                &cwd,
                "-P",
                "-F",
                "#{pane_id}",
            ]))?;
            output(Command::new("tmux").args(["send-keys", "-t", &pane, "-l", command]))?;
            output(Command::new("tmux").args(["send-keys", "-t", &pane, "Enter"]))?;
            Ok(Launched {
                place: format!("tmux window {pane}"),
            })
        }
        Host::WezTerm => {
            let mut spawn = Command::new("wezterm");
            spawn.args(["cli", "spawn", "--cwd", &cwd]);
            // Outside WezTerm (the notch app), open the tab next to the pane in focus.
            if std::env::var_os("WEZTERM_PANE").is_none()
                && let Some(pane) = focused_wezterm_pane()
            {
                spawn.args(["--pane-id", &pane.to_string()]);
            }
            let pane = output(&mut spawn)?;
            output(Command::new("wezterm").args([
                "cli",
                "send-text",
                "--pane-id",
                &pane,
                "--no-paste",
                "--",
                &format!("{command}\r"),
            ]))?;
            let _ =
                output(Command::new("wezterm").args(["cli", "activate-pane", "--pane-id", &pane]));
            if std::env::var_os("WEZTERM_PANE").is_none() {
                let _ = output(Command::new("open").args(["-a", "WezTerm"]));
            }
            Ok(Launched {
                place: format!("WezTerm tab (pane {pane})"),
            })
        }
        Host::Terminal => {
            let wrapped = match std::env::current_exe() {
                Ok(me) if agent => format!("{} run {command}", quote(&me.to_string_lossy())),
                _ => command.to_owned(),
            };
            let line = format!("cd {} && {wrapped}", quote(&cwd));
            let script = line.replace('\\', "\\\\").replace('"', "\\\"");
            output(Command::new("osascript").args([
                "-e",
                &format!("tell application \"Terminal\" to do script \"{script}\""),
                "-e",
                "tell application \"Terminal\" to activate",
            ]))?;
            Ok(Launched {
                place: "Terminal window".into(),
            })
        }
    }
}

fn focused_wezterm_pane() -> Option<u64> {
    let out = Command::new("wezterm")
        .args(["cli", "list-clients", "--format", "json"])
        .output()
        .ok()?;
    let clients: Vec<Value> = serde_json::from_slice(&out.stdout).ok()?;
    // The client used most recently.
    clients
        .iter()
        .min_by_key(|c| {
            c.pointer("/idle_time/secs")
                .and_then(Value::as_u64)
                .unwrap_or(u64::MAX)
        })
        .and_then(|c| c.get("focused_pane_id")?.as_u64())
}
