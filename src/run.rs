//! `agent-boards run`: an agent in a terminal that agent-boards can read and type into,
//! whichever terminal app shows it.
//!
//! tmux and WezTerm let other programs read a pane and type into it, and iTerm2 and kitty
//! (`native`) do too; Terminal and Ghostty only in part, and VS Code, Warp, Alacritty and most
//! others not at all. `run` starts the agent on a pseudo-terminal of its own and passes every
//! byte through untouched both ways, so the agent looks and behaves as it would without it,
//! the terminal's own scrollback, selection and mouse included. Meanwhile it keeps a copy of
//! the screen and listens on a socket only this user can open, where `send`, `answer`, the
//! dashboard's zoom and the web view read the screen and type, as they do in a tmux pane.

use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::crossterm::terminal;
use serde::{Deserialize, Serialize};
use signal_hook::consts::{SIGHUP, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;
use vt100::capture::{BasicFormattedCaptureRange, basic_formatted_to_plain};

/// Lines of scrollback kept above the screen, as many as tmux keeps by default.
const SCROLLBACK: usize = 2000;
/// A request on the socket may be at most this big; a prompt is far smaller.
const MAX_REQUEST: u64 = 1 << 20;
/// How long either end of the socket waits for the other.
const TIMEOUT: Duration = Duration::from_secs(3);

/// What another agent-boards asks the one running the agent.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
enum Request {
    /// Which terminal app shows it.
    Info,
    /// What the screen shows, with up to `history` lines of scrollback above.
    Screen { escapes: bool, history: usize },
    /// Text to type as a paste.
    Paste { text: String },
    /// A key to press: up, down, enter, or one character.
    Key { key: String },
}

#[derive(Serialize, Deserialize, Default)]
struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bundle: Option<String>,
}

/// Where the sockets are: a folder that only this user can open.
fn dir() -> PathBuf {
    dirs::runtime_dir()
        // macOS gives each user a temporary folder of their own.
        .or_else(|| cfg!(target_os = "macos").then(std::env::temp_dir))
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-boards")
}

/// The socket of the `agent-boards run` that started `pid`.
fn socket(pid: u32) -> PathBuf {
    dir().join(format!("{pid}.sock"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- What other agent-boards commands use ----

/// The terminal app showing `pid`, when `agent-boards run` started it.
pub fn app(pid: u32) -> Option<String> {
    let path = socket(pid);
    if !path.exists() {
        return None;
    }
    match ask(pid, &Request::Info) {
        Ok(reply) => Some(reply.app.unwrap_or_else(|| "terminal".into())),
        Err(_) => {
            // Left behind by one that was killed: nobody listens there any more.
            if UnixStream::connect(&path).is_err() {
                let _ = fs::remove_file(&path);
            }
            None
        }
    }
}

/// What the screen shows, with up to `history` lines of scrollback above it, with its color
/// escapes or as plain text.
pub fn screen(pid: u32, escapes: bool, history: usize) -> Result<String> {
    ask(pid, &Request::Screen { escapes, history })?
        .text
        .ok_or_else(|| anyhow!("agent-boards run sent no screen"))
}

/// Types `text` as a paste.
pub fn paste(pid: u32, text: &str) -> Result<()> {
    ask(pid, &Request::Paste { text: text.into() }).map(drop)
}

/// Presses a key: up, down, enter, or one character.
pub fn key(pid: u32, key: &str) -> Result<()> {
    ask(pid, &Request::Key { key: key.into() }).map(drop)
}

/// Brings the terminal app to the front. Which of its tabs shows the agent, only the app knows.
pub fn focus(pid: u32) -> Result<()> {
    let info = ask(pid, &Request::Info)?;
    let app = info.app.unwrap_or_else(|| "its terminal".into());
    if !cfg!(target_os = "macos") {
        bail!("can't bring {app} to the front from here");
    }
    let mut open = Command::new("open");
    match &info.bundle {
        Some(bundle) => open.args(["-b", bundle]),
        None => open.args(["-a", &app]),
    };
    let out = open.output().context("running open")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn ask(pid: u32, req: &Request) -> Result<Reply> {
    let path = socket(pid);
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("reaching agent-boards run at {}", path.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .context("waiting for agent-boards run")?;
    let reply: Reply =
        serde_json::from_str(&reply).context("reading what agent-boards run answered")?;
    match reply.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(reply),
    }
}

// ---- Running the agent ----

/// The terminal app this runs in, as its environment tells.
struct Host {
    app: String,
    /// The app's bundle ID on macOS, to bring it to the front.
    bundle: Option<String>,
}

fn host() -> Host {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let app = match var("TERM_PROGRAM").as_deref() {
        Some("Apple_Terminal") => "Terminal".to_owned(),
        Some("iTerm.app") => "iTerm2".to_owned(),
        Some("vscode") => "VS Code".to_owned(),
        Some("ghostty") => "Ghostty".to_owned(),
        Some("WarpTerminal") => "Warp".to_owned(),
        Some("zed") => "Zed".to_owned(),
        Some(other) => other.to_owned(),
        None if var("KITTY_WINDOW_ID").is_some() => "kitty".to_owned(),
        None if var("ALACRITTY_WINDOW_ID").is_some() => "Alacritty".to_owned(),
        None => "terminal".to_owned(),
    };
    Host {
        app,
        bundle: var("__CFBundleIdentifier"),
    }
}

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn nz(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

/// `agent-boards run <command>`: runs it on a terminal of its own, passed through to this
/// one, and lets agent-boards read and type into it. Exits with the command's exit code.
pub fn run(argv: &[String]) -> Result<()> {
    let Some((program, args)) = argv.split_first() else {
        bail!("what to run? e.g. `agent-boards run claude`");
    };
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let (cols, rows) = if tty {
        terminal::size().unwrap_or((80, 24))
    } else {
        (80, 24)
    };
    let pair = native_pty_system()
        .openpty(size(rows, cols))
        .context("opening a terminal for it")?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    cmd.cwd(std::env::current_dir().context("finding the current folder")?);
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("starting {program}"))?;
    drop(pair.slave);
    let pid = child.process_id().unwrap_or(0);
    let master: Arc<Mutex<Box<dyn MasterPty + Send>>> = Arc::new(Mutex::new(pair.master));
    let mut reader = lock(&master).try_clone_reader()?;
    let writer = Arc::new(Mutex::new(lock(&master).take_writer()?));
    let parser = Arc::new(Mutex::new(vt100::Parser::new(
        nz(rows),
        nz(cols),
        SCROLLBACK,
    )));

    // Every key goes to the agent as typed, Ctrl-C included.
    let raw = tty && terminal::enable_raw_mode().is_ok();
    if raw {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = terminal::disable_raw_mode();
            hook(info);
        }));
    }

    // Without the socket the agent still runs, only out of agent-boards' reach.
    let path = match listen(pid) {
        Ok((listener, path)) => {
            let (parser, writer, host) = (Arc::clone(&parser), Arc::clone(&writer), host());
            let host = Arc::new(host);
            thread::spawn(move || {
                for conn in listener.incoming().flatten() {
                    let (parser, writer, host) =
                        (Arc::clone(&parser), Arc::clone(&writer), Arc::clone(&host));
                    thread::spawn(move || serve(conn, &parser, &writer, &host));
                }
            });
            Some(path)
        }
        Err(e) => {
            let end = if raw { "\r\n" } else { "\n" };
            eprint!("agent-boards run: can't be reached by agent-boards ({e:#}){end}");
            None
        }
    };

    // The agent's output: to this terminal as it comes, and into the copy of its screen.
    let (done, ended) = mpsc::channel();
    let screen = Arc::clone(&parser);
    thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        let mut out = io::stdout();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                        break;
                    }
                    lock(&screen).process(&buf[..n]);
                }
            }
        }
        let _ = done.send(());
    });

    // What is typed here, to the agent.
    let keys = Arc::clone(&writer);
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut input = io::stdin();
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut w = lock(&keys);
                    if w.write_all(&buf[..n]).and_then(|()| w.flush()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    // A resized window resizes the agent's terminal; a closed one, or a kill, ends it all.
    if let Ok(mut signals) = Signals::new([SIGWINCH, SIGHUP, SIGTERM]) {
        let (master, parser, path) = (Arc::clone(&master), Arc::clone(&parser), path.clone());
        thread::spawn(move || {
            for sig in signals.forever() {
                if sig == SIGWINCH {
                    if let Ok((cols, rows)) = terminal::size() {
                        let _ = lock(&master).resize(size(rows, cols));
                        lock(&parser).set_size(nz(rows), nz(cols));
                    }
                    continue;
                }
                finish(raw, path.as_deref());
                std::process::exit(128 + sig);
            }
        });
    }

    let status = child.wait();
    // The last of its output, unless something it left running holds the terminal open.
    let _ = ended.recv_timeout(Duration::from_millis(500));
    finish(raw, path.as_deref());
    let code = status.map_or(1, |s| i32::try_from(s.exit_code()).unwrap_or(1));
    std::process::exit(code)
}

/// Puts this terminal back the way it was and takes the socket away.
fn finish(raw: bool, path: Option<&Path>) {
    if raw {
        let _ = terminal::disable_raw_mode();
    }
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

/// The socket for the agent `pid`, in a folder only this user can open.
fn listen(pid: u32) -> Result<(UnixListener, PathBuf)> {
    if pid == 0 {
        bail!("the agent has no pid");
    }
    let dir = dir();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("making {}", dir.display()))?;
    // Only its owner can change it, so a folder someone else made stops here.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("keeping {} to this user", dir.display()))?;
    // Sockets left by runs that were killed.
    for entry in fs::read_dir(&dir)?.flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "sock") && UnixStream::connect(&p).is_err() {
            let _ = fs::remove_file(&p);
        }
    }
    let path = socket(pid);
    let _ = fs::remove_file(&path);
    let listener =
        UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, path))
}

/// Answers one request on the socket.
fn serve(
    conn: UnixStream,
    parser: &Mutex<vt100::Parser>,
    writer: &Mutex<Box<dyn Write + Send>>,
    host: &Host,
) {
    let _ = conn.set_read_timeout(Some(TIMEOUT));
    let _ = conn.set_write_timeout(Some(TIMEOUT));
    let Ok(read) = conn.try_clone() else { return };
    let mut line = String::new();
    if BufReader::new(read.take(MAX_REQUEST))
        .read_line(&mut line)
        .is_err()
    {
        return;
    }
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(req) => answer(req, parser, writer, host).unwrap_or_else(|e| Reply {
            error: Some(format!("{e:#}")),
            ..Reply::default()
        }),
        Err(e) => Reply {
            error: Some(format!("not a request: {e}")),
            ..Reply::default()
        },
    };
    let mut out = serde_json::to_string(&reply).unwrap_or_else(|_| "{}".into());
    out.push('\n');
    let _ = (&conn).write_all(out.as_bytes());
}

fn answer(
    req: Request,
    parser: &Mutex<vt100::Parser>,
    writer: &Mutex<Box<dyn Write + Send>>,
    host: &Host,
) -> Result<Reply> {
    let mut reply = Reply::default();
    match req {
        Request::Info => {
            reply.app = Some(host.app.clone());
            reply.bundle = host.bundle.clone();
        }
        Request::Screen { escapes, history } => {
            reply.text = Some(capture(lock(parser).screen(), escapes, history));
        }
        Request::Paste { text } => {
            // Printable text only: nothing in it can drive the agent's UI or end the paste.
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            let bracketed = lock(parser).screen().bracketed_paste();
            let mut bytes = Vec::with_capacity(text.len() + 12);
            if bracketed {
                bytes.extend_from_slice(b"\x1b[200~");
            }
            bytes.extend_from_slice(text.as_bytes());
            if bracketed {
                bytes.extend_from_slice(b"\x1b[201~");
            }
            type_in(writer, &bytes)?;
        }
        Request::Key { key } => {
            // Arrows as the agent asked for them: some switch to "application" cursor keys.
            let app = lock(parser).screen().application_cursor();
            let bytes: Vec<u8> = match key.as_str() {
                "up" if app => b"\x1bOA".to_vec(),
                "up" => b"\x1b[A".to_vec(),
                "down" if app => b"\x1bOB".to_vec(),
                "down" => b"\x1b[B".to_vec(),
                "enter" => b"\r".to_vec(),
                k if k.chars().count() == 1 && !k.chars().all(char::is_control) => {
                    k.as_bytes().to_vec()
                }
                k => bail!("no key called {k:?}"),
            };
            type_in(writer, &bytes)?;
        }
    }
    Ok(reply)
}

fn type_in(writer: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) -> Result<()> {
    let mut w = lock(writer);
    w.write_all(bytes)?;
    w.flush()?;
    Ok(())
}

/// The screen, and up to `history` lines of scrollback above it, as text with only color
/// escapes and newlines, the way tmux's `capture-pane -e` gives it.
fn capture(screen: &vt100::Screen, escapes: bool, history: usize) -> String {
    let text = if history == 0 {
        screen.contents_formatted_basic()
    } else {
        let mut all = String::new();
        let _ = screen.write_contents_formatted_basic(
            &mut all,
            BasicFormattedCaptureRange::Full(&mut Default::default()),
        );
        let rows = usize::from(screen.size().0.get());
        let lines: Vec<&str> = all.split('\n').collect();
        lines[lines.len().saturating_sub(history + rows)..].join("\n")
    };
    if escapes {
        text
    } else {
        basic_formatted_to_plain(&text).collect()
    }
}
