//! Typing a prompt into an agent's terminal.
//!
//! None of the agent CLIs accept input from outside their own terminal, so we find the tmux
//! or WezTerm pane that hosts the agent, the tab of a terminal app that can be scripted
//! (Terminal, iTerm2, Ghostty, kitty), or the `agent-boards run` that started it in any other
//! terminal, and send the text there as a paste followed by Enter, exactly as if it had been
//! typed.

use std::collections::HashMap;
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::native::{self, Tab};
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
    /// A tab of a terminal app that can be scripted.
    Native(Tab),
}

impl Pane {
    pub fn describe(&self) -> String {
        match self {
            Pane::Tmux(id) => format!("tmux pane {id}"),
            Pane::WezTerm(id) => format!("WezTerm pane {id}"),
            Pane::Run { app, .. } => format!("{app} (agent-boards run)"),
            Pane::Native(tab) => tab.describe(),
        }
    }
}

/// A process on the way up from an agent.
struct Ancestor {
    pid: u32,
    tty: Option<String>,
    /// The program it runs, as `ps` names it (a path, for apps).
    program: String,
}

/// `pid` and its ancestors, innermost first, each with its TTY (wrappers like `kiro-cli-term`
/// and `agent-boards run` add a PTY) and its program.
fn ancestry(pid: u32) -> Result<Vec<Ancestor>> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,tty=,comm="])
        .output()
        .context("running ps")?;
    let mut procs: HashMap<u32, (u32, String, String)> = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        // Three columns, then the program, which may have spaces in it.
        let mut rest = line.trim_start();
        let mut cols = Vec::new();
        for _ in 0..3 {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            cols.push(&rest[..end]);
            rest = rest[end..].trim_start();
        }
        let (Ok(p), Ok(pp)) = (cols[0].parse(), cols[1].parse()) else {
            continue;
        };
        procs.insert(p, (pp, cols[2].to_owned(), rest.trim_end().to_owned()));
    }
    let mut chain = Vec::new();
    let mut cur = pid;
    for _ in 0..32 {
        let Some((ppid, tty, program)) = procs.get(&cur) else {
            break;
        };
        let tty = (!tty.is_empty() && !tty.starts_with('?')).then(|| format!("/dev/{tty}"));
        chain.push(Ancestor {
            pid: cur,
            tty,
            program: program.clone(),
        });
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
/// `agent-boards run` knows about (an agent inside tmux inside WezTerm goes to the tmux pane),
/// else the tab of the terminal app it runs in, if that app can be scripted.
pub fn locate(pid: u32) -> Result<Pane> {
    find(pid, true)
}

/// `locate`, with or without the terminals of `agent-boards run`.
fn find(pid: u32, runs: bool) -> Result<Pane> {
    let all = ancestry(pid)?;
    // In an editor's extension there is no terminal to read or type into.
    if let Some(me) = all.first() {
        let above: Vec<&str> = all.iter().skip(1).map(|a| a.program.as_str()).collect();
        if let Some(editor) = crate::editor::of(&me.program, &above) {
            bail!(
                "it runs in {}'s extension, not in a terminal: answer it and type into it there",
                editor.name
            );
        }
    }
    // Only this side of the terminal app the agent runs in. That app may have been started
    // from another terminal and kept its TTY: what is typed there never reaches the agent.
    let edge = all
        .iter()
        .skip(1)
        .position(|a| terminal_app(&a.program))
        .map(|i| i + 1);
    let (chain, app) = match edge {
        Some(i) => (&all[..i], Some(&all[i])),
        None => (&all[..], None),
    };
    let mut ttys: Vec<&str> = Vec::new();
    for tty in chain.iter().filter_map(|a| a.tty.as_deref()) {
        if !ttys.contains(&tty) {
            ttys.push(tty);
        }
    }
    if ttys.is_empty() {
        bail!("pid {pid} has no terminal (it may run in an app or as a background job)");
    }
    let tmux = tmux_panes();
    let wezterm = wezterm_panes();
    for a in chain {
        if runs && let Some(app) = run::app(a.pid) {
            return Ok(Pane::Run { pid: a.pid, app });
        }
        let Some(tty) = &a.tty else { continue };
        if let Some(id) = tmux.get(tty) {
            return Ok(Pane::Tmux(id.clone()));
        }
        if let Some(id) = wezterm.get(tty) {
            return Ok(Pane::WezTerm(*id));
        }
    }
    // Directly in a terminal app: one that can be scripted is asked for the tab.
    if let Some(app) = app.and_then(|a| native::host(&[a.program.as_str()])) {
        return native::find(app, pid, &ttys).map(Pane::Native);
    }
    Err(anyhow!(
        "no tmux or WezTerm pane owns {}, and its terminal app can't be scripted — start the \
         agent with `agent-boards run` (in any terminal) or inside tmux or WezTerm to reach it",
        ttys.join(", ")
    ))
}

/// A terminal app, or another app with a terminal in it (an editor's): what runs in it is on a
/// terminal of its own, whatever terminal the app was started from. (A wrapper such as
/// `kiro-cli-term` adds a terminal too, but passes on what is typed in the one it runs in, so
/// that one still reaches the agent.)
fn terminal_app(program: &str) -> bool {
    let name = program.rsplit('/').next().unwrap_or(program);
    // On macOS every app's program is in its bundle; iTerm2 keeps its sessions in a server
    // that may be elsewhere.
    program.contains(".app/Contents/MacOS/")
        || name.starts_with("iTermServer")
        || matches!(
            name,
            "kitty"
                | "ghostty"
                | "alacritty"
                | "wezterm-gui"
                | "rio"
                | "foot"
                | "konsole"
                | "gnome-terminal-server"
                | "xterm"
                | "urxvt"
                | "rxvt"
                | "terminator"
                | "tilix"
                | "xfce4-terminal"
                | "kgx"
                | "ptyxis"
                | "contour"
                | "warp-terminal"
        )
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
        Pane::Native(tab) => native::send(tab, text),
    }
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
        Pane::Native(tab) => return native::screen(tab, escapes, history),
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
    if let Pane::Native(tab) = pane {
        return native::keys(tab, keys);
    }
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
            // All at once, above.
            Pane::Native(_) => {}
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
            // The pane or tab `agent-boards run` itself runs in, when its terminal tells;
            // elsewhere only the terminal app can be brought up.
            let outer = ancestry(*pid)?
                .get(1)
                .and_then(|wrapper| find(wrapper.pid, false).ok());
            match outer {
                Some(outer) => focus(&outer),
                None => run::focus(*pid),
            }
        }
        Pane::Native(tab) => native::focus(tab),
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
