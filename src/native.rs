//! Terminal apps that let other programs in through their own scripting: Terminal.app, iTerm2
//! and Ghostty through AppleScript (macOS), and kitty through its remote control. An agent that
//! runs in one of them is reached without tmux, WezTerm or `agent-boards run`, as far as each
//! app allows:
//!
//! - Terminal.app: the tab is found by its TTY and read as plain text, but text can only be
//!   typed with Enter after it (`do script`), so a prompt goes, and a `[y/n]` answer, while
//!   moving through a list of choices can't be done.
//! - iTerm2: found by its TTY, read as plain text; typing and keys work.
//! - Ghostty 1.4 or later: found by its TTY; typing and keys work, but a tab can't be read.
//! - kitty, with remote control on: found by the window its environment names, read with its
//!   colors; typing and keys work.
//!
//! macOS asks once whether the app agent-boards runs in may control each of the first three.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::send::Key;
use crate::util;

/// How long an app gets to answer: the first time, macOS may be asking whether it may be
/// controlled, and someone has to click.
const ANSWER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Terminal,
    ITerm,
    Ghostty,
    Kitty,
}

impl App {
    pub fn name(self) -> &'static str {
        match self {
            App::Terminal => "Terminal",
            App::ITerm => "iTerm2",
            App::Ghostty => "Ghostty",
            App::Kitty => "kitty",
        }
    }

    fn bundle(self) -> &'static str {
        match self {
            App::Terminal => "com.apple.Terminal",
            App::ITerm => "com.googlecode.iterm2",
            App::Ghostty => "com.mitchellh.ghostty",
            App::Kitty => "net.kovidgoyal.kitty",
        }
    }

    /// The loop over the app's tabs that sets `t` to each in turn (and `w` to its window and,
    /// in iTerm2, `x` to its tab), as AppleScript, with where it ends. By index: `contents of`
    /// a variable is the object it holds, not the tab's text, which only `contents of tab j of
    /// window i` asks for.
    fn each_tab(self) -> (&'static str, &'static str) {
        match self {
            App::Terminal => (
                "repeat with i from 1 to count of windows\nset w to window i\nrepeat with j from 1 to count of tabs of w\nset t to tab j of w",
                "end repeat\nend repeat",
            ),
            App::ITerm => (
                "repeat with i from 1 to count of windows\nset w to window i\nrepeat with j from 1 to count of tabs of w\nset x to tab j of w\nrepeat with k from 1 to count of sessions of x\nset t to session k of x",
                "end repeat\nend repeat\nend repeat",
            ),
            App::Ghostty => (
                "repeat with i from 1 to count of terminals\nset t to terminal i",
                "end repeat",
            ),
            // kitty isn't scripted with AppleScript.
            App::Kitty => ("", ""),
        }
    }
}

/// A tab of one of these apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tab {
    /// Terminal.app, iTerm2 or Ghostty, by the TTY the tab has.
    Script { app: App, tty: String },
    /// A kitty window, by its id, and the socket that kitty listens on.
    Kitty { socket: String, window: u64 },
}

impl Tab {
    pub fn describe(&self) -> String {
        match self {
            Tab::Script { app, tty } => {
                let short = tty.strip_prefix("/dev/").unwrap_or(tty);
                format!("{} tab {short}", app.name())
            }
            Tab::Kitty { window, .. } => format!("kitty window {window}"),
        }
    }
}

/// The scriptable terminal app among a process's ancestors, from their programs (innermost
/// first).
pub fn host(programs: &[&str]) -> Option<App> {
    programs.iter().find_map(|p| {
        let name = p.rsplit('/').next().unwrap_or(p);
        let mac = cfg!(target_os = "macos");
        match name {
            "Terminal" if mac && p.contains("Terminal.app/") => Some(App::Terminal),
            n if mac && (n == "iTerm2" || n.starts_with("iTermServer")) => Some(App::ITerm),
            "ghostty" if mac && p.contains("Ghostty.app/") => Some(App::Ghostty),
            "kitty" => Some(App::Kitty),
            _ => None,
        }
    })
}

/// Finds the tab `pid` runs in: in Terminal.app, iTerm2 and Ghostty, the one with one of its
/// TTYs; in kitty, the window its environment names.
pub fn find(app: App, pid: u32, ttys: &[&str]) -> Result<Tab> {
    if app == App::Kitty {
        return find_kitty(pid);
    }
    let (open, close) = app.each_tab();
    let script = format!(
        "on run argv\ntell application id \"{}\"\n{open}\nif argv contains (tty of t) then return tty of t\n{close}\nend tell\nreturn \"\"\nend run",
        app.bundle()
    );
    let found = osascript(app, &script, ttys)?;
    if found.is_empty() {
        bail!("no {} tab has {}", app.name(), ttys.join(", "));
    }
    Ok(Tab::Script { app, tty: found })
}

/// Runs `body` on the tab with this TTY, with `item 2 of argv` and on as the arguments.
fn on_tab(app: App, tty: &str, body: &str, args: &[&str]) -> Result<String> {
    let (open, close) = app.each_tab();
    let script = format!(
        "on run argv\nset wanted to item 1 of argv\ntell application id \"{}\"\n{open}\nif tty of t is wanted then\n{body}\nend if\n{close}\nend tell\nerror \"the tab on \" & wanted & \" is gone\"\nend run",
        app.bundle()
    );
    let mut all = vec![tty];
    all.extend_from_slice(args);
    osascript(app, &script, &all)
}

/// What the tab shows, with up to `history` lines of scrollback above; with colors only in
/// kitty.
pub fn screen(tab: &Tab, escapes: bool, history: usize) -> Result<String> {
    match tab {
        Tab::Kitty { socket, window } => {
            let extent = if history > 0 { "all" } else { "screen" };
            let target = format!("id:{window}");
            let mut args = owned(&["get-text", "--match", &target, "--extent", extent]);
            if escapes {
                args.push("--ansi".to_owned());
            }
            let text = kitty(socket, &args, None)?;
            Ok(tail(&text, history))
        }
        Tab::Script {
            app: App::Ghostty, ..
        } => bail!(
            "Ghostty doesn't let other programs read what a tab shows; start the agent with \
             `agent-boards run` to see it here"
        ),
        Tab::Script { app, tty } => {
            let body = match app {
                App::Terminal => {
                    "if item 2 of argv is \"1\" then return history of tab j of window i\nreturn contents of tab j of window i"
                }
                _ => "return contents of session k of tab j of window i",
            };
            let back = if history > 0 { "1" } else { "0" };
            let text = on_tab(*app, tty, body, &[back])?;
            Ok(tail(&text, history))
        }
    }
}

/// The screen's last rows and up to `history` lines above them: Terminal.app gives its whole
/// scrollback.
fn tail(text: &str, history: usize) -> String {
    // A generous screen: what isn't asked for is dropped by whoever shows it.
    const ROWS: usize = 200;
    let lines: Vec<&str> = text.lines().collect();
    let first = lines.len().saturating_sub(history + ROWS);
    lines[first..].join("\n")
}

/// Types `text` into the tab and presses Enter.
pub fn send(tab: &Tab, text: &str) -> Result<()> {
    match tab {
        // Terminal.app types a script's text with Enter after it, together; there is no other
        // way in. As a bracketed paste, which the agents ask for, the text goes in whole
        // before that Enter.
        Tab::Script {
            app: App::Terminal,
            tty,
        } => on_tab(
            App::Terminal,
            tty,
            "do script ((character id 27) & \"[200~\" & (item 2 of argv) & (character id 27) & \"[201~\") in t\nreturn",
            &[text],
        )
        .map(drop),
        Tab::Script { app, tty } => {
            let paste = match app {
                App::ITerm => "tell t to write text (item 2 of argv) newline NO\nreturn",
                _ => "input text (item 2 of argv) to t\nreturn",
            };
            on_tab(*app, tty, paste, &[text])?;
            // Let the agent take in the paste before Enter submits it.
            thread::sleep(Duration::from_millis(150));
            keys(tab, &[Key::Enter])
        }
        Tab::Kitty { socket, window } => {
            let target = format!("id:{window}");
            let paste = [
                "send-text",
                "--match",
                &target,
                "--bracketed-paste",
                "auto",
                "--stdin",
            ];
            kitty(socket, &owned(&paste), Some(text))?;
            thread::sleep(Duration::from_millis(150));
            keys(tab, &[Key::Enter])
        }
    }
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

/// Presses keys in the tab, one at a time.
pub fn keys(tab: &Tab, keys: &[Key]) -> Result<()> {
    if let Tab::Script {
        app: App::Terminal,
        tty,
    } = tab
    {
        // Only what `do script` can type: Enter, or a letter with Enter after it, as a
        // `[y/n]` prompt takes it.
        let typed = match keys {
            [Key::Enter] => Some(String::new()),
            [Key::Char(c), Key::Enter] => Some(c.to_string()),
            _ => None,
        };
        return match typed {
            Some(text) => on_tab(
                App::Terminal,
                tty,
                "do script (item 2 of argv) in t\nreturn",
                &[&text],
            )
            .map(drop),
            None => bail!(
                "Terminal can only type text with Enter after it, so agent-boards can't move \
                 through a list of choices there: answer it in its tab, or start the agent \
                 with `agent-boards run`"
            ),
        };
    }
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            // Some UIs read a burst of keys as one input; give each its own.
            thread::sleep(Duration::from_millis(60));
        }
        match tab {
            Tab::Script {
                app: App::ITerm,
                tty,
            } => {
                let name = match key {
                    Key::Up => "up".to_owned(),
                    Key::Down => "down".to_owned(),
                    Key::Enter => "enter".to_owned(),
                    Key::Char(c) => c.to_string(),
                };
                // Typed as the bytes the key sends: Esc [ A, Esc [ B, a carriage return.
                let body = "set k to item 2 of argv\nif k is \"up\" then\nset s to (character id 27) & \"[A\"\nelse if k is \"down\" then\nset s to (character id 27) & \"[B\"\nelse if k is \"enter\" then\nset s to (character id 13)\nelse\nset s to k\nend if\ntell t to write text s newline NO\nreturn";
                on_tab(App::ITerm, tty, body, &[&name])?;
            }
            Tab::Script { app, tty } => {
                // Ghostty's key names; other characters go in as text.
                let (how, what) = match key {
                    Key::Up => ("key", "arrowUp".to_owned()),
                    Key::Down => ("key", "arrowDown".to_owned()),
                    Key::Enter => ("key", "enter".to_owned()),
                    Key::Char(c) if c.is_ascii_lowercase() => ("key", c.to_string()),
                    Key::Char(c) if c.is_ascii_digit() => ("key", format!("digit{c}")),
                    Key::Char(c) => ("text", c.to_string()),
                };
                let body = "if item 2 of argv is \"key\" then\nsend key (item 3 of argv) to t\nelse\ninput text (item 3 of argv) to t\nend if\nreturn";
                on_tab(*app, tty, body, &[how, &what])?;
            }
            Tab::Kitty { socket, window } => {
                // Escapes as kitty reads them in what it is given to send.
                let text = match key {
                    Key::Up => "\\x1b[A".to_owned(),
                    Key::Down => "\\x1b[B".to_owned(),
                    Key::Enter => "\\r".to_owned(),
                    Key::Char(c) if c.is_ascii_alphanumeric() => c.to_string(),
                    Key::Char(c) => format!("\\u{:04x}", u32::from(*c)),
                };
                let target = format!("id:{window}");
                kitty(
                    socket,
                    &owned(&["send-text", "--match", &target, "--", &text]),
                    None,
                )?;
            }
        }
    }
    Ok(())
}

/// Brings the tab to the front: its window, then the app.
pub fn focus(tab: &Tab) -> Result<()> {
    match tab {
        Tab::Script { app, tty } => {
            let body = match app {
                App::Terminal => "set selected of t to true\nset index of w to 1\nactivate\nreturn",
                App::ITerm => {
                    "tell x to select\ntell t to select\ntell w to select\nactivate\nreturn"
                }
                _ => "focus t\nactivate\nreturn",
            };
            on_tab(*app, tty, body, &[]).map(drop)
        }
        Tab::Kitty { socket, window } => {
            let target = format!("id:{window}");
            kitty(socket, &owned(&["focus-window", "--match", &target]), None)?;
            if cfg!(target_os = "macos") {
                let _ = Command::new("open")
                    .args(["-b", App::Kitty.bundle()])
                    .output();
            }
            Ok(())
        }
    }
}

/// The kitty window an agent runs in, from the environment kitty gave it: `KITTY_WINDOW_ID`,
/// and `KITTY_LISTEN_ON`, which kitty sets only when remote control is on.
fn find_kitty(pid: u32) -> Result<Tab> {
    let env = environ(pid);
    let var = |name: &str| {
        env.iter()
            .find_map(|e| e.strip_prefix(name)?.strip_prefix('='))
            .map(str::to_owned)
    };
    let window = var("KITTY_WINDOW_ID")
        .and_then(|w| w.parse::<u64>().ok())
        .ok_or_else(|| anyhow!("kitty didn't say which of its windows pid {pid} runs in"))?;
    let socket = var("KITTY_LISTEN_ON")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "kitty's remote control is off: put `allow_remote_control socket-only` and \
             `listen_on unix:/tmp/kitty` in kitty.conf, then restart kitty and the agent"
            )
        })?;
    Ok(Tab::Kitty { socket, window })
}

/// A process's environment, as `NAME=value`.
fn environ(pid: u32) -> Vec<String> {
    let mut sys = System::new();
    let p = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[p]),
        false,
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
    );
    sys.process(p)
        .map(|p| {
            p.environ()
                .iter()
                .map(|e| e.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Runs `kitty @` against the kitty that listens on `socket`.
fn kitty(socket: &str, args: &[String], input: Option<&str>) -> Result<String> {
    let program = util::which("kitty")
        .or_else(|| {
            let app = std::path::PathBuf::from("/Applications/kitty.app/Contents/MacOS/kitty");
            app.exists().then_some(app)
        })
        .ok_or_else(|| anyhow!("kitty's command (`kitty`) isn't on PATH"))?;
    let mut cmd = Command::new(program);
    cmd.arg("@").arg("--to").arg(socket).args(args);
    let out = run(cmd, input).context("running kitty @")?;
    if !out.ok {
        let why = util::one_line(out.stderr.trim(), 300);
        if why.contains("emote control is disabled") || why.contains("allow_remote_control") {
            bail!(
                "kitty refused: put `allow_remote_control socket-only` in kitty.conf and \
                 restart kitty"
            );
        }
        bail!("kitty: {why}");
    }
    Ok(out.stdout)
}

/// Runs an AppleScript with these arguments (`argv` in its `on run`), and gives what it
/// returns.
fn osascript(app: App, script: &str, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("osascript");
    cmd.arg("-").args(args);
    let out = run(cmd, Some(script)).context("running osascript")?;
    if out.timed_out {
        bail!(
            "{} didn't answer within {}s: if macOS asks whether this app may control {0}, \
             allow it (System Settings, Privacy & Security, Automation)",
            app.name(),
            ANSWER.as_secs()
        );
    }
    if out.ok {
        return Ok(out
            .stdout
            .strip_suffix('\n')
            .unwrap_or(&out.stdout)
            .to_owned());
    }
    // `12:30: execution error: Terminal got an error: … (-1743)`
    let err = out.stderr.trim();
    let message = err.split_once("execution error: ").map_or(err, |(_, m)| m);
    let (message, code) = match message.rsplit_once(" (") {
        Some((m, c)) => (m, c.trim_end_matches(')').parse::<i32>().ok()),
        None => (message, None),
    };
    match code {
        Some(-1743) => bail!(
            "macOS doesn't let agent-boards control {0}: allow the app it runs in to control \
             {0} in System Settings, Privacy & Security, Automation",
            app.name()
        ),
        Some(-600) => bail!("{} isn't running", app.name()),
        // A Ghostty older than 1.4 has no `tty`.
        Some(-1728 | -1700) if app == App::Ghostty && message.contains("tty") => bail!(
            "this Ghostty can't tell which tab an agent runs in (Ghostty 1.4 can): update it, \
             or start the agent with `agent-boards run`"
        ),
        _ => bail!("{}: {}", app.name(), util::one_line(message, 300)),
    }
}

struct Output {
    ok: bool,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

/// Runs a command with `input` on its stdin, for up to `ANSWER`. Its output is read as it
/// comes, so a long one (a tab's whole scrollback) can't stall it.
fn run(mut cmd: Command, input: Option<&str>) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = input.unwrap_or("").to_owned();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let read = |mut from: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut s = Vec::new();
            let _ = from.read_to_end(&mut s);
            String::from_utf8_lossy(&s).into_owned()
        })
    };
    let out = read(Box::new(child.stdout.take().context("no stdout")?));
    let err = read(Box::new(child.stderr.take().context("no stderr")?));
    let until = Instant::now() + ANSWER;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(15));
    };
    let _ = writer.join();
    Ok(Output {
        ok: status.is_some_and(|s| s.success()),
        timed_out: status.is_none(),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}
