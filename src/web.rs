//! A small read-only web view of the running agents, for watching them from a phone.
//!
//! `agent-boards serve` starts an HTTP server on the local network and prints a QR code; scan
//! it and a phone shows the same agents the dashboard does, refreshed every couple of seconds.
//! It serves one self-contained page and one JSON endpoint, both behind a random token that
//! the QR's link carries. Nothing can be sent or changed from here: the page only reads the
//! masked snapshot that `agent-boards stream` produces.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use qrcode::{Color, EcLevel, QrCode};

use crate::collector::{Collector, Options};
use crate::output;

/// Request line plus headers may be at most this big.
const MAX_HEAD: usize = 16 * 1024;

/// The latest snapshot as a JSON string, shared with the request threads.
struct Shared {
    json: Mutex<String>,
}

pub struct Serve {
    pub bind: IpAddr,
    pub port: u16,
    pub interval: Duration,
    /// Open the page in a browser on this machine once it is up.
    pub open: bool,
    /// Print the link without the QR code.
    pub no_qr: bool,
}

pub fn serve(opts: Options, cfg: Serve) -> Result<()> {
    let token = token();
    let shared = Arc::new(Shared {
        json: Mutex::new(String::from("{\"at\":0,\"agents\":[]}")),
    });

    // One collector in the background; each request serves the latest snapshot.
    {
        let shared = Arc::clone(&shared);
        let interval = cfg.interval;
        std::thread::Builder::new()
            .name("web-collector".into())
            .spawn(move || {
                let mut collector = Collector::new(opts);
                collector.prime();
                std::thread::sleep(
                    sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)),
                );
                loop {
                    let json = output::stream_json(&collector.collect());
                    if let Ok(mut slot) = shared.json.lock() {
                        *slot = json;
                    }
                    std::thread::sleep(interval);
                }
            })
            .context("starting the collector thread")?;
    }

    let listener = bind(cfg.bind, cfg.port)?;
    let port = listener.local_addr()?.port();
    let host = match cfg.bind {
        // Bound to every interface: the phone needs this machine's address on the network.
        IpAddr::V4(ip) if ip.is_unspecified() => lan_ip().unwrap_or(cfg.bind),
        other => other,
    };
    let url = format!("http://{}/?t={token}", socket(host, port));
    announce(&url, cfg.bind, port, cfg.no_qr);
    if cfg.open {
        let _ = crate::util::open_url(&url);
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let shared = Arc::clone(&shared);
        let token = token.clone();
        // A slow or stuck client ties up only its own thread.
        let _ = std::thread::Builder::new()
            .name("web-conn".into())
            .spawn(move || {
                let _ = handle(stream, &token, &shared);
            });
    }
    Ok(())
}

/// Listens on `port`, or the next few when it is taken; port 0 lets the OS choose.
fn bind(ip: IpAddr, port: u16) -> Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind(SocketAddr::new(ip, 0)).context("binding a port");
    }
    let mut last = None;
    for p in port..port.saturating_add(10) {
        match TcpListener::bind(SocketAddr::new(ip, p)) {
            Ok(l) => return Ok(l),
            Err(e) => last = Some((p, e)),
        }
    }
    match last {
        Some((p, e)) => Err(e).with_context(|| format!("binding a port from {port} to {p}")),
        None => bail!("no port to bind"),
    }
}

/// `host:port`, with IPv6 in brackets.
fn socket(host: IpAddr, port: u16) -> String {
    match host {
        IpAddr::V6(_) => format!("[{host}]:{port}"),
        IpAddr::V4(_) => format!("{host}:{port}"),
    }
}

fn announce(url: &str, bind: IpAddr, port: u16, no_qr: bool) {
    println!("\nagent-boards is serving the running agents, read-only, at:\n\n  {url}\n");
    if !no_qr {
        match qr(url) {
            Some(art) => println!("{art}\nScan it with a phone on the same network.\n"),
            None => println!("(couldn't draw a QR code for the link)\n"),
        }
    }
    if bind.is_loopback() {
        println!("Only this machine can reach it. Stop the server with Ctrl-C.\n");
    } else {
        println!(
            "Reachable by anyone who can connect to this machine on port {port} and has the \
             link above.\nThe link's token is the only thing keeping others out, so share it \
             only with yourself.\nStop the server with Ctrl-C.\n"
        );
    }
}

fn handle(stream: TcpStream, token: &str, shared: &Shared) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let peer = stream.peer_addr().ok();
    let mut reader = BufReader::new(stream);

    // The request line, then headers up to a blank line; bounded so a client can't flood us.
    let mut head = String::new();
    let mut total = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        total += n;
        if total > MAX_HEAD {
            return reply(
                reader.get_mut(),
                Resp::text(431, "request header too large"),
            );
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if head.is_empty() {
            head = line;
        }
    }

    let mut parts = head.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method != "GET" && method != "HEAD" {
        return reply(reader.get_mut(), Resp::text(405, "only GET"));
    }

    let resp = route(path, query, token, shared, peer);
    let resp = if method == "HEAD" {
        resp.headless()
    } else {
        resp
    };
    reply(reader.get_mut(), resp)
}

fn route(path: &str, query: &str, token: &str, shared: &Shared, peer: Option<SocketAddr>) -> Resp {
    if path == "/favicon.ico" {
        return Resp::new(204, "text/plain", Vec::new());
    }
    // Every page and endpoint needs the token. A tokenless visitor gets nothing.
    if !query_token(query).is_some_and(|t| ct_eq(t.as_bytes(), token.as_bytes())) {
        if let Some(peer) = peer {
            eprintln!("web: refused a request without the right token from {peer}");
        }
        return Resp::text(401, "add ?t=<token> to the link (see the terminal)");
    }
    match path {
        "/" | "/index.html" => Resp::new(200, "text/html; charset=utf-8", PAGE.into()),
        "/agents.json" => {
            let json = shared.json.lock().map(|s| s.clone()).unwrap_or_default();
            Resp::new(200, "application/json; charset=utf-8", json.into_bytes())
        }
        _ => Resp::text(404, "not found"),
    }
}

/// The value of `t` in a query string.
fn query_token(query: &str) -> Option<&str> {
    query
        .split('&')
        .find_map(|p| p.strip_prefix("t="))
        .filter(|t| !t.is_empty())
}

struct Resp {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    /// A HEAD request gets the headers without the body.
    head_only: bool,
}

impl Resp {
    fn new(status: u16, content_type: &'static str, body: Vec<u8>) -> Resp {
        Resp {
            status,
            content_type,
            body,
            head_only: false,
        }
    }

    fn text(status: u16, msg: &str) -> Resp {
        Resp::new(status, "text/plain; charset=utf-8", msg.as_bytes().to_vec())
    }

    fn headless(mut self) -> Resp {
        self.head_only = true;
        self
    }
}

fn reply(stream: &mut TcpStream, resp: Resp) -> std::io::Result<()> {
    let reason = match resp.status {
        200 => "OK",
        204 => "No Content",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        _ => "OK",
    };
    // Everything is inline and same-origin; lock the page down and never cache the data.
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\n\
         content-type: {}\r\n\
         content-length: {}\r\n\
         cache-control: no-store\r\n\
         x-content-type-options: nosniff\r\n\
         referrer-policy: no-referrer\r\n\
         content-security-policy: default-src 'none'; style-src 'unsafe-inline'; \
         script-src 'unsafe-inline'; connect-src 'self'\r\n\
         connection: close\r\n\r\n",
        resp.status,
        resp.content_type,
        resp.body.len(),
    );
    if resp.head_only {
        return stream.write_all(head.as_bytes());
    }
    // Small bodies: one write.
    let mut out = std::mem::take(&mut head).into_bytes();
    out.extend_from_slice(&resp.body);
    stream.write_all(&out)
}

/// A random 128-bit token as hex, from the system's randomness.
fn token() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(&mut buf).is_ok()
    {
        return hex(&buf);
    }
    // No /dev/urandom: mix a few changing values. Good enough to not be guessable at a glance.
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut h);
    std::process::id().hash(&mut h);
    (&buf as *const u8 as usize).hash(&mut h);
    let a = h.finish();
    Instant::now().elapsed().hash(&mut h);
    let b = h.finish();
    format!("{a:016x}{b:016x}")
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Compares two byte strings without giving away where they differ.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// This machine's address on the local network: the source address for reaching outside.
/// Connecting a UDP socket sends nothing; it just picks the outgoing interface.
fn lan_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    sock.local_addr().ok().map(|a| a.ip())
}

/// The link as a QR code in half-block characters (two rows of modules per line), dark on a
/// light quiet zone, so a phone camera reads it from the terminal.
fn qr(url: &str) -> Option<String> {
    let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M).ok()?;
    let width = code.width();
    let cells = code.to_colors();
    let dark = |x: usize, y: usize| -> bool {
        // Outside the code is the light quiet zone.
        if x >= width || y >= width {
            return false;
        }
        cells[y * width + x] == Color::Dark
    };
    const QUIET: usize = 2;
    let span = width + QUIET * 2;
    let black = "\x1b[38;2;0;0;0m";
    let white_bg = "\x1b[48;2;255;255;255m";
    let mut out = String::new();
    // Each line is two module rows: the upper half is the foreground, the lower the background.
    let mut row = 0;
    while row < span {
        out.push_str(white_bg);
        out.push_str(black);
        for col in 0..span {
            let x = col.wrapping_sub(QUIET);
            let upper = dark(x, row.wrapping_sub(QUIET));
            let lower = dark(x, (row + 1).wrapping_sub(QUIET));
            // On a white background: ▀ paints the top half black, █ both, space neither.
            out.push(match (upper, lower) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push_str("\x1b[0m\n");
        row += 2;
    }
    Some(out)
}

/// The page: one self-contained file, no outside resources, so it works on a phone over the
/// local network with nothing else to load. It polls `/agents.json` and draws the agents.
const PAGE: &str = r###"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark">
<title>agent-boards</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body {
    margin: 0; font: 15px/1.4 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    background: #0b0d13; color: #e4e7ee;
    padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
  }
  header {
    position: sticky; top: 0; background: #0b0d13ee; backdrop-filter: blur(8px);
    padding: 14px 16px 10px; border-bottom: 1px solid #2c3343; z-index: 1;
  }
  h1 { margin: 0; font-size: 16px; font-weight: 700; letter-spacing: .3px; }
  h1 .star { color: #2dd4bf; }
  #counts { margin-top: 6px; display: flex; flex-wrap: wrap; gap: 6px; font-size: 12px; }
  .pill { padding: 1px 8px; border-radius: 999px; font-weight: 700; color: #0a0c12; }
  #status { color: #98a0b2; font-weight: 500; background: none; padding: 0; }
  main { padding: 12px; display: grid; gap: 10px; grid-template-columns: 1fr; max-width: 820px; margin: 0 auto; }
  @media (min-width: 620px) { main { grid-template-columns: 1fr 1fr; } }
  .card {
    background: #131720; border: 1px solid #2c3343; border-radius: 12px; padding: 12px 14px;
    border-left-width: 4px;
  }
  .top { display: flex; align-items: center; gap: 8px; }
  .dot { width: 10px; height: 10px; border-radius: 50%; flex: none; }
  .project { font-weight: 700; font-size: 15px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .kind { font-size: 11px; font-weight: 600; margin-left: auto; flex: none; }
  .what { margin-top: 7px; color: #c3c9d6; font-size: 13px; word-break: break-word; }
  .what .tool { color: #2dd4bf; font-weight: 600; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
  .meta { margin-top: 7px; display: flex; flex-wrap: wrap; gap: 4px 12px; font-size: 12px; color: #98a0b2; }
  .guard { margin-top: 8px; font-size: 12px; }
  .gline { display: flex; gap: 6px; align-items: baseline; }
  .gtag { font-weight: 700; flex: none; }
  .gwhat { color: #c3c9d6; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .empty { color: #98a0b2; text-align: center; padding: 40px 12px; grid-column: 1 / -1; }
  .offline { color: #f87171; }
</style>
</head>
<body>
<header>
  <h1><span class="star">&#10038;</span> agent-boards</h1>
  <div id="counts"><span id="status">connecting&#8230;</span></div>
</header>
<main id="agents"></main>
<script>
const T = new URLSearchParams(location.search).get("t") || "";
const STATUS = {
  input:   {c: "#f472b6", t: "needs you"},
  waiting: {c: "#facc15", t: "waiting"},
  failed:  {c: "#f87171", t: "failed"},
  working: {c: "#4ade80", t: "working"},
  idle:    {c: "#64748b", t: "idle"},
  running: {c: "#94a3b8", t: "running"},
};
const KIND = {
  claude: "#d97757", codex: "#2dd4bf", kiro: "#a78bfa", gemini: "#6091fa", agy: "#7dd3fc",
};
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};
function ago(since) {
  if (!since) return "";
  let s = Math.max(0, Math.floor(Date.now() / 1000) - since);
  if (s < 60) return s + "s";
  if (s < 3600) return Math.floor(s / 60) + "m";
  if (s < 86400) return Math.floor(s / 3600) + "h" + String(Math.floor(s % 3600 / 60)).padStart(2, "0") + "m";
  return Math.floor(s / 86400) + "d" + Math.floor(s % 86400 / 3600) + "h";
}
function card(a) {
  const st = STATUS[a.status] || STATUS.running;
  const kc = KIND[a.kind] || "#d4d4d8";
  const c = el("div", "card");
  c.style.borderLeftColor = st.c;
  const top = el("div", "top");
  const dot = el("span", "dot"); dot.style.background = st.c; top.appendChild(dot);
  top.appendChild(el("span", "project", a.project || "?"));
  const kind = el("span", "kind", a.name || a.kind); kind.style.color = kc; top.appendChild(kind);
  c.appendChild(top);

  const what = el("div", "what");
  if (a.status === "working" && a.doing === "tool" && a.tool) {
    what.appendChild(el("span", "tool", a.tool));
    if (a.what) what.appendChild(document.createTextNode(" " + a.what));
  } else if (a.status === "working" && a.doing === "thinking") {
    what.textContent = "thinking\u2026";
  } else {
    what.textContent = a.what || st.t;
  }
  c.appendChild(what);

  const meta = el("div", "meta");
  meta.appendChild(el("span", null, st.t + (a.since ? " \u00b7 " + ago(a.since) : "")));
  if (a.subagents) meta.appendChild(el("span", null, "\u21b3 " + a.subagents + " sub"));
  meta.appendChild(el("span", null, "pid " + a.pid));
  c.appendChild(meta);

  if (a.guard && a.guard.length) {
    const g = el("div", "guard");
    const worst = a.guard.some(f => f.level === "alert") ? "#f87171" : "#facc15";
    const f = a.guard[0];
    const line = el("div", "gline");
    const tag = el("span", "gtag", "\u25b2 " + a.guard.length); tag.style.color = worst;
    line.appendChild(tag);
    line.appendChild(el("span", null, f.why));
    g.appendChild(line);
    const w = el("div", "gwhat", f.what); g.appendChild(w);
    c.appendChild(g);
  }
  return c;
}
function render(data) {
  const counts = {};
  for (const a of data.agents) counts[a.status] = (counts[a.status] || 0) + 1;
  const bar = document.getElementById("counts");
  bar.textContent = "";
  const n = data.agents.length;
  const tot = el("span", null, n + (n === 1 ? " agent" : " agents"));
  tot.style.fontWeight = "700"; bar.appendChild(tot);
  for (const s of ["input", "working", "waiting", "failed", "idle", "running"]) {
    if (!counts[s]) continue;
    const p = el("span", "pill", counts[s] + " " + (STATUS[s] ? STATUS[s].t : s));
    p.style.background = STATUS[s].c; bar.appendChild(p);
  }
  const main = document.getElementById("agents");
  main.textContent = "";
  if (!n) { main.appendChild(el("div", "empty", "No running agents.")); return; }
  for (const a of data.agents) main.appendChild(card(a));
}
let fails = 0;
async function poll() {
  try {
    const r = await fetch("/agents.json?t=" + encodeURIComponent(T), { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    render(await r.json());
    const s = document.getElementById("status");
    s.className = ""; s.textContent = "live \u00b7 updated just now";
    fails = 0;
  } catch (e) {
    fails++;
    if (fails > 1) {
      const s = document.getElementById("status");
      s.className = "offline"; s.textContent = "disconnected \u2014 retrying\u2026";
    }
  }
}
poll();
setInterval(poll, 2000);
</script>
</body>
</html>
"###;
