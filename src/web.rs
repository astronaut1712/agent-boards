//! A small web view of the running agents, for watching them from a phone.
//!
//! `agent-boards serve` starts an HTTP server on the local network and prints a QR code (`w`
//! on the dashboard does the same without leaving it); scan it and a phone shows the same
//! agents the dashboard does, as cards, a board of lanes by status, an office of desks, a graph
//! or a timeline, refreshed every couple of seconds; tap one to see its session. It serves one
//! self-contained page and a few JSON endpoints. Whoever has the link with its random token
//! gets in, or, once a password is set (`agent-boards serve password`), whoever signs in with
//! it.
//!
//! The page only reads, unless the server runs with `--send`: then it can also type a prompt
//! into an agent that waits for one, as `agent-boards send` does, answer the permission prompt
//! or question an agent shows, as `agent-boards answer` does, name agents, and ask the master,
//! as `agent-boards ask` does. `--tunnel` makes it reachable from the internet through a
//! Cloudflare quick tunnel. Both need the password. What the page shows is masked like the
//! dashboard: credential-looking values hidden, long texts cut. An agent's terminal is shown
//! only with `--screen`.

mod api;
mod auth;
mod push;
mod tunnel;

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use qrcode::{Color, EcLevel, QrCode};
use serde::Deserialize;

use crate::collector::{Collector, Options, Snapshot};
use crate::launch::Handoffs;
use crate::model::{Agent, Status};
use crate::send::{self, Pane};
use crate::themes::Theme;
use crate::{answer, master, names, output, tui, util};

pub use tunnel::Tunnel;

/// Request line plus headers may be at most this big.
const MAX_HEAD: usize = 16 * 1024;
/// A request body (a prompt, a password) may be at most this big.
const MAX_BODY: usize = 64 * 1024;
/// The longest prompt the page may send.
const MAX_PROMPT: usize = 8000;
/// The longest request the page may give the master.
const MAX_REQUEST: usize = 4000;
/// A terminal is read at most this often, however many pages watch it.
const SCREEN_EVERY: Duration = Duration::from_secs(1);
/// The most scrollback a page can ask for, in lines.
const MAX_HISTORY: usize = 3000;
/// Requests to the master kept for the page to read, and for how long.
const JOBS: usize = 8;
const JOB_KEEP: Duration = Duration::from_secs(30 * 60);
/// Log lines kept for the dashboard, when the server runs in it.
const NOTES: usize = 50;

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
    /// One prompt or answer at a time, so two can't mix in a terminal.
    typing: Mutex<()>,
    /// The tunnel's public host: requests through it name it as their origin.
    public_host: Mutex<Option<String>>,
    /// Terminals read lately, by agent.
    screens: Mutex<HashMap<u32, Screen>>,
    /// Who answers the page's requests to the master, with `--send`.
    master: Option<master::Master>,
    jobs: Mutex<Jobs>,
    /// New agents the master started, which get their prompt once they are up.
    handoffs: Mutex<Handoffs<String>>,
    /// The hand-offs are being looked after, in the background.
    handing: AtomicBool,
    /// The log goes to `notes`, for the dashboard, instead of stderr.
    quiet: bool,
    notes: Mutex<VecDeque<String>>,
    /// Set when the server is to stop.
    stopped: AtomicBool,
    /// Pushes to the devices that turned them on; only with a password.
    push: Option<push::Push>,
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
    /// The dashboard's theme as of the snapshot, which the page takes unless it has its own.
    theme: Theme,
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

/// Requests to the master, newest last.
#[derive(Default)]
struct Jobs {
    next: u64,
    all: Vec<Job>,
}

struct Job {
    id: u64,
    request: String,
    at: Instant,
    state: Arc<Mutex<JobState>>,
    /// What became of the prompts that were sent, once they were.
    sent: Option<Vec<api::Sent>>,
}

enum JobState {
    Thinking,
    /// The answer, and its turn in the chat, unless a new chat started meanwhile.
    Done(master::Plan, Option<u64>),
    Failed(String),
}

impl Shared {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        lock(&self.latest).snapshot.clone()
    }

    fn theme(&self) -> Theme {
        lock(&self.latest).theme
    }

    fn caps(&self, req: &Request) -> api::Caps {
        api::Caps {
            screen: self.screen,
            send: self.send,
            login: matches!(self.gate, Gate::Password(_)),
            master: self.send && self.master.is_some(),
            poll: if req.https() { 4 } else { 2 },
            push: self.push_here(req),
        }
    }

    /// Whether a device may turn pushes on from where this request came: `ok`, else what is
    /// missing. A subscription lives at the page's address, so the address has to stay the
    /// same: the https address of your own domain's tunnel, or this machine.
    fn push_here(&self, req: &Request) -> &'static str {
        if self.push.is_none() {
            return "password";
        }
        let host = req.header("host").unwrap_or("");
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        let fixed = if req.https() {
            // A quick tunnel's address is new each run.
            !name.to_ascii_lowercase().ends_with(".trycloudflare.com")
        } else {
            req.local()
                && req.header("x-forwarded-proto").is_none()
                && matches!(name, "127.0.0.1" | "localhost" | "[::1]")
        };
        if fixed { "ok" } else { "address" }
    }

    fn log(&self, line: String) {
        if !self.quiet {
            eprintln!("{line}");
            return;
        }
        let mut notes = lock(&self.notes);
        notes.push_back(line);
        while notes.len() > NOTES {
            notes.pop_front();
        }
    }

    /// Serves this snapshot from now on, and hands the master's prompts to new agents that are
    /// up in it.
    fn publish(self: &Arc<Self>, snapshot: Arc<Snapshot>) {
        // Read with each snapshot, so a `c` in the dashboard reaches the page at its next ask.
        let theme = tui::remembered_theme();
        let stream = output::stream_json(&snapshot, theme);
        *lock(&self.latest) = Latest {
            snapshot: Some(Arc::clone(&snapshot)),
            stream,
            theme,
        };
        // After the snapshot is served: a page that asks from now on sees what is pushed.
        if let Some(push) = &self.push {
            push.publish(&snapshot, || {
                let shared = Arc::downgrade(self);
                Box::new(move |line| {
                    if let Some(s) = shared.upgrade() {
                        s.log(line);
                    }
                })
            });
        }
        if lock(&self.handoffs).len() == 0 || self.handing.swap(true, Ordering::SeqCst) {
            return;
        }
        // Typing a prompt takes a moment; the snapshot doesn't wait for it.
        let shared = Arc::clone(self);
        thread::spawn(move || {
            let done = lock(&shared.handoffs).poll(&snapshot.agents);
            shared.handing.store(false, Ordering::SeqCst);
            for d in done {
                let (text, _) = master::report(&d);
                shared.log(format!("web: the master's prompt: {text}"));
            }
        });
    }

    /// The name an agent was just given, in what is served until the next snapshot.
    fn relabel(&self, pid: u32, label: Option<String>) {
        let mut latest = lock(&self.latest);
        let Some(snapshot) = &latest.snapshot else {
            return;
        };
        let mut s = Snapshot::clone(snapshot);
        for a in s.agents.iter_mut().filter(|a| a.pid == pid) {
            a.label = label.clone();
        }
        latest.stream = output::stream_json(&s, latest.theme);
        latest.snapshot = Some(Arc::new(s));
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

/// Whether a password is set for the page.
pub fn has_password() -> bool {
    auth::load().ok().flatten().is_some()
}

/// `agent-boards serve tunnel`: sets your own Cloudflare tunnel, says which is set, or removes
/// it.
pub fn configure_tunnel(hostname: Option<&str>, clear: bool) -> Result<()> {
    tunnel::configure(hostname, clear)
}

/// The hostname of your own tunnel, when one is set.
pub fn fixed_tunnel() -> Option<String> {
    tunnel::load_fixed().ok().flatten().map(|f| f.hostname)
}

/// Where a server gets its snapshots.
pub enum Feed {
    /// From a collector of its own, this often.
    Collect(Options, Duration),
    /// From `Server::publish`: the dashboard collects them already.
    Publish,
}

/// What a server is started with.
pub struct Start {
    pub bind: IpAddr,
    pub port: u16,
    /// That port or none: your own tunnel sends to the port set in Cloudflare.
    pub exact: bool,
    pub screen: bool,
    pub send: bool,
    /// Keeps the log for `Server::notes` instead of writing it to stderr, which the dashboard
    /// would draw over.
    pub quiet: bool,
    pub feed: Feed,
}

/// A running server. It stops when dropped, and its tunnel with it.
pub struct Server {
    shared: Arc<Shared>,
    bind: IpAddr,
    port: u16,
    /// The link on this machine's network.
    local: String,
    tunnel: Option<Tunnel>,
    listen: Option<JoinHandle<()>>,
}

/// Starts serving: listens, and answers each request in a thread of its own.
pub fn start(cfg: Start) -> Result<Server> {
    let password = auth::load()?;
    if cfg.send && password.is_none() {
        bail!("sending from the page needs a password: set one with `agent-boards serve password`");
    }
    // Those signed in with this password stay signed in across restarts, and the devices that
    // turned pushes on with it get them.
    let sessions = password
        .as_ref()
        .map_or_else(auth::Sessions::default, auth::Sessions::load);
    let push = password.as_ref().map(|p| push::Push::new(p.fingerprint()));
    let gate = match password {
        Some(p) => Gate::Password(p),
        None => Gate::Token(auth::token()?),
    };
    let listener = if cfg.exact {
        bind_exact(cfg.bind, cfg.port)?
    } else {
        bind(cfg.bind, cfg.port)?
    };
    let port = listener.local_addr()?.port();
    // The master answers only where the page may act on what it says.
    let master = match cfg.send {
        true => master::Settings::load()
            .and_then(|s| master::Master::pick(&s))
            .ok(),
        false => None,
    };
    let shared = Arc::new(Shared {
        latest: Mutex::new(Latest {
            snapshot: None,
            stream: String::from("{\"at\":0,\"agents\":[]}"),
            theme: tui::remembered_theme(),
        }),
        sprites: api::sprites(),
        screen: cfg.screen,
        send: cfg.send,
        gate,
        sessions: Mutex::new(sessions),
        login: Mutex::default(),
        typing: Mutex::new(()),
        public_host: Mutex::new(None),
        screens: Mutex::new(HashMap::new()),
        master,
        jobs: Mutex::default(),
        handoffs: Mutex::default(),
        handing: AtomicBool::new(false),
        quiet: cfg.quiet,
        notes: Mutex::default(),
        stopped: AtomicBool::new(false),
        push,
    });

    // One collector in the background; each request serves the latest snapshot.
    if let Feed::Collect(opts, interval) = cfg.feed {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("web-collector".into())
            .spawn(move || {
                let mut collector = Collector::new(opts);
                collector.prime();
                thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
                while !shared.stopped.load(Ordering::SeqCst) {
                    shared.publish(Arc::new(collector.collect()));
                    thread::sleep(interval);
                }
            })
            .context("starting the collector thread")?;
    }

    let listen = {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("web-listen".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if shared.stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let shared = Arc::clone(&shared);
                    // A slow or stuck client ties up only its own thread.
                    let _ = thread::Builder::new()
                        .name("web-conn".into())
                        .spawn(move || {
                            let _ = handle(stream, &shared);
                        });
                }
            })
            .context("starting the server thread")?
    };

    let host = match cfg.bind {
        // Bound to every interface: the phone needs this machine's address on the network.
        IpAddr::V4(ip) if ip.is_unspecified() => lan_ip().unwrap_or(cfg.bind),
        other => other,
    };
    let local = match &shared.gate {
        Gate::Token(token) => format!("http://{}/?t={token}", socket(host, port)),
        Gate::Password(_) => format!("http://{}/", socket(host, port)),
    };
    Ok(Server {
        shared,
        bind: cfg.bind,
        port,
        local,
        tunnel: None,
        listen: Some(listen),
    })
}

impl Server {
    /// Serves this snapshot from now on.
    pub fn publish(&self, snapshot: &Snapshot) {
        self.shared.publish(Arc::new(snapshot.clone()));
    }

    /// The link on this machine's network.
    pub fn local(&self) -> &str {
        &self.local
    }

    /// The tunnel's link, while there is a tunnel.
    pub fn public(&self) -> Option<String> {
        self.tunnel.as_ref().map(|t| format!("{}/", t.url))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Visitors sign in with the password (else they need the link's token).
    pub fn password(&self) -> bool {
        matches!(self.shared.gate, Gate::Password(_))
    }

    pub fn screen(&self) -> bool {
        self.shared.screen
    }

    pub fn send(&self) -> bool {
        self.shared.send
    }

    /// Who answers the page's requests to the master, if anyone does.
    pub fn master(&self) -> Option<String> {
        self.shared
            .master
            .as_ref()
            .filter(|_| self.shared.send)
            .map(master::Master::describe)
    }

    /// What was logged since the last call, oldest first.
    pub fn notes(&self) -> Vec<String> {
        lock(&self.shared.notes).drain(..).collect()
    }

    pub fn has_tunnel(&self) -> bool {
        self.tunnel.is_some()
    }

    /// The tunnel is your own, at an address that stays the same.
    pub fn tunnel_fixed(&self) -> bool {
        self.tunnel.as_ref().is_some_and(|t| t.fixed)
    }

    /// What opens a tunnel to this server, in the 15 seconds or so that takes: to run in a
    /// thread, and give its tunnel to `set_tunnel`.
    pub fn tunnel_opener(&self) -> Result<impl FnOnce() -> Result<Tunnel> + Send + 'static> {
        if !self.password() {
            bail!(
                "the tunnel needs a password, so that a link that gets out isn't enough to get \
                 in: set one with `agent-boards serve password`"
            );
        }
        let (port, shared) = (self.port, Arc::clone(&self.shared));
        Ok(move || tunnel::start(port, Box::new(move |line| shared.log(line))))
    }

    /// Serves through this tunnel too, or no longer through one. A tunnel taken away stops in
    /// the background.
    pub fn set_tunnel(&mut self, tunnel: Option<Tunnel>) {
        *lock(&self.shared.public_host) = tunnel.as_ref().map(|t| t.host().to_owned());
        if let Some(old) = std::mem::replace(&mut self.tunnel, tunnel) {
            thread::spawn(move || drop(old));
        }
    }

    /// Serves until the listener fails.
    pub fn wait(mut self) {
        if let Some(listen) = self.listen.take() {
            let _ = listen.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        // The listener waits for a connection; one from here lets it see it is to stop.
        let ip = match self.bind {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            other => other,
        };
        let _ = TcpStream::connect_timeout(&SocketAddr::new(ip, self.port), Duration::from_secs(1));
        self.set_tunnel(None);
    }
}

pub fn serve(opts: Options, cfg: Serve) -> Result<()> {
    if !has_password() {
        for (on, flag) in [(cfg.tunnel, "--tunnel"), (cfg.send, "--send")] {
            if on {
                bail!(
                    "{flag} needs a password, so that a link that gets out isn't enough to get \
                     in: set one with `agent-boards serve password`"
                );
            }
        }
    }
    // Through a tunnel the network has no need of it.
    let bind_ip = cfg.bind.unwrap_or(if cfg.tunnel {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    });
    let fixed = match cfg.tunnel {
        true => tunnel::load_fixed()?,
        false => None,
    };
    let mut server = start(Start {
        bind: bind_ip,
        port: cfg.port,
        exact: fixed.is_some(),
        screen: cfg.screen,
        send: cfg.send,
        quiet: false,
        feed: Feed::Collect(opts, cfg.interval),
    })?;
    if cfg.tunnel {
        match &fixed {
            Some(f) => println!(
                "\nOpening your Cloudflare tunnel to https://{}…",
                f.hostname
            ),
            None => println!(
                "\nOpening a Cloudflare quick tunnel… (about 15 seconds: its address works only \
                 once Cloudflare has published it)"
            ),
        }
        let open = server.tunnel_opener()?;
        server.set_tunnel(Some(open()?));
    }
    let public = server.public();
    announce(&Announce {
        local: server.local(),
        public: public.as_deref(),
        fixed: server.tunnel_fixed(),
        bind: bind_ip,
        port: server.port(),
        qr: !cfg.no_qr,
        screen: cfg.screen,
        send: cfg.send,
        master: server.master(),
        password: server.password(),
    });
    if cfg.open {
        let _ = util::open_url(server.local());
    }
    server.wait();
    Ok(())
}

/// Listens on `port`, or the next few when it is taken; port 0 lets the OS choose.
fn bind(ip: IpAddr, port: u16) -> Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind(SocketAddr::new(ip, 0)).context("binding a port");
    }
    // Every interface can be bound while another server has the port on 127.0.0.1 only (and
    // the other way round); then this machine, and a tunnel, would reach that one. A port
    // something answers on is taken.
    let answers = |p: u16| {
        let at = match ip {
            IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            other => other,
        };
        TcpStream::connect_timeout(&SocketAddr::new(at, p), Duration::from_millis(300)).is_ok()
    };
    let mut last = None;
    for p in port..port.saturating_add(10) {
        if answers(p) {
            last = Some((
                p,
                std::io::Error::new(std::io::ErrorKind::AddrInUse, "in use on 127.0.0.1"),
            ));
            continue;
        }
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

/// Listens on `port` and no other: what your own tunnel sends to.
fn bind_exact(ip: IpAddr, port: u16) -> Result<TcpListener> {
    let at = match ip {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    let taken =
        TcpStream::connect_timeout(&SocketAddr::new(at, port), Duration::from_millis(300)).is_ok();
    let listener = match taken {
        true => Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "something answers there",
        )),
        false => TcpListener::bind(SocketAddr::new(ip, port)),
    };
    listener.with_context(|| {
        format!(
            "port {port} is taken (by the dashboard's web view, or another `agent-boards \
             serve`?), and your tunnel sends there"
        )
    })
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
    /// The tunnel's address, with a tunnel.
    public: Option<&'a str>,
    /// The tunnel is your own, at an address that stays the same.
    fixed: bool,
    bind: IpAddr,
    port: u16,
    qr: bool,
    screen: bool,
    send: bool,
    /// Who answers the page's requests to the master.
    master: Option<String>,
    password: bool,
}

fn announce(a: &Announce) {
    let what = if a.send { "" } else { ", read-only," };
    println!("\nagent-boards is serving the running agents{what} at:\n");
    let link = match a.public {
        Some(public) => {
            println!("  {public}   from anywhere, through Cloudflare");
            println!("  {}   this machine\n", a.local);
            public.to_owned()
        }
        None => {
            println!("  {}\n", a.local);
            a.local.to_owned()
        }
    };
    if a.qr {
        let scan = if a.public.is_some() {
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
        let what = match &a.master {
            Some(m) => {
                format!("answer its permission prompts, name agents and ask the master ({m})")
            }
            None => "answer its permission prompts and name agents".to_owned(),
        };
        let text = format!(
            "With --send, the page can type a prompt into an agent that waits for one, {what}. \
             Anyone signed in can, so it can make the agents run commands on this machine."
        );
        for line in util::wrap(&text, 92) {
            println!("{line}");
        }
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
    if a.public.is_some() {
        let address = if a.fixed {
            "It is your tunnel's address, the same each run."
        } else {
            "The address is new each run."
        };
        println!(
            "Anyone on the internet who has the address can reach the page; the password keeps \
             them out.\nCloudflare carries the traffic, so it can see it. {address}\nStop the \
             server with Ctrl-C; the tunnel goes with it.\n"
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
    // What a browser fetches on its own, without the token or the cookie: nothing secret.
    if !post && let Some(resp) = asset(path) {
        return resp;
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
        shared.log(format!(
            "web: refused {} {path} from {}",
            req.method,
            req.client()
        ));
        return if login {
            Resp::json(401, api::error("sign in first"))
        } else {
            Resp::text(401, "add ?t=<token> to the link (see the terminal)")
        };
    }
    match path {
        "/" | "/index.html" if !post => Resp::new(200, "text/html; charset=utf-8", PAGE.into()),
        "/agents.json" if !post => Resp::json(200, lock(&shared.latest).stream.clone()),
        "/api/state" if !post => {
            // A page that watches is told what changes here instead of by push; told so before
            // it gets the snapshot, so nothing slips between.
            if let (Some(push), Some(id)) = (&shared.push, query_value(&req.query, "watch")) {
                push.watched(id);
            }
            Resp::json(
                200,
                api::state(
                    shared.snapshot().as_deref(),
                    shared.caps(req),
                    shared.theme(),
                ),
            )
        }
        "/api/push" if post => push_on(req, shared),
        "/api/push" => push_key(req, shared),
        "/api/push/off" if post => push_off(req, shared),
        "/api/sprites" if !post => Resp::json(200, shared.sprites.clone()),
        "/api/master" if post => ask_master(req, shared),
        "/api/master" => master_chat(shared),
        "/api/master/new" if post => new_chat(req, shared),
        _ => {
            if let Some(rest) = path.strip_prefix("/api/agents/") {
                return agent(req, rest, shared);
            }
            if let Some(rest) = path.strip_prefix("/api/master/") {
                return master_job(req, rest, shared);
            }
            match post {
                true => Resp::text(405, "nothing to post here"),
                false => Resp::text(404, "not found"),
            }
        }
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
    let public = lock(&shared.public_host).clone();
    [req.header("host"), forwarded, public.as_deref()]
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
        shared.log(format!("web: a wrong password from {}", req.client()));
        return Resp::json(401, api::error("wrong password"));
    }
    drop(limiter);
    let id = match lock(&shared.sessions).open() {
        Ok(id) => id,
        Err(e) => return Resp::json(500, api::error(&e.to_string())),
    };
    shared.log(format!("web: signed in from {}", req.client()));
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

/// `/api/agents/<pid>` and its `/screen` and `/prompt`; `POST /api/agents/<pid>/send`,
/// `/answer` and `/name`.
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
        (false, "prompt") => read_prompt(shared, agent),
        (true, "answer") => answer_prompt(req, shared, agent),
        (true, "name") => rename(req, shared, agent),
        (true, _) => Resp::text(405, "nothing to post here"),
        _ => Resp::text(404, "not found"),
    }
}

/// What the page needs before it changes anything: `--send`, and the page itself asking.
fn may_change(req: &Request, shared: &Shared, what: &str) -> Option<Resp> {
    if !shared.send {
        return Some(Resp::json(
            403,
            api::error(&format!("{what} is off; start the server with --send")),
        ));
    }
    if !from_page(req, shared) {
        return Some(Resp::json(
            403,
            api::error("refused: it didn't come from the page"),
        ));
    }
    None
}

/// `/api/agents/<pid>/prompt`: the choices of the permission prompt or question the agent
/// shows, read off its screen, masked; `null` when it shows none.
fn read_prompt(shared: &Shared, agent: &Agent) -> Resp {
    if !shared.send {
        return Resp::json(
            403,
            api::error("answering is off; start the server with --send"),
        );
    }
    if agent.status != Status::Input {
        return Resp::json(200, api::prompt(None, None));
    }
    let shown = send::locate(agent.pid).and_then(|pane| {
        let screen = send::screen(&pane)?;
        Ok((pane, answer::read(&screen)))
    });
    match shown {
        Ok((pane, prompt)) => Resp::json(200, api::prompt(prompt.as_ref(), Some(&pane.describe()))),
        Err(e) => Resp::json(
            200,
            api::prompt_error(&format!("can't read its prompt: {e}")),
        ),
    }
}

/// `POST /api/agents/<pid>/answer` with `{"key": "1", "label": "Yes"}`: picks that choice in
/// the prompt the agent shows, when it still shows the one the page showed.
fn answer_prompt(req: &Request, shared: &Shared, agent: &Agent) -> Resp {
    #[derive(Deserialize)]
    struct Pick {
        key: String,
        /// The choice's label as the page showed it.
        label: Option<String>,
    }
    if let Some(no) = may_change(req, shared, "answering") {
        return no;
    }
    let Ok(Pick { key, label }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"key\": \"…\"}"));
    };
    let key = key.trim().to_owned();
    if key.is_empty() || key.chars().count() > 2 || !key.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Resp::json(400, api::error("a choice is a number or a letter"));
    }
    if agent.status != Status::Input {
        return Resp::json(
            409,
            api::error(&format!("{} isn't waiting on a prompt now", agent.name())),
        );
    }
    let _one = lock(&shared.typing);
    let pane = match send::locate(agent.pid) {
        Ok(pane) => pane,
        Err(e) => return Resp::json(502, api::error(&e.to_string())),
    };
    // The prompt may have changed since the page read it: only the same choice is picked.
    let now = send::screen(&pane).ok().and_then(|s| answer::read(&s));
    let same = now.as_ref().and_then(|p| {
        p.choices.iter().find(|c| {
            c.key.eq_ignore_ascii_case(&key)
                && label.as_deref().is_none_or(|l| util::redact(&c.label) == l)
        })
    });
    if same.is_none() {
        return Resp::json(
            409,
            api::error("its prompt changed since the page read it; look again"),
        );
    }
    match answer::pick(&pane, &key) {
        Ok(choice) => {
            shared.log(format!(
                "web: answered the prompt of {} · {} (pid {}) from {}",
                agent.kind.label(),
                agent.name(),
                agent.pid,
                req.client()
            ));
            Resp::json(200, api::answered(&choice.label, &pane.describe()))
        }
        Err(e) => Resp::json(502, api::error(&format!("{e:#}"))),
    }
}

/// `POST /api/agents/<pid>/name` with `{"name": "…"}`: names the agent, or takes its name away
/// when the name is empty.
fn rename(req: &Request, shared: &Shared, agent: &Agent) -> Resp {
    #[derive(Deserialize)]
    struct Name {
        name: String,
    }
    if let Some(no) = may_change(req, shared, "naming agents") {
        return no;
    }
    let Ok(Name { name }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"name\": \"…\"}"));
    };
    match names::set(agent.pid, agent.started_at.timestamp(), &name) {
        Ok(name) => {
            shared.relabel(agent.pid, name.clone());
            shared.log(format!(
                "web: {} {} · {} (pid {}) from {}",
                if name.is_some() {
                    "named"
                } else {
                    "took the name of"
                },
                agent.kind.label(),
                agent.project,
                agent.pid,
                req.client()
            ));
            Resp::json(200, api::named(name.as_deref()))
        }
        Err(e) => Resp::json(500, api::error(&format!("{e:#}"))),
    }
}

/// `POST /api/master` with `{"request": "…"}`: hands the request to the master, which answers
/// in the background (it can take minutes, longer than a tunnel waits for a response).
fn ask_master(req: &Request, shared: &Shared) -> Resp {
    #[derive(Deserialize)]
    struct Ask {
        request: String,
    }
    if let Some(no) = may_change(req, shared, "the master") {
        return no;
    }
    let Some(master) = shared.master.clone() else {
        return Resp::json(
            404,
            api::error("the master needs Claude Code (`claude`) or Codex (`codex`) installed"),
        );
    };
    let Ok(Ask { request }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"request\": \"…\"}"));
    };
    let request = request.trim().to_owned();
    if request.is_empty() {
        return Resp::json(400, api::error("ask something"));
    }
    let chars = request.chars().count();
    if chars > MAX_REQUEST {
        return Resp::json(
            413,
            api::error(&format!(
                "a request can be {MAX_REQUEST} characters at most"
            )),
        );
    }
    let agents = shared
        .snapshot()
        .map(|s| s.agents.clone())
        .unwrap_or_default();
    let mut jobs = lock(&shared.jobs);
    jobs.all
        .retain(|j| j.at.elapsed() < JOB_KEEP || matches!(*lock(&j.state), JobState::Thinking));
    if jobs
        .all
        .iter()
        .any(|j| matches!(*lock(&j.state), JobState::Thinking))
    {
        return Resp::json(
            409,
            api::error("the master is still on the last request; wait for its answer"),
        );
    }
    while jobs.all.len() >= JOBS {
        jobs.all.remove(0);
    }
    jobs.next += 1;
    let id = jobs.next;
    let state = Arc::new(Mutex::new(JobState::Thinking));
    {
        let (state, request) = (Arc::clone(&state), request.clone());
        // It carries on the chat the dashboard keeps too.
        let chat = master::Chat::load();
        thread::spawn(move || {
            let folders = crate::launch::folders(&agents);
            let done = match master.ask(&request, &chat.turns, &agents, &folders) {
                Ok(plan) => {
                    let turn = master::Chat::record(chat.id, &request, &plan)
                        .ok()
                        .and_then(|(turn, _)| turn);
                    JobState::Done(plan, turn)
                }
                Err(e) => JobState::Failed(format!("{e:#}")),
            };
            *lock(&state) = done;
        });
    }
    jobs.all.push(Job {
        id,
        request,
        at: Instant::now(),
        state,
        sent: None,
    });
    // What was asked stays out of the log, as prompts do.
    shared.log(format!(
        "web: asked the master ({chars} characters) from {}",
        req.client()
    ));
    Resp::json(200, api::job_started(id))
}

/// `/api/master`: the chat with the master so far, and the request it is on, if any.
fn master_chat(shared: &Shared) -> Resp {
    if !shared.send || shared.master.is_none() {
        return Resp::json(
            403,
            api::error("the master is off; start the server with --send"),
        );
    }
    let thinking = lock(&shared.jobs)
        .all
        .iter()
        .rev()
        .find(|j| matches!(*lock(&j.state), JobState::Thinking))
        .map(|j| j.id);
    Resp::json(200, api::chat(&master::Chat::load(), thinking))
}

/// `POST /api/master/new`: a new chat, in place of the one so far.
fn new_chat(req: &Request, shared: &Shared) -> Resp {
    if let Some(no) = may_change(req, shared, "the master") {
        return no;
    }
    if shared.master.is_none() {
        return Resp::json(
            404,
            api::error("the master needs Claude Code (`claude`) or Codex (`codex`) installed"),
        );
    }
    match master::Chat::start() {
        Ok(chat) => {
            shared.log(format!(
                "web: started a new chat with the master from {}",
                req.client()
            ));
            Resp::json(200, api::chat(&chat, None))
        }
        Err(e) => Resp::json(500, api::error(&format!("{e:#}"))),
    }
}

/// `/api/master/<id>`: the master's answer once it has one; `POST /api/master/<id>/send` with
/// `{"steps": [0, 2]}`: sends those of its prompts.
fn master_job(req: &Request, rest: &str, shared: &Shared) -> Resp {
    let (id, what) = rest.split_once('/').unwrap_or((rest, ""));
    let Ok(id) = id.parse::<u64>() else {
        return Resp::text(404, "not found");
    };
    if !shared.send {
        return Resp::json(
            403,
            api::error("the master is off; start the server with --send"),
        );
    }
    match (req.method == "POST", what) {
        (false, "") => {
            let jobs = lock(&shared.jobs);
            let Some(job) = jobs.all.iter().find(|j| j.id == id) else {
                return Resp::json(404, api::error("no such request; ask again"));
            };
            let state = lock(&job.state);
            let body = match &*state {
                JobState::Thinking => api::job(id, &job.request, job.at.elapsed(), None, None),
                JobState::Done(plan, turn) => api::job(
                    id,
                    &job.request,
                    job.at.elapsed(),
                    Some((Ok(plan), *turn)),
                    job.sent.as_deref(),
                ),
                JobState::Failed(e) => api::job(
                    id,
                    &job.request,
                    job.at.elapsed(),
                    Some((Err(e), None)),
                    None,
                ),
            };
            Resp::json(200, body)
        }
        (true, "send") => send_steps(req, shared, id),
        (true, _) => Resp::text(405, "nothing to post here"),
        _ => Resp::text(404, "not found"),
    }
}

/// Sends the chosen prompts of the master's answer, once.
fn send_steps(req: &Request, shared: &Shared, id: u64) -> Resp {
    #[derive(Deserialize)]
    struct Chosen {
        steps: Vec<usize>,
    }
    if let Some(no) = may_change(req, shared, "the master") {
        return no;
    }
    let Ok(Chosen { mut steps }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"steps\": [0, …]}"));
    };
    steps.sort_unstable();
    steps.dedup();
    if steps.is_empty() {
        return Resp::json(400, api::error("choose what to send"));
    }
    let (plan, turn) = {
        let mut jobs = lock(&shared.jobs);
        let Some(job) = jobs.all.iter_mut().find(|j| j.id == id) else {
            return Resp::json(404, api::error("no such request; ask again"));
        };
        if job.sent.is_some() {
            return Resp::json(409, api::error("these were sent already"));
        }
        let (plan, turn) = match &*lock(&job.state) {
            JobState::Done(plan, turn) => (plan.clone(), *turn),
            _ => return Resp::json(409, api::error("the master hasn't answered yet")),
        };
        if steps.iter().any(|&i| i >= plan.steps.len()) {
            return Resp::json(400, api::error("no such prompt in the answer"));
        }
        // Taken: a second click can't send them again.
        job.sent = Some(Vec::new());
        (plan, turn)
    };
    let agents = shared
        .snapshot()
        .map(|s| s.agents.clone())
        .unwrap_or_default();
    let results: Vec<api::Sent> = {
        let _one = lock(&shared.typing);
        let mut handoffs = lock(&shared.handoffs);
        steps
            .iter()
            .map(|&i| {
                let step = &plan.steps[i];
                match master::send(step, &agents, &mut handoffs) {
                    Ok(text) => api::Sent {
                        step: i,
                        ok: true,
                        text,
                    },
                    Err(e) => api::Sent {
                        step: i,
                        ok: false,
                        text: format!("{}: {e:#}", step.to.describe()),
                    },
                }
            })
            .collect()
    };
    let ok = results.iter().filter(|r| r.ok).count();
    shared.log(format!(
        "web: sent {ok} of the master's {} prompts from {}",
        results.len(),
        req.client()
    ));
    // The chat says what became of them.
    if let Some(turn) = turn {
        let done: Vec<(usize, master::Delivered)> = results
            .iter()
            .map(|r| {
                let done = master::Delivered {
                    ok: r.ok,
                    text: r.text.clone(),
                };
                (r.step, done)
            })
            .collect();
        if let Err(e) = master::Chat::delivered(turn, &done) {
            shared.log(format!("web: couldn't save the master's chat: {e:#}"));
        }
    }
    let body = api::sent_steps(&results);
    if let Some(job) = lock(&shared.jobs).all.iter_mut().find(|j| j.id == id) {
        job.sent = Some(results);
    }
    Resp::json(200, body)
}

/// What turning pushes on needs, from where the request came: a password, a fixed address, and
/// the page itself asking.
fn may_push<'a>(req: &Request, shared: &'a Shared) -> Result<&'a push::Push, Resp> {
    let Some(push) = shared.push.as_ref() else {
        return Err(Resp::json(
            403,
            api::error("pushes need a password: set one with `agent-boards serve password`"),
        ));
    };
    if shared.push_here(req) != "ok" {
        return Err(Resp::json(
            403,
            api::error(
                "pushes need an address that stays the same: your own domain's tunnel (see \
                 `agent-boards serve tunnel`), or this machine",
            ),
        ));
    }
    if !from_page(req, shared) {
        return Err(Resp::json(
            403,
            api::error("refused: it didn't come from the page"),
        ));
    }
    Ok(push)
}

/// `/api/push`: the server's key, for the browser to subscribe with.
fn push_key(req: &Request, shared: &Shared) -> Resp {
    let push = match may_push(req, shared) {
        Ok(push) => push,
        Err(no) => return no,
    };
    match push.key() {
        Ok(key) => Resp::json(200, serde_json::json!({ "key": key }).to_string()),
        Err(e) => Resp::json(500, api::error(&format!("{e:#}"))),
    }
}

/// `POST /api/push` with `{"subscription": …, "test": true}`: pushes to this device from now on;
/// with `test`, pushes it a first notice and says whether its push service took it.
fn push_on(req: &Request, shared: &Shared) -> Resp {
    #[derive(Deserialize)]
    struct On {
        subscription: push::Subscription,
        #[serde(default)]
        test: bool,
    }
    let push = match may_push(req, shared) {
        Ok(push) => push,
        Err(no) => return no,
    };
    let Ok(On { subscription, test }) = serde_json::from_slice(&req.body) else {
        return Resp::json(
            400,
            api::error("expected {\"subscription\": {\"endpoint\": …, \"keys\": …}}"),
        );
    };
    let (id, service, new) = match push.add(&subscription) {
        Ok(added) => added,
        Err(e) => return Resp::json(400, api::error(&format!("{e:#}"))),
    };
    if test && let Err(e) = push.test(&id) {
        let _ = push.remove(&subscription.endpoint);
        shared.log(format!(
            "web: couldn't turn pushes on for a device ({service}): {e:#}"
        ));
        return Resp::json(502, api::error(&format!("{e:#}")));
    }
    if new {
        shared.log(format!(
            "web: pushes on for a device ({service}) from {}",
            req.client()
        ));
    }
    Resp::json(200, serde_json::json!({ "id": id }).to_string())
}

/// `POST /api/push/off` with `{"endpoint": …}`: no more pushes to that device.
fn push_off(req: &Request, shared: &Shared) -> Resp {
    #[derive(Deserialize)]
    struct Off {
        endpoint: String,
    }
    let Some(push) = shared.push.as_ref() else {
        return Resp::json(404, api::error("pushes need a password"));
    };
    if !from_page(req, shared) {
        return Resp::json(403, api::error("refused: it didn't come from the page"));
    }
    let Ok(Off { endpoint }) = serde_json::from_slice(&req.body) else {
        return Resp::json(400, api::error("expected {\"endpoint\": \"…\"}"));
    };
    match push.remove(&endpoint) {
        Ok(Some(service)) => {
            shared.log(format!(
                "web: pushes off for a device ({service}) from {}",
                req.client()
            ));
            Resp::json(200, String::from("{\"ok\":true}"))
        }
        Ok(None) => Resp::json(200, String::from("{\"ok\":true}")),
        Err(e) => Resp::json(500, api::error(&format!("{e:#}"))),
    }
}

/// The service worker, the app's manifest and its icons: what a browser fetches by itself.
fn asset(path: &str) -> Option<Resp> {
    Some(match path {
        "/sw.js" => Resp::new(
            200,
            "text/javascript; charset=utf-8",
            SW.replace("__VERSION__", VERSION).into_bytes(),
        ),
        "/manifest.webmanifest" => Resp::new(
            200,
            "application/manifest+json",
            MANIFEST.as_bytes().to_vec(),
        ),
        "/icon-192.png" => Resp::new(200, "image/png", ICON_192.to_vec()),
        "/icon-512.png" => Resp::new(200, "image/png", ICON_512.to_vec()),
        "/apple-touch-icon.png" => Resp::new(200, "image/png", TOUCH_ICON.to_vec()),
        "/badge.png" => Resp::new(200, "image/png", BADGE.to_vec()),
        _ => return None,
    })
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
        return Resp::json(409, api::error(&format!("{} {why}", agent.name())));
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
    shared.log(format!(
        "web: sent a prompt of {chars} characters to {} · {} (pid {}) from {}",
        agent.kind.label(),
        agent.name(),
        agent.pid,
        req.client()
    ));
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
         script-src 'unsafe-inline'; connect-src 'self'; img-src 'self'; manifest-src 'self'; \
         worker-src 'self'; form-action 'self'; frame-ancestors 'none'\r\n\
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

/// The link as a QR code: its width in modules, and which are dark, row by row.
fn qr_modules(url: &str) -> Option<(usize, Vec<bool>)> {
    let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M).ok()?;
    let dark = code.to_colors().iter().map(|c| *c == Color::Dark).collect();
    Some((code.width(), dark))
}

/// The QR code as lines of half blocks, two rows of modules per line, with a light quiet zone
/// around it: `▀` for the upper half dark, `▄` the lower, `█` both. Drawn dark on light.
pub fn qr_rows(url: &str) -> Option<Vec<String>> {
    const QUIET: usize = 2;
    let (width, cells) = qr_modules(url)?;
    let dark = |x: usize, y: usize| -> bool {
        // Outside the code is the light quiet zone.
        let (x, y) = (x.wrapping_sub(QUIET), y.wrapping_sub(QUIET));
        x < width && y < width && cells[y * width + x]
    };
    let span = width + QUIET * 2;
    Some(
        (0..span)
            .step_by(2)
            .map(|row| {
                (0..span)
                    .map(|col| match (dark(col, row), dark(col, row + 1)) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    })
                    .collect()
            })
            .collect(),
    )
}

/// The link as a QR code in half-block characters, dark on a light quiet zone, so a phone
/// camera reads it from the terminal.
fn qr(url: &str) -> Option<String> {
    let black = "\x1b[38;2;0;0;0m";
    let white_bg = "\x1b[48;2;255;255;255m";
    let mut out = String::new();
    for row in qr_rows(url)? {
        out.push_str(white_bg);
        out.push_str(black);
        out.push_str(&row);
        out.push_str("\x1b[0m\n");
    }
    Some(out)
}

/// The page: one self-contained file with no outside resources, so it works on a phone over
/// the local network with nothing else to load.
const PAGE: &str = include_str!("web/page.html");
/// The sign-in form, shown instead of the page until the password is given.
const LOGIN: &str = include_str!("web/login.html");
/// The service worker, which shows the pushes; `__VERSION__` in it becomes this version, so
/// that browsers take the new one when agent-boards changes.
const SW: &str = include_str!("web/sw.js");
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The app's icons: the logo's pixel bot (page.html) in the default theme's accents, a cell to
/// 6 pixels (18 in the largest), within the middle 80% that a round mask keeps; and the badge
/// Android shows in its status bar, white on clear.
const ICON_192: &[u8] = include_bytes!("web/icon-192.png");
const ICON_512: &[u8] = include_bytes!("web/icon-512.png");
const TOUCH_ICON: &[u8] = include_bytes!("web/apple-touch-icon.png");
const BADGE: &[u8] = include_bytes!("web/badge.png");
/// What a phone needs to add the page to its Home Screen as an app (where iOS takes pushes).
const MANIFEST: &str = r##"{
  "name": "agent-boards",
  "short_name": "agent-boards",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "background_color": "#0b0d14",
  "theme_color": "#0b0d14",
  "icons": [
    {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any maskable"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any maskable"}
  ]
}
"##;
