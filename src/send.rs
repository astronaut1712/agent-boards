//! Typing a prompt into an agent's terminal.
//!
//! None of the agent CLIs accept input from outside their own terminal, so we find the tmux
//! or WezTerm pane that hosts the agent, or the `agent-boards run` that started it in any
//! other terminal, and send the text there as a paste followed by Enter, exactly as if it had
//! been typed.

use std::collections::HashMap;
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::run;

/// A terminal pane we can type into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pane {
    Tmux(String),
    WezTerm(u64),
    /// An agent that `agent-boards run` started, by the pid it started, and the terminal app
    /// that shows it.
    Run {
        pid: u32,
        app: String,
    },
}

impl Pane {
    pub fn describe(&self) -> String {
        match self {
            Pane::Tmux(id) => format!("tmux pane {id}"),
            Pane::WezTerm(id) => format!("WezTerm pane {id}"),
            Pane::Run { app, .. } => format!("{app} (agent-boards run)"),
        }
    }
}

/// `pid` and its ancestors, innermost first, each with its TTY (wrappers like `kiro-cli-term`
/// and `agent-boards run` add a PTY).
fn ancestry(pid: u32) -> Result<Vec<(u32, Option<String>)>> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,tty="])
        .output()
        .context("running ps")?;
    let mut procs: HashMap<u32, (u32, String)> = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (Some(p), Some(pp)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(p), Ok(pp)) = (p.parse(), pp.parse()) else {
            continue;
        };
        procs.insert(p, (pp, parts.next().unwrap_or("").to_owned()));
    }
    let mut chain = Vec::new();
    let mut cur = pid;
    for _ in 0..32 {
        let Some((ppid, tty)) = procs.get(&cur) else {
            break;
        };
        let tty = (!tty.is_empty() && !tty.starts_with('?')).then(|| format!("/dev/{tty}"));
        chain.push((cur, tty));
        if *ppid <= 1 {
            break;
        }
        cur = *ppid;
    }
    Ok(chain)
}

fn tmux_panes() -> HashMap<String, String> {
    let Ok(out) = Command::new("tmux")
        .args(["list-panes", "-a", "-F", "#{pane_tty} #{pane_id}"])
        .output()
    else {
        return HashMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(tty, id)| (tty.to_owned(), id.to_owned()))
        .collect()
}

fn wezterm_panes() -> HashMap<String, u64> {
    let Ok(out) = Command::new("wezterm")
        .args(["cli", "list", "--format", "json"])
        .output()
    else {
        return HashMap::new();
    };
    let panes: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    panes
        .iter()
        .filter_map(|p| {
            Some((
                p.get("tty_name")?.as_str()?.to_owned(),
                p.get("pane_id")?.as_u64()?,
            ))
        })
        .collect()
}

/// Finds the pane hosting `pid`: the innermost terminal in its ancestry that tmux, WezTerm or
/// `agent-boards run` knows about (an agent inside tmux inside WezTerm goes to the tmux pane).
pub fn locate(pid: u32) -> Result<Pane> {
    find(pid, true)
}

/// `locate`, with or without the terminals of `agent-boards run`.
fn find(pid: u32, runs: bool) -> Result<Pane> {
    let chain = ancestry(pid)?;
    let mut ttys: Vec<&str> = Vec::new();
    for tty in chain.iter().filter_map(|(_, t)| t.as_deref()) {
        if !ttys.contains(&tty) {
            ttys.push(tty);
        }
    }
    if ttys.is_empty() {
        bail!("pid {pid} has no terminal (it may run in an app or as a background job)");
    }
    let tmux = tmux_panes();
    let wezterm = wezterm_panes();
    for (p, tty) in &chain {
        if runs && let Some(app) = run::app(*p) {
            return Ok(Pane::Run { pid: *p, app });
        }
        let Some(tty) = tty else { continue };
        if let Some(id) = tmux.get(tty) {
            return Ok(Pane::Tmux(id.clone()));
        }
        if let Some(id) = wezterm.get(tty) {
            return Ok(Pane::WezTerm(*id));
        }
    }
    Err(anyhow!(
        "no tmux or WezTerm pane owns {} — start the agent with `agent-boards run` (in any \
         terminal) or inside tmux or WezTerm to reach it",
        ttys.join(", ")
    ))
}

fn run(cmd: &mut Command) -> Result<()> {
    let out = cmd
        .output()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Pastes `text` into the pane and presses Enter.
pub fn send(pane: &Pane, text: &str) -> Result<()> {
    // Control characters could drive the agent's UI (Esc, Ctrl-C...); only printable text goes.
    let text: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let text = text.trim();
    if text.is_empty() {
        bail!("nothing to send");
    }
    match pane {
        Pane::WezTerm(id) => {
            let id = id.to_string();
            run(Command::new("wezterm").args(["cli", "send-text", "--pane-id", &id, "--", text]))?;
            // Let the agent take in the paste before Enter submits it.
            thread::sleep(Duration::from_millis(150));
            run(Command::new("wezterm").args([
                "cli",
                "send-text",
                "--pane-id",
                &id,
                "--no-paste",
                "--",
                "\r",
            ]))
        }
        Pane::Tmux(id) => {
            const BUFFER: &str = "agent-boards";
            run(Command::new("tmux").args(["set-buffer", "-b", BUFFER, "--", text]))?;
            // -p: bracketed paste when the app asked for it; -d: drop our buffer afterwards.
            run(Command::new("tmux").args(["paste-buffer", "-p", "-d", "-b", BUFFER, "-t", id]))?;
            thread::sleep(Duration::from_millis(150));
            run(Command::new("tmux").args(["send-keys", "-t", id, "Enter"]))
        }
        Pane::Run { pid, .. } => {
            run::paste(*pid, text)?;
            thread::sleep(Duration::from_millis(150));
            run::key(*pid, "enter")
        }
    }
}

/// What the pane shows right now, with its color escapes.
pub fn capture(pane: &Pane) -> Result<String> {
    grab(pane, true, 0)
}

/// What the pane shows, with up to `history` lines of its scrollback above, with its color
/// escapes.
pub fn capture_back(pane: &Pane, history: usize) -> Result<String> {
    grab(pane, true, history)
}

/// What the pane shows right now, as plain text.
pub fn screen(pane: &Pane) -> Result<String> {
    grab(pane, false, 0)
}

fn grab(pane: &Pane, escapes: bool, history: usize) -> Result<String> {
    let mut cmd = match pane {
        Pane::WezTerm(id) => {
            let mut cmd = Command::new("wezterm");
            cmd.args(["cli", "get-text", "--pane-id", &id.to_string()]);
            if escapes {
                cmd.arg("--escapes");
            }
            if history > 0 {
                cmd.arg(format!("--start-line=-{history}"));
            }
            cmd
        }
        Pane::Tmux(id) => {
            let mut cmd = Command::new("tmux");
            cmd.args(["capture-pane", "-p", "-t", id]);
            if escapes {
                cmd.arg("-e");
            }
            if history > 0 {
                cmd.args(["-S", &format!("-{history}")]);
            }
            cmd
        }
        Pane::Run { pid, .. } => return run::screen(*pid, escapes, history),
    };
    let out = cmd.output().context("reading the pane")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A key to press in an agent's own prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Enter,
    Char(char),
}

/// Presses keys in the pane, one at a time, as typed (not as a paste).
pub fn keys(pane: &Pane, keys: &[Key]) -> Result<()> {
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            // Some UIs read a burst of keys as one input; give each its own.
            thread::sleep(Duration::from_millis(60));
        }
        match pane {
            Pane::WezTerm(id) => {
                let text = match key {
                    Key::Up => "\x1b[A".to_owned(),
                    Key::Down => "\x1b[B".to_owned(),
                    Key::Enter => "\r".to_owned(),
                    Key::Char(c) => c.to_string(),
                };
                run(Command::new("wezterm").args([
                    "cli",
                    "send-text",
                    "--pane-id",
                    &id.to_string(),
                    "--no-paste",
                    "--",
                    &text,
                ]))?;
            }
            Pane::Tmux(id) => {
                let mut cmd = Command::new("tmux");
                cmd.args(["send-keys", "-t", id]);
                match key {
                    Key::Up => cmd.arg("Up"),
                    Key::Down => cmd.arg("Down"),
                    Key::Enter => cmd.arg("Enter"),
                    Key::Char(c) => cmd.args(["-l", &c.to_string()]),
                };
                run(&mut cmd)?;
            }
            Pane::Run { pid, .. } => {
                let name = match key {
                    Key::Up => "up".to_owned(),
                    Key::Down => "down".to_owned(),
                    Key::Enter => "enter".to_owned(),
                    Key::Char(c) => c.to_string(),
                };
                run::key(*pid, &name)?;
            }
        }
    }
    Ok(())
}

/// Brings a pane to the front: its tab and window in the terminal, then the terminal app.
pub fn focus(pane: &Pane) -> Result<()> {
    match pane {
        Pane::WezTerm(id) => {
            let id = id.to_string();
            run(Command::new("wezterm").args(["cli", "activate-pane", "--pane-id", &id]))?;
            run(Command::new("open").args(["-a", "WezTerm"]))
        }
        Pane::Tmux(id) => {
            // Switch the attached client to the pane's window, then select the pane.
            run(Command::new("tmux").args(["select-window", "-t", id]))?;
            run(Command::new("tmux").args(["select-pane", "-t", id]))
        }
        Pane::Run { pid, .. } => {
            // In tmux or WezTerm, the pane `agent-boards run` itself runs in; elsewhere only
            // the terminal app can be brought up.
            let outer = ancestry(*pid)?
                .get(1)
                .and_then(|(wrapper, _)| find(*wrapper, false).ok());
            match outer {
                Some(outer) => focus(&outer),
                None => run::focus(*pid),
            }
        }
    }
}

/// Why typing into this agent now would be a bad idea, if it would.
///
/// A working agent may treat keystrokes as interruptions, and one showing a permission
/// prompt or question would take the text as its answer.
pub fn refusal(status: crate::model::Status) -> Option<&'static str> {
    use crate::model::Status;
    match status {
        Status::Working => Some("is working; wait until it finishes"),
        Status::Input => {
            Some("is waiting for an answer to its own prompt; answer that in its terminal")
        }
        Status::Waiting | Status::Idle | Status::Failed | Status::Running => None,
    }
}
