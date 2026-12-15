//! A public HTTPS address for the web view, through Cloudflare: a quick tunnel, which
//! `cloudflared` opens with no account, at a new `*.trycloudflare.com` address each run; or,
//! once one is set with `agent-boards serve tunnel`, a tunnel of your own at your domain, whose
//! address stays the same (which pushes need).
//!
//! cloudflared runs under a small shell that stops it once the server's end of a pipe closes,
//! so it goes away with the server however the server ends. A tunnel's token goes to it in its
//! environment, never on its command line, which any user can see.

use std::io::{BufRead, BufReader, IsTerminal, Read};
use std::net::{ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::{jira, util};

pub struct Tunnel {
    /// The public address: `https://….trycloudflare.com`, or your own.
    pub url: String,
    /// Your own tunnel, at an address that stays the same.
    pub fixed: bool,
    child: Child,
    /// The watcher's input: closing it stops the tunnel.
    watch: Option<ChildStdin>,
    /// Set when it is closed on purpose: then its stopping is no news.
    closed: Arc<AtomicBool>,
}

impl Tunnel {
    /// The public address's host, as the browser's `Origin` names it.
    pub fn host(&self) -> &str {
        self.url.split_once("://").map_or(&self.url, |(_, h)| h)
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        drop(self.watch.take());
        let _ = self.child.wait();
    }
}

/// How long cloudflared may take to give an address and connect it.
const START: Duration = Duration::from_secs(40);
/// How long its name may take to be published, after that.
const PUBLISH: Duration = Duration::from_secs(40);
/// How long publishing usually takes, when it can't be checked.
const UNCHECKED: Duration = Duration::from_secs(12);
/// Cloudflare's name servers for `trycloudflare.com`. A new quick tunnel's name only exists a
/// few seconds after cloudflared connects, and a resolver asked before then remembers "no such
/// name" for a minute, so the address is printed once these know it. They remember nothing,
/// so asking them early does no harm.
const NAME_SERVERS: [&str; 2] = ["kevin.ns.cloudflare.com:53", "marjory.ns.cloudflare.com:53"];

/// What goes to the log: the dashboard's footer, or stderr.
pub type Log = Box<dyn Fn(String) + Send>;

/// Opens a tunnel to the server on `port`: your own, when one is set, else a quick one. It
/// returns once the address answers; what goes wrong with it later goes to `log`.
pub fn start(port: u16, log: Log) -> Result<Tunnel> {
    match load_fixed()? {
        Some(fixed) => start_fixed(port, &fixed, log),
        None => start_quick(port, log),
    }
}

/// cloudflared with these arguments (and the token in its environment), and its log lines.
fn spawn(args: &[&str], token: Option<&str>, need: &str) -> Result<(Tunnel, Receiver<String>)> {
    let path = util::which("cloudflared").ok_or_else(|| anyhow!("{need}"))?;
    // cloudflared runs in the background, and a watcher stops it when our end of fd 3 closes:
    // the server stopped, however it stopped. The shell ends when cloudflared does, so an early
    // failure shows at once. (fd 3, because a background command's stdin is /dev/null.)
    let script = r#"exec 3<&0
"$@" </dev/null 3<&- &
tunnel=$!
(read -r line <&3; kill "$tunnel" 2>/dev/null) >/dev/null 2>&1 &
exec 3<&-
wait "$tunnel""#;
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg("agent-boards-tunnel")
        .arg(&path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(token) = token {
        command.env("TUNNEL_TOKEN", token);
    }
    let mut child = command.spawn().context("starting cloudflared")?;
    let (tx, rx) = mpsc::channel::<String>();
    let outputs: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
    ];
    for out in outputs.into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            // Read to the end even when nobody listens: a full pipe would stall cloudflared.
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);
    let tunnel = Tunnel {
        url: String::new(),
        fixed: token.is_some(),
        watch: child.stdin.take(),
        child,
        closed: Arc::new(AtomicBool::new(false)),
    };
    Ok((tunnel, rx))
}

/// Opens a quick tunnel, and waits until its address can be looked up.
fn start_quick(port: u16, log: Log) -> Result<Tunnel> {
    let local = format!("http://127.0.0.1:{port}");
    let (mut tunnel, rx) = spawn(
        &["tunnel", "--no-autoupdate", "--url", &local],
        None,
        "--tunnel needs cloudflared: `brew install cloudflared` (no account needed)",
    )?;

    // The address comes first; it answers once a connection to Cloudflare is registered.
    let deadline = Instant::now() + START;
    let mut problem: Option<String> = None;
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => {
                if tunnel.url.is_empty()
                    && let Some(url) = address(&line)
                {
                    tunnel.url = url;
                } else if !tunnel.url.is_empty() && line.contains("Registered tunnel connection") {
                    break;
                } else if let Some(p) = trouble(&line) {
                    problem = Some(p);
                }
            }
            Err(RecvTimeoutError::Disconnected) => bail!(
                "cloudflared stopped{}",
                problem.map(|p| format!(": {p}")).unwrap_or_default()
            ),
            // An address that isn't connected yet may still be along in a moment.
            Err(RecvTimeoutError::Timeout) if !tunnel.url.is_empty() => break,
            Err(RecvTimeoutError::Timeout) => bail!(
                "cloudflared gave no address within {}s{}",
                START.as_secs(),
                problem.map(|p| format!(": {p}")).unwrap_or_default()
            ),
        }
    }
    // Printed once a phone can look it up.
    let deadline = Instant::now() + PUBLISH;
    loop {
        match published(tunnel.host()) {
            Lookup::Found => break,
            Lookup::NotYet if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_secs(1))
            }
            Lookup::NotYet => break,
            // The name servers can't be asked from here: give it the few seconds it takes.
            Lookup::Unknown => {
                std::thread::sleep(UNCHECKED);
                break;
            }
        }
    }
    watch(&tunnel, rx, log);
    Ok(tunnel)
}

/// Opens your own tunnel with its token, and checks that its address reaches this server.
fn start_fixed(port: u16, fixed: &Fixed, log: Log) -> Result<Tunnel> {
    let (mut tunnel, rx) = spawn(
        &["tunnel", "--no-autoupdate", "run"],
        Some(&fixed.token),
        "the tunnel needs cloudflared: `brew install cloudflared`",
    )?;
    tunnel.url = format!("https://{}", fixed.hostname);
    let deadline = Instant::now() + START;
    let mut problem: Option<String> = None;
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) if line.contains("Registered tunnel connection") => break,
            Ok(line) => {
                if let Some(p) = trouble(&line) {
                    problem = Some(p);
                }
            }
            Err(RecvTimeoutError::Disconnected) => bail!(
                "cloudflared stopped{}",
                problem.map(|p| format!(": {p}")).unwrap_or_default()
            ),
            Err(RecvTimeoutError::Timeout) => bail!(
                "cloudflared didn't connect within {}s{}",
                START.as_secs(),
                problem.map(|p| format!(": {p}")).unwrap_or_default()
            ),
        }
    }
    if let Some(wrong) = probe(&tunnel.url, port) {
        log(format!("tunnel: {wrong}"));
    }
    watch(&tunnel, rx, log);
    Ok(tunnel)
}

/// From here on cloudflared's log only matters when something goes wrong.
fn watch(tunnel: &Tunnel, rx: Receiver<String>, log: Log) {
    let closed = Arc::clone(&tunnel.closed);
    std::thread::spawn(move || {
        for line in rx {
            if let Some(p) = trouble(&line).filter(|_| !closed.load(Ordering::SeqCst)) {
                log(format!("tunnel: {p}"));
            }
        }
        if !closed.load(Ordering::SeqCst) {
            log(
                "tunnel: cloudflared stopped; the page can't be reached from the internet now"
                    .into(),
            );
        }
    });
}

/// Whether the address reaches a server like this one, which answers `/favicon.ico` with 204:
/// what is wrong, if not. Asked a few times, as Cloudflare may take a moment.
fn probe(url: &str, port: u16) -> Option<String> {
    let mut last = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2));
        }
        let out = Command::new("curl")
            .args([
                "-sS",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--max-time",
                "10",
            ])
            .arg(format!("{url}/favicon.ico"))
            .stdin(Stdio::null())
            .output();
        let Ok(out) = out else {
            return None;
        };
        let code = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if code == "204" {
            return None;
        }
        last = match code.as_str() {
            "" | "000" => format!(
                "can't reach {url} from here: {}",
                util::one_line(String::from_utf8_lossy(&out.stderr).trim(), 160)
            ),
            code => format!(
                "{url} answers {code}, not this server: in Cloudflare, give its public \
                 hostname the service http://127.0.0.1:{port}"
            ),
        };
    }
    Some(last)
}

/// The quick tunnel's address in a line of cloudflared's log.
fn address(line: &str) -> Option<String> {
    util::find_urls(line)
        .into_iter()
        .map(|r| line[r].to_owned())
        .find(|u| u.starts_with("https://") && u.ends_with(".trycloudflare.com"))
}

/// What Cloudflare's name servers say about a quick tunnel's name.
enum Lookup {
    Found,
    /// They don't know it yet.
    NotYet,
    /// They didn't answer, or not for this name: the check can't be made.
    Unknown,
}

fn published(host: &str) -> Lookup {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return Lookup::Unknown;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(1500)));
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u16)
        ^ std::process::id() as u16;
    let query = dns_query(host, id);
    for ns in NAME_SERVERS {
        let Some(addr) = ns
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.find(|a| a.is_ipv4()))
        else {
            continue;
        };
        if sock.send_to(&query, addr).is_err() {
            continue;
        }
        let mut buf = [0u8; 512];
        let Ok((n, _)) = sock.recv_from(&mut buf) else {
            continue;
        };
        // Our id, and a response.
        if n < 12 || buf[..2] != query[..2] || buf[2] & 0x80 == 0 {
            continue;
        }
        let answers = u16::from_be_bytes([buf[6], buf[7]]);
        return match buf[3] & 0x0f {
            0 if answers > 0 => Lookup::Found,
            // No error but nothing yet, or no such name yet.
            0 | 3 => Lookup::NotYet,
            // Refused, or failed: not a server for this name any more.
            _ => Lookup::Unknown,
        };
    }
    Lookup::Unknown
}

/// A DNS query for the IPv4 address of `host`, without recursion.
fn dns_query(host: &str, id: u16) -> Vec<u8> {
    let mut q = id.to_be_bytes().to_vec();
    // Flags 0; one question, no answers or other records.
    q.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.split('.').filter(|l| !l.is_empty()) {
        let label = &label.as_bytes()[..label.len().min(63)];
        q.push(label.len() as u8);
        q.extend_from_slice(label);
    }
    // The root, type A, class IN.
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

/// An error in a line of cloudflared's log, with anything token-like masked.
fn trouble(line: &str) -> Option<String> {
    let text = line.split_once(" ERR ")?.1.trim();
    Some(mask(&util::one_line(text, 300)))
}

/// Masks long runs of letters and digits: an error may quote a token.
fn mask(text: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() >= 24 {
            out.push_str("***");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// `~/.config/agent-boards/tunnel.json`: a Cloudflare tunnel of your own, whose address stays
/// the same, set with `agent-boards serve tunnel`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixed {
    /// The public hostname Cloudflare sends to this machine: `agents.example.com`.
    pub hostname: String,
    /// The tunnel's token, from Cloudflare: whoever has it can run the tunnel.
    token: String,
}

fn fixed_path() -> PathBuf {
    jira::config_dir().join("tunnel.json")
}

/// Your own tunnel, when one is set.
pub fn load_fixed() -> Result<Option<Fixed>> {
    let path = fixed_path();
    let shown = util::short_path(&path);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {shown}")),
    };
    let fixed: Fixed = serde_json::from_str(&text).with_context(|| {
        format!("reading {shown}; fix it, or set the tunnel again with `agent-boards serve tunnel`")
    })?;
    Ok(Some(fixed))
}

/// `agent-boards serve tunnel [HOSTNAME] [--clear]`: sets your own tunnel, with its token (asked
/// for, not shown; or read from stdin), says which is set, or removes it.
pub fn configure(hostname: Option<&str>, clear: bool) -> Result<()> {
    let path = fixed_path();
    let shown = util::short_path(&path);
    if clear {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        println!("Removed your tunnel: --tunnel and `t` open quick tunnels again.");
        return Ok(());
    }
    let Some(given) = hostname else {
        match load_fixed()? {
            Some(f) => println!(
                "--tunnel and `t` open your Cloudflare tunnel, at https://{}{}. Its token is in \
                 {shown}. `agent-boards serve tunnel --clear` goes back to quick tunnels.",
                f.hostname,
                tunnel_id(&f.token)
                    .map(|id| format!(" (tunnel {})", short_id(&id)))
                    .unwrap_or_default()
            ),
            None => println!(
                "--tunnel and `t` open quick tunnels, at a new trycloudflare.com address each run. \
                 For one that stays the same, as pushes need, set a tunnel of your own: \
                 `agent-boards serve tunnel agents.example.com` (see the README)."
            ),
        }
        return Ok(());
    };
    let hostname = host_name(given)?;
    let pasted = if std::io::stdin().is_terminal() {
        super::auth::ask("The tunnel's token (from Cloudflare; not shown): ")?
    } else {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    };
    // Cloudflare shows it inside a command (`cloudflared service install eyJ…`): take the token.
    let token = pasted
        .split_whitespace()
        .filter(|w| w.starts_with("eyJ"))
        .max_by_key(|w| w.len())
        .unwrap_or(pasted.trim())
        .to_owned();
    let Some(id) = tunnel_id(&token) else {
        bail!(
            "that isn't a tunnel token: in Cloudflare, open the tunnel and copy the command it \
             shows to install a connector (`cloudflared service install eyJ…`); the token is \
             its last word"
        );
    };
    let fixed = Fixed { hostname, token };
    let text = serde_json::to_string_pretty(&fixed)? + "\n";
    util::write_private(&path, text.as_bytes())?;
    println!(
        "--tunnel and `t` open your Cloudflare tunnel (tunnel {}) from now on, at \
         https://{}. Its token is in {shown}, readable by you only.\n\nIn Cloudflare, the \
         tunnel's public hostname {} must have the service http://127.0.0.1:8787 (the port \
         agent-boards serves on). Then `agent-boards serve --tunnel`, or `t` in the dashboard's \
         web view (`w`).",
        short_id(&id),
        fixed.hostname,
        fixed.hostname
    );
    Ok(())
}

/// A hostname as it was typed or pasted (`https://agents.example.com/`), checked.
fn host_name(given: &str) -> Result<String> {
    let h = given.trim();
    let h = h
        .strip_prefix("https://")
        .or_else(|| h.strip_prefix("http://"))
        .unwrap_or(h);
    let h = h.trim_end_matches('/').to_ascii_lowercase();
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if h.len() > 253 || !h.contains('.') || !h.split('.').all(label_ok) {
        bail!(
            "`{}` isn't a hostname: give one like agents.example.com",
            util::one_line(given, 80)
        );
    }
    if h.ends_with(".trycloudflare.com") {
        bail!("that's a quick tunnel's address, new each run: give your own domain's hostname");
    }
    Ok(h)
}

/// The tunnel's id in its token, when it is one: base64 of `{"a": account, "t": tunnel, "s":
/// secret}`.
fn tunnel_id(token: &str) -> Option<String> {
    let json = util::base64_decode(token)?;
    let v: serde_json::Value = serde_json::from_slice(&json).ok()?;
    let filled = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty());
    filled("a")?;
    filled("s")?;
    filled("t").map(str::to_owned)
}

/// The start of a tunnel's id, enough to tell it in Cloudflare's list.
fn short_id(id: &str) -> String {
    match id.char_indices().nth(8) {
        Some((i, _)) => format!("{}…", &id[..i]),
        None => id.to_owned(),
    }
}
