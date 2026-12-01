//! A public HTTPS address for the web view: a Cloudflare quick tunnel, which `cloudflared`
//! opens with no account, at a new `*.trycloudflare.com` address each run.
//!
//! cloudflared runs under a small shell that stops it once the server's end of a pipe closes,
//! so it goes away with the server however the server ends.

use std::io::{BufRead, BufReader, Read};
use std::net::{ToSocketAddrs, UdpSocket};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::util;

pub struct Tunnel {
    /// The public address, `https://….trycloudflare.com`.
    pub url: String,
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

/// Opens a quick tunnel to the server on `port`, and waits until its address answers. What
/// goes wrong with it later goes to `log`.
pub fn start(port: u16, log: Box<dyn Fn(String) + Send>) -> Result<Tunnel> {
    let path = util::which("cloudflared").ok_or_else(|| {
        anyhow!("--tunnel needs cloudflared: `brew install cloudflared` (no account needed)")
    })?;
    let local = format!("http://127.0.0.1:{port}");
    // cloudflared runs in the background, and a watcher stops it when our end of fd 3 closes:
    // the server stopped, however it stopped. The shell ends when cloudflared does, so an early
    // failure shows at once. (fd 3, because a background command's stdin is /dev/null.)
    let script = r#"exec 3<&0
"$@" </dev/null 3<&- &
tunnel=$!
(read -r line <&3; kill "$tunnel" 2>/dev/null) >/dev/null 2>&1 &
exec 3<&-
wait "$tunnel""#;
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("agent-boards-tunnel")
        .arg(&path)
        .args(["tunnel", "--no-autoupdate", "--url", &local])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting cloudflared")?;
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
    let mut tunnel = Tunnel {
        url: String::new(),
        watch: child.stdin.take(),
        child,
        closed: Arc::new(AtomicBool::new(false)),
    };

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
    // From here on its log only matters when something goes wrong.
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
    Ok(tunnel)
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
