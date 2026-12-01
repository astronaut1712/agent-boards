//! A small web view of the running agents, for watching them from a phone.
//!
//! `agent-boards serve` starts an HTTP server on the local network and prints a QR code; scan
//! it and a phone shows the same agents the dashboard does, as cards, a board of lanes by
//! status, an office of desks, a graph or a timeline, refreshed every couple of seconds; tap
//! one to see its session. It serves one self-contained page and a few JSON endpoints.
//! Whoever has the link with its random token gets in, or, once a password is set
//! (`agent-boards serve password`), whoever signs in with it.
//!
//! The page only reads, unless the server runs with `--send`: then it can also type a prompt
//! into an agent that waits for one, as `agent-boards send` does. `--tunnel` makes it
//! reachable from the internet through a Cloudflare quick tunnel. Both need the password.
//! What the page shows is masked like the dashboard: credential-looking values hidden, long
//! texts cut. An agent's terminal is shown only with `--screen`.

mod api;
mod auth;
mod tunnel;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use qrcode::{Color, EcLevel, QrCode};
use serde::Deserialize;

use crate::collector::{Collector, Options, Snapshot};
use crate::model::Agent;
use crate::output;
use crate::send::{self, Pane};
use crate::util;

/// Request line plus headers may be at most this big.
const MAX_HEAD: usize = 16 * 1024;
/// A request body (a prompt, a password) may be at most this big.
const MAX_BODY: usize = 64 * 1024;
/// The longest prompt the page may send.
const MAX_PROMPT: usize = 8000;
/// A terminal is read at most this often, however many pages watch it.
const SCREEN_EVERY: Duration = Duration::from_secs(1);
/// The most scrollback a page can ask for, in lines.
const MAX_HISTORY: usize = 3000;

/// What the request threads share.
struct Shared {
    latest: Mutex<Latest>,
    /// `/api/sprites`, which never changes.
    sprites: String,
    /// The agents' terminals may be shown (`--screen`).
    screen: bool,
    /// Prompts may be sent from the page (`--send`).
    send: bool,
    gate: Gate,
    sessions: Mutex<auth::Sessions>,
    /// Wrong passwords lately. Held while a password is checked: one check at a time.
    login: Mutex<auth::Limiter>,
    /// One prompt at a time, so two can't mix in a terminal.
    typing: Mutex<()>,
    /// The tunnel's public host: requests through it name it as their origin.
    public_host: Option<String>,
    /// Terminals read lately, by agent.
    screens: Mutex<HashMap<u32, Screen>>,
}

/// How a visitor gets in.
enum Gate {
    /// With the link's random token (`?t=`): no password is set.
    Token(String),
    /// By signing in with the password.
    Password(auth::Password),
}

struct Latest {
    snapshot: Option<Arc<Snapshot>>,
    /// The snapshot in the stream's shape, for `/agents.json`.
    stream: String,
}

/// An agent's terminal as it was last read.
struct Screen {
    /// When the agent started: a new agent with a reused pid has a different pane.
    started: i64,
    /// The lines of scrollback it was read with.
    history: usize,
    pane: Option<Pane>,
    at: Instant,
    json: String,
}

impl Shared {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        lock(&self.latest).snapshot.clone()
    }

    fn caps(&self, req: &Request) -> api::Caps {
        api::Caps {
            screen: self.screen,
            send: self.send,
            login: matches!(self.gate, Gate::Password(_)),
            poll: if req.https() { 4 } else { 2 },
        }
    }
}

/// A lock that a panicked thread left behind still works: what it guards stays consistent.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Serve {
    /// Where to listen; the default depends on `tunnel`.
    pub bind: Option<IpAddr>,
    pub port: u16,
    pub interval: Duration,
    /// Open the page in a browser on this machine once it is up.
    pub open: bool,
    /// Print the link without the QR code.
    pub no_qr: bool,
    /// Show each agent's terminal on its page.
    pub screen: bool,
    /// Let the page send prompts.
    pub send: bool,
    /// Reach it from the internet through a Cloudflare quick tunnel.
    pub tunnel: bool,
}

/// `agent-boards serve password`: sets the password the page asks for, or removes it.
pub fn set_password(clear: bool) -> Result<()> {
    let shown = util::short_path(&auth::path());
    if clear {
        auth::save(None)?;
        println!(
            "Removed the password. The page goes back to the link with a token; --tunnel and \
             --send need a password."
        );
        return Ok(());
    }
    let had = auth::load().ok().flatten().is_some();
    let password = auth::ask_new()?;
    auth::save(Some(auth::Password::new(&password)?))?;
    println!(
        "{} the password; its hash is in {shown}. The page asks for it from the server's next \
         start.",
        if had { "Changed" } else { "Set" }
    );
    Ok(())
}

pub fn serve(opts: Options, cfg: Serve) -> Result<()> {
    let password = auth::load()?;
    if password.is_none() {
        for (on, flag) in [(cfg.tunnel, "--tunnel"), (cfg.send, "--send")] {
            if on {
                bail!(
                    "{flag} needs a password, so that a link that gets out isn't enough to get \
                     in: set one with `agent-boards serve password`"
                );
            }
        }
    }
    let gate = match password {
        Some(p) => Gate::Password(p),
        None => Gate::Token(auth::token()?),
    };
    // Through a tunnel the network has no need of it.
    let bind_ip = cfg.bind.unwrap_or(if cfg.tunnel {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    });
    let listener = bind(bind_ip, cfg.port)?;
    let port = listener.local_addr()?.port();
    let tunnel = if cfg.tunnel {
        println!(
            "\nOpening a Cloudflare quick tunnel… (about 15 seconds: its address works only once \
             Cloudflare has published it)"
        );
        Some(tunnel::start(port)?)
    } else {
        None
    };

    let shared = Arc::new(Shared {
        latest: Mutex::new(Latest {
            snapshot: None,
            stream: String::from("{\"at\":0,\"agents\":[]}"),
        }),
        sprites: api::sprites(),
        screen: cfg.screen,
        send: cfg.send,
        gate,
        sessions: Mutex::default(),
        login: Mutex::default(),
        typing: Mutex::new(()),
        public_host: tunnel.as_ref().map(|t| t.host().to_owned()),
        screens: Mutex::new(HashMap::new()),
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
                    let snapshot = Arc::new(collector.collect());
                    let stream = output::stream_json(&snapshot);
                    *lock(&shared.latest) = Latest {
                        snapshot: Some(snapshot),
                        stream,
                    };
                    std::thread::sleep(interval);
                }
            })
            .context("starting the collector thread")?;
    }

    let host = match bind_ip {
        // Bound to every interface: the phone needs this machine's address on the network.
        IpAddr::V4(ip) if ip.is_unspecified() => lan_ip().unwrap_or(bind_ip),
        other => other,
    };
    let local = match &shared.gate {
        Gate::Token(token) => format!("http://{}/?t={token}", socket(host, port)),
        Gate::Password(_) => format!("http://{}/", socket(host, port)),
    };
    announce(&Announce {
        local: &local,
        tunnel: tunnel.as_ref(),
        bind: bind_ip,
        port,
        qr: !cfg.no_qr,
        screen: cfg.screen,
        send: cfg.send,
        password: matches!(shared.gate, Gate::Password(_)),
    });
    if cfg.open {
        let _ = util::open_url(&local);
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let shared = Arc::clone(&shared);
        // A slow or stuck client ties up only its own thread.
        let _ = std::thread::Builder::new()
            .name("web-conn".into())
            .spawn(move || {
                let _ = handle(stream, &shared);
            });
    }
    drop(tunnel);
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

struct Announce<'a> {
    local: &'a str,
    tunnel: Option<&'a tunnel::Tunnel>,
    bind: IpAddr,
    port: u16,
    qr: bool,
    screen: bool,
    send: bool,
    password: bool,
}

fn announce(a: &Announce) {
    let what = if a.send { "" } else { ", read-only," };
    println!("\nagent-boards is serving the running agents{what} at:\n");
    let link = match a.tunnel {
        Some(t) => {
            let public = format!("{}/", t.url);
            println!("  {public}   from anywhere, through Cloudflare");
            println!("  {}   this machine\n", a.local);
            public
        }
        None => {
            println!("  {}\n", a.local);
            a.local.to_owned()
        }
    };
    if a.qr {
        let scan = if a.tunnel.is_some() {
            "Scan it with a phone."
        } else {
            "Scan it with a phone on the same network."
        };
        match qr(&link) {
            Some(art) => println!("{art}\n{scan}\n"),
            None => println!("(couldn't draw a QR code for the link)\n"),
        }
    }
    if a.password {
        println!("Sign in with your password (change it with `agent-boards serve password`).");
    }
    if a.send {
        println!(
            "The page can type a prompt into an agent that waits for one (--send). Anyone \
             signed in can,\nso it can make the agents run commands on this machine."
        );
    }
    if a.screen {
        println!(
            "Each agent's page shows its terminal too (--screen). Credential-looking values are \
             masked,\nbut a terminal can show things the masking misses."
        );
    }
    if a.password || a.send || a.screen {
        println!();
    }
    if a.tunnel.is_some() {
        println!(
            "Anyone on the internet who has the address can reach the page; the password keeps \
             them out.\nCloudflare carries the traffic, so it can see it. The address is new each \
             run.\nStop the server with Ctrl-C; the tunnel goes with it.\n"
        );
    } else if a.bind.is_loopback() {
        println!("Only this machine can reach it. Stop the server with Ctrl-C.\n");
    } else if a.password {
        println!(
            "Reachable by anyone who can connect to this machine on port {}; the password keeps \
             them out.\nStop the server with Ctrl-C.\n",
            a.port
        );
    } else {
        println!(
            "Reachable by anyone who can connect to this machine on port {} and has the link \
             above.\nThe link's token is the only thing keeping others out, so share it only \
             with yourself.\nStop the server with Ctrl-C.\n",
            a.port
        );
    }
}

/// A request, as far as the server needs it.
struct Request {
    method: String,
    path: String,
    query: String,
    /// Names in lowercase.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    peer: Option<SocketAddr>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == "cookie")
            .flat_map(|(_, v)| v.split(';'))
            .find_map(|c| {
                let (k, v) = c.trim().split_once('=')?;
                (k == name).then_some(v)
            })
    }

    /// Sent from this machine: a browser here, or the tunnel passing a request on.
    fn local(&self) -> bool {
        self.peer.is_some_and(|p| p.ip().is_loopback())
    }

    /// The browser came over HTTPS, which only a tunnel offers.
    fn https(&self) -> bool {
        self.local()
            && self
                .header("x-forwarded-proto")
                .is_some_and(|p| p.eq_ignore_ascii_case("https"))
    }

    /// Who sent it, for the log; through a tunnel, the address the tunnel reports.
    fn client(&self) -> String {
        let forwarded = self.local().then(|| {
            self.header("cf-connecting-ip")
                .or_else(|| self.header("x-forwarded-for")?.split(',').next())
        });
        if let Some(Some(ip)) = forwarded {
            // Only what an address is made of: the header could say anything.
            let ip: String = ip
                .trim()
                .chars()
                .filter(|c| c.is_ascii_hexdigit() || *c == '.' || *c == ':')
                .take(45)
                .collect();
            return format!("{ip} (through the tunnel)");
        }
        self.peer
            .map_or_else(|| "?".to_owned(), |p| p.ip().to_string())
    }
}

fn handle(stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let peer = stream.peer_addr().ok();
    let mut reader = BufReader::new(stream);

    // The request line, then headers up to a blank line; bounded so a client can't flood us.
    let mut first = String::new();
    let mut headers = Vec::new();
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
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if first.is_empty() {
                continue;
            }
            break;
        }
        if first.is_empty() {
            first = line.to_owned();
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }

    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut req = Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body: Vec::new(),
        peer,
    };
    match req.method.as_str() {
        "GET" | "HEAD" => {}
        "POST" => {
            // No length means no body; a chunked body isn't read.
            if req.header("transfer-encoding").is_some() {
                return reply(reader.get_mut(), Resp::text(411, "send a content-length"));
            }
            let length = match req.header("content-length") {
                None => 0,
                Some(v) => match v.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => {
                        return reply(reader.get_mut(), Resp::text(400, "bad content-length"));
                    }
                },
            };
            if length > MAX_BODY {
                return reply(reader.get_mut(), Resp::text(413, "too big"));
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            req.body = body;
        }
        _ => return reply(reader.get_mut(), Resp::text(405, "GET, HEAD or POST only")),
    }

    let resp = route(&req, shared);
    let resp = if req.method == "HEAD" {
        resp.headless()
    } else {
        resp
    };
    reply(reader.get_mut(), resp)
}

fn route(req: &Request, shared: &Shared) -> Resp {
    let path = req.path.as_str();
    let post = req.method == "POST";
    if path == "/favicon.ico" {
        return Resp::new(204, "text/plain", Vec::new());
    }
    if post && path == "/login" {
        return login(req, shared);
    }
    if post && path == "/logout" {
        return logout(req, shared);
    }
    if !allowed(req, shared) {
        let login = matches!(shared.gate, Gate::Password(_));
        // The page itself is the sign-in form until then.
        if login && !post && matches!(path, "/" | "/index.html") {
            return Resp::new(200, "text/html; charset=utf-8", LOGIN.into());
        }
        eprintln!("web: refused {} {path} from {}", req.method, req.client());
        return if login {
            Resp::json(401, api::error("sign in first"))
        } else {
            Resp::text(401, "add ?t=<token> to the link (see the terminal)")
        };
    }
    match path {
        "/" | "/index.html" if !post => Resp::new(200, "text/html; charset=utf-8", PAGE.into()),
        "/agents.json" if !post => Resp::json(200, lock(&shared.latest).stream.clone()),
        "/api/state" if !post => Resp::json(
            200,
            api::state(shared.snapshot().as_deref(), shared.caps(req)),
        ),
        "/api/sprites" if !post => Resp::json(200, shared.sprites.clone()),
        _ => match path.strip_prefix("/api/agents/") {
            Some(rest) => agent(req, rest, shared),
            None if post => Resp::text(405, "nothing to post here"),
            None => Resp::text(404, "not found"),
        },
    }
}

/// Whether the request may see the agents: the link's token, or a signed-in session.
fn allowed(req: &Request, shared: &Shared) -> bool {
    match &shared.gate {
        Gate::Token(token) => {
            query_token(&req.query).is_some_and(|t| auth::ct_eq(t.as_bytes(), token.as_bytes()))
        }
        Gate::Password(_) => req
            .cookie(auth::COOKIE)
            .is_some_and(|id| lock(&shared.sessions).touch(id)),
    }
}

/// A change asked for by the page itself, not by another site: it carries the page's own
/// header, which another site can't add without asking first (and nothing here answers), and
/// its origin, when the browser names one, is this server.
fn from_page(req: &Request, shared: &Shared) -> bool {
    if req.header("x-agent-boards").is_none() {
        return false;
    }
    let Some(origin) = req.header("origin") else {
        return true;
    };
    let host = origin.split_once("://").map_or(origin, |(_, h)| h);
    let forwarded = req
        .local()
        .then(|| req.header("x-forwarded-host"))
        .flatten();
    [req.header("host"), forwarded, shared.public_host.as_deref()]
        .into_iter()
        .flatten()
        .any(|h| h.eq_ignore_ascii_case(host))
}

/// `POST /login` with `{"password": …}`: a session cookie for the right password.
fn login(req: &Request, shared: &Shared) -> Resp {
    #[derive(Deserialize)]
    struct Login {
        password: String,
    }
    let Gate::Password(password) = &shared.gate else {
        return Resp::json(404, api::error("no password is set"));
    };
    if !from_page(req, shared) {
        return Resp::json(403, api::error("refused: it didn't come from the page"));
    }
    let Ok(Login { password: given }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"password\": \"…\"}"));
    };
    // Held through the check, so the count of wrong passwords can't be outrun.
    let mut limiter = lock(&shared.login);
    if let Some(wait) = limiter.wait() {
        let minutes = wait.as_secs().div_ceil(60).max(1);
        return Resp::json(
            429,
            api::error(&format!(
                "too many wrong passwords; try again in {minutes} min"
            )),
        )
        .header("retry-after", wait.as_secs().max(1).to_string());
    }
    if !password.verify(&given) {
        limiter.failed();
        eprintln!("web: a wrong password from {}", req.client());
        return Resp::json(401, api::error("wrong password"));
    }
    drop(limiter);
    let id = match lock(&shared.sessions).open() {
        Ok(id) => id,
        Err(e) => return Resp::json(500, api::error(&e.to_string())),
    };
    eprintln!("web: signed in from {}", req.client());
    Resp::json(200, String::from("{\"ok\":true}"))
        .header("set-cookie", auth::cookie(&id, req.https()))
}

/// `POST /logout`: ends the session.
fn logout(req: &Request, shared: &Shared) -> Resp {
    if !from_page(req, shared) {
        return Resp::json(403, api::error("refused: it didn't come from the page"));
    }
    if let Some(id) = req.cookie(auth::COOKIE) {
        lock(&shared.sessions).close(id);
    }
    Resp::json(200, String::from("{\"ok\":true}")).header("set-cookie", auth::cookie_gone())
}

/// `/api/agents/<pid>`, `/api/agents/<pid>/screen` and `POST /api/agents/<pid>/send`.
fn agent(req: &Request, rest: &str, shared: &Shared) -> Resp {
    let (pid, what) = rest.split_once('/').unwrap_or((rest, ""));
    let Ok(pid) = pid.parse::<u32>() else {
        return Resp::text(404, "not found");
    };
    let snapshot = shared.snapshot();
    // Only the agents in the latest snapshot: nothing else on this machine is shown or typed in.
    let Some((snapshot, agent)) = snapshot
        .as_deref()
        .and_then(|s| s.agents.iter().find(|a| a.pid == pid).map(|a| (s, a)))
    else {
        return Resp::json(404, api::error("no running agent has this pid"));
    };
    match (req.method == "POST", what) {
        (false, "") => Resp::json(200, api::detail(snapshot, agent)),
        (false, "screen") if !shared.screen => Resp::json(
            403,
            api::error("the terminal view is off; start the server with --screen"),
        ),
        (false, "screen") => {
            // How much scrollback above the screen: none unless the page scrolls back.
            let history = query_value(&req.query, "lines")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
                .min(MAX_HISTORY);
            Resp::json(
                200,
                screen(shared, pid, agent.started_at.timestamp(), history),
            )
        }
        (true, "send") => send_prompt(req, shared, agent),
        (true, _) => Resp::text(405, "nothing to post here"),
        _ => Resp::text(404, "not found"),
    }
}

/// Types a prompt into the agent's terminal and presses Enter, unless it is busy.
fn send_prompt(req: &Request, shared: &Shared, agent: &Agent) -> Resp {
    #[derive(Deserialize)]
    struct Prompt {
        text: String,
    }
    if !shared.send {
        return Resp::json(
            403,
            api::error("sending prompts is off; start the server with --send"),
        );
    }
    if !from_page(req, shared) {
        return Resp::json(403, api::error("refused: it didn't come from the page"));
    }
    let Ok(Prompt { text }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"text\": \"…\"}"));
    };
    let text = text.trim();
    if text.is_empty() {
        return Resp::json(400, api::error("nothing to send"));
    }
    let chars = text.chars().count();
    if chars > MAX_PROMPT {
        return Resp::json(
            413,
            api::error(&format!("a prompt can be {MAX_PROMPT} characters at most")),
        );
    }
    // A working agent may take keys as an interruption; one showing its own prompt would take
    // the text as its answer.
    if let Some(why) = send::refusal(agent.status) {
        return Resp::json(409, api::error(&format!("{} {why}", agent.project)));
    }
    let _one = lock(&shared.typing);
    let pane = match send::locate(agent.pid) {
        Ok(pane) => pane,
        Err(e) => return Resp::json(502, api::error(&e.to_string())),
    };
    if let Err(e) = send::send(&pane, text) {
        return Resp::json(
            502,
            api::error(&format!("couldn't type into {}: {e}", pane.describe())),
        );
    }
    // What was sent stays out of the log: a prompt can hold anything.
    eprintln!(
        "web: sent a prompt of {chars} characters to {} · {} (pid {}) from {}",
        agent.kind.label(),
        agent.project,
        agent.pid,
        req.client()
    );
    Resp::json(200, api::sent(&pane.describe()))
}

/// What the agent's terminal shows, with `history` lines of scrollback above, read again at
/// most once a second whoever asks.
fn screen(shared: &Shared, pid: u32, started: i64, history: usize) -> String {
    let known = {
        let mut screens = lock(&shared.screens);
        screens.retain(|_, s| s.at.elapsed() < Duration::from_secs(60));
        match screens.get(&pid).filter(|s| s.started == started) {
            Some(s) if s.history == history && s.at.elapsed() < SCREEN_EVERY => {
                return s.json.clone();
            }
            Some(s) => s.pane.clone(),
            None => None,
        }
    };
    // Read the pane where it was last found, else look for it again: panes move and close.
    let read = |pane: Pane| send::capture_back(&pane, history).map(|text| (pane, text));
    let result = match known {
        Some(pane) => read(pane).or_else(|_| send::locate(pid).and_then(read)),
        None => send::locate(pid).and_then(read),
    };
    let (pane, json) = match result {
        Ok((pane, text)) => {
            let json = api::screen(&pane.describe(), &text);
            (Some(pane), json)
        }
        Err(e) => (None, api::error(&format!("can't show this terminal: {e}"))),
    };
    lock(&shared.screens).insert(
        pid,
        Screen {
            started,
            history,
            pane,
            at: Instant::now(),
            json: json.clone(),
        },
    );
    json
}

/// The value of `name` in a query string.
fn query_value<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == name).then_some(v)
    })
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
    /// More headers: set-cookie, retry-after.
    headers: Vec<(&'static str, String)>,
    /// A HEAD request gets the headers without the body.
    head_only: bool,
}

impl Resp {
    fn new(status: u16, content_type: &'static str, body: Vec<u8>) -> Resp {
        Resp {
            status,
            content_type,
            body,
            headers: Vec::new(),
            head_only: false,
        }
    }

    fn text(status: u16, msg: &str) -> Resp {
        Resp::new(status, "text/plain; charset=utf-8", msg.as_bytes().to_vec())
    }

    fn json(status: u16, body: String) -> Resp {
        Resp::new(status, "application/json; charset=utf-8", body.into_bytes())
    }

    fn header(mut self, name: &'static str, value: String) -> Resp {
        self.headers.push((name, value));
        self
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
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "OK",
    };
    // Everything is inline and same-origin; lock the page down and never cache the data.
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\n\
         content-type: {}\r\n\
         content-length: {}\r\n\
         cache-control: no-store\r\n\
         x-content-type-options: nosniff\r\n\
         x-frame-options: DENY\r\n\
         referrer-policy: no-referrer\r\n\
         content-security-policy: default-src 'none'; style-src 'unsafe-inline'; \
         script-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; \
         frame-ancestors 'none'\r\n\
         connection: close\r\n",
        resp.status,
        resp.content_type,
        resp.body.len(),
    );
    for (name, value) in &resp.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    if resp.head_only {
        return stream.write_all(head.as_bytes());
    }
    // Small bodies: one write.
    let mut out = head.into_bytes();
    out.extend_from_slice(&resp.body);
    stream.write_all(&out)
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

/// The page: one self-contained file with no outside resources, so it works on a phone over
/// the local network with nothing else to load.
const PAGE: &str = include_str!("web/page.html");
/// The sign-in form, shown instead of the page until the password is given.
const LOGIN: &str = include_str!("web/login.html");
