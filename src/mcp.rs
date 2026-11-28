//! A small MCP client: starts a server over stdio and calls its tools, one JSON-RPC message
//! per line. Enough to read Jira through Atlassian's MCP server, by way of `mcp-remote`
//! (which signs in with OAuth in the browser and keeps the login itself), or through any
//! other stdio server.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::util;

/// Atlassian's remote MCP server.
pub const ATLASSIAN: &str = "https://mcp.atlassian.com/v2/mcp";
const PROTOCOL: &str = "2025-06-18";
/// For the server to start and answer `initialize`.
const START: Duration = Duration::from_secs(60);
/// For one request after that.
const CALL: Duration = Duration::from_secs(90);
/// Once the server has asked the user to sign in in the browser.
const SIGN_IN: Duration = Duration::from_secs(300);

/// Environment the server gets from ours; everything else (tokens of other tools included)
/// stays out unless `env` in the settings passes it on.
const PASS: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];
const PASS_PREFIXES: &[&str] = &[
    "npm_config_",
    "NPM_CONFIG_",
    "MCP_REMOTE_",
    "MISE_",
    "NVM_",
    "VOLTA_",
    "UV_",
];

/// How to start a server: `"mcp"` in `jira.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct Server {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Added to the server's environment; `${NAME}` stands for NAME from agent-boards' own.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl Server {
    /// Atlassian's server through `mcp-remote`, which needs Node.js.
    pub fn atlassian() -> Self {
        Server {
            command: "npx".into(),
            args: vec!["-y".into(), "mcp-remote".into(), ATLASSIAN.into()],
            env: HashMap::new(),
        }
    }

    pub fn describe(&self) -> String {
        util::redact(format!("{} {}", self.command, self.args.join(" ")).trim())
    }

    /// A short name for messages: the package or script a launcher runs (`mcp-remote` for
    /// `npx -y mcp-remote …`), else the program.
    pub fn name(&self) -> String {
        const LAUNCHERS: [&str; 9] = [
            "npx", "uvx", "bunx", "pnpx", "pipx", "node", "python", "python3", "deno",
        ];
        let file = |s: &str| s.rsplit('/').next().unwrap_or(s).to_owned();
        let program = file(&self.command);
        if LAUNCHERS.contains(&program.as_str())
            && let Some(arg) = self.args.iter().find(|a| !a.starts_with('-'))
        {
            return file(arg);
        }
        program
    }
}

/// The server asked the user to sign in in the browser, and that didn't finish in time.
#[derive(Debug)]
pub struct SignInTimeout;

impl std::fmt::Display for SignInTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the sign-in in the browser didn't finish")
    }
}

impl std::error::Error for SignInTimeout {}

/// While a server waits for the user to sign in: the address it gave ("" if none yet).
static SIGNING_IN: Mutex<Option<String>> = Mutex::new(None);

fn set_signing_in(url: Option<String>) {
    if let Ok(mut s) = SIGNING_IN.lock() {
        *s = url;
    }
}

/// `Some` while a server waits for the user to sign in in the browser, with the address it
/// asked them to open when it said ("" otherwise).
pub fn signing_in() -> Option<String> {
    SIGNING_IN.lock().ok().and_then(|s| s.clone())
}

pub struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    /// The server's last lines on stderr, for errors.
    log: Arc<Mutex<Vec<String>>>,
    sign_in: Arc<AtomicBool>,
    next: u64,
    name: String,
}

impl Client {
    /// Starts the server and goes through MCP's handshake.
    pub fn start(server: &Server) -> Result<Client> {
        let program = resolve(&server.command).ok_or_else(|| match server.command.as_str() {
            "npx" => anyhow!("`npx` not found: install Node.js 18 or later"),
            other => anyhow!("`{other}` not found"),
        })?;
        let mut child = Command::new(&program)
            .args(&server.args)
            .env_clear()
            .envs(environment(&program, &server.env))
            .current_dir(util::home())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group, so it can be ended with whatever it started.
            .process_group(0)
            .spawn()
            .with_context(|| format!("starting {}", server.describe()))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("no stdout")?;
        let stderr = child.stderr.take().context("no stderr")?;
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let sign_in = Arc::new(AtomicBool::new(false));
        {
            let (log, sign_in) = (log.clone(), sign_in.clone());
            thread::spawn(move || read_log(stderr, &log, &sign_in));
        }
        let mut client = Client {
            child,
            stdin,
            lines,
            log,
            sign_in,
            next: 0,
            name: server.name(),
        };
        let started = client.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "agent-boards", "version": env!("CARGO_PKG_VERSION")},
            }),
            START,
        );
        let signing = client.sign_in.swap(false, Ordering::Relaxed);
        set_signing_in(None);
        if let Err(e) = started {
            // Whatever went wrong during a sign-in, trying again would open another one.
            return Err(if signing && !e.is::<SignInTimeout>() {
                e.context(SignInTimeout)
            } else {
                e
            });
        }
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(client)
    }

    /// The names of the server's tools.
    pub fn tools(&mut self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = self.request("tools/list", params, CALL)?;
            names.extend(
                page.get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.get("name")?.as_str())
                    .map(str::to_owned),
            );
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(names)
    }

    /// Calls a tool and reads its answer as JSON.
    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value> {
        let r = self.request(
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
            CALL,
        )?;
        let texts: Vec<&str> = r
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|c| c.get("text")?.as_str())
            .collect();
        let joined = texts.join("\n");
        if r.get("isError").and_then(Value::as_bool) == Some(true) {
            bail!("{tool}: {}", util::one_line(&joined, 300));
        }
        // Servers are asked to put structured results in a text block as JSON too.
        let parsed = std::iter::once(joined.as_str())
            .chain(texts.iter().copied())
            .find_map(|t| serde_json::from_str::<Value>(t.trim()).ok())
            .or_else(|| r.get("structuredContent").filter(|s| !s.is_null()).cloned());
        parsed.ok_or_else(|| {
            anyhow!(
                "{tool} answered in text, not JSON: {}",
                util::one_line(&joined, 200)
            )
        })
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .context("the server's input is closed")?;
        // serde_json escapes newlines inside strings, so a message is always one line.
        writeln!(stdin, "{message}")
            .and_then(|_| stdin.flush())
            .map_err(|_| self.stopped())
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut deadline = Instant::now() + timeout;
        let mut extended = false;
        loop {
            if !extended && self.sign_in.load(Ordering::Relaxed) {
                extended = true;
                deadline = deadline.max(Instant::now() + SIGN_IN);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if extended {
                    return Err(anyhow!(SignInTimeout));
                }
                bail!(
                    "{} didn't answer {method} within {}s",
                    self.name,
                    timeout.as_secs()
                );
            }
            let line = match self
                .lines
                .recv_timeout(left.min(Duration::from_millis(250)))
            {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(self.stopped()),
            };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(asked) = msg.get("method").and_then(Value::as_str) {
                // A request from the server: answer pings, decline the rest (we offer no
                // sampling, roots or elicitation). Notifications need no answer.
                if let Some(rid) = msg.get("id") {
                    let reply = if asked == "ping" {
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": rid,
                               "error": {"code": -32601, "message": "not supported"}})
                    };
                    self.send(&reply)?;
                }
                continue;
            }
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                let text = err
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| err.to_string());
                bail!("{method}: {}", util::one_line(&text, 300));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// The error for a server that went away: its last word on stderr, if it left one.
    fn stopped(&mut self) -> anyhow::Error {
        thread::sleep(Duration::from_millis(200));
        let status = self.child.try_wait().ok().flatten();
        let log = self.log.lock().map(|l| l.clone()).unwrap_or_default();
        let said = log
            .iter()
            .rev()
            .find(|l| {
                let l = l.to_lowercase();
                l.contains("error") || l.contains("fail") || l.contains("denied")
            })
            .or(log.last());
        let how = match status {
            Some(s) if !s.success() => format!("{} stopped ({s})", self.name),
            _ => format!("{} stopped", self.name),
        };
        match said {
            Some(said) => anyhow!("{how}: {}", util::one_line(said, 240)),
            None => anyhow!("{how}"),
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        set_signing_in(None);
        // MCP's way to stop a stdio server: close its input, then signal it if it lingers.
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        // `npx` runs the server under a shell: end the whole group.
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status();
        thread::sleep(Duration::from_millis(300));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Keeps the server's last stderr lines and notices when it asks the user to sign in
/// (`mcp-remote` prints "Please authorize this client by visiting:" and the address).
fn read_log(stderr: impl std::io::Read, log: &Mutex<Vec<String>>, sign_in: &AtomicBool) {
    let mut address_next = false;
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        // mcp-remote starts its lines with `[pid] `.
        let text = match line.split_once("] ") {
            Some((pid, rest)) if pid.starts_with('[') => rest,
            _ => line.as_str(),
        }
        .trim();
        if text.to_lowercase().contains("authorize this client") {
            sign_in.store(true, Ordering::Relaxed);
            set_signing_in(Some(String::new()));
            address_next = true;
            continue;
        }
        if address_next && text.starts_with("https://") {
            set_signing_in(Some(text.to_owned()));
            address_next = false;
            continue;
        }
        if text.is_empty() {
            continue;
        }
        if let Ok(mut log) = log.lock() {
            log.push(util::redact(text));
            if log.len() > 30 {
                log.remove(0);
            }
        }
    }
}

/// What the server's environment is made of: a few variables of ours, `PATH` with the
/// program's folder first (`npx` is a script for the `node` next to it), and `env`.
fn environment(program: &Path, extra: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            PASS.contains(&k.as_str()) || PASS_PREFIXES.iter().any(|p| k.starts_with(p))
        })
        .collect();
    let mut path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(dir) = program.parent()
        && !path.iter().any(|p| p == dir)
    {
        path.insert(0, dir.to_path_buf());
    }
    if let Ok(joined) = std::env::join_paths(path) {
        env.push(("PATH".into(), joined.to_string_lossy().into_owned()));
    }
    env.extend(extra.iter().map(|(k, v)| (k.clone(), expand(v))));
    env
}

/// `${NAME}` → the value of NAME in our environment (empty when unset).
fn expand(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        let name = &rest[start + 2..start + 2 + len];
        out.push_str(&std::env::var(name).unwrap_or_default());
        rest = &rest[start + 3 + len..];
    }
    out.push_str(rest);
    out
}

/// The program to run: a path as given, else the first match on `PATH`, else in the usual
/// places for Node.js and Python tools (a dashboard started outside a shell has a short `PATH`).
fn resolve(command: &str) -> Option<PathBuf> {
    let home = util::home();
    if command.contains('/') {
        let path = match command.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(command),
        };
        return executable(&path).then_some(path);
    }
    let path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let usual = [
        home.join(".local/share/mise/shims"),
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".volta/bin"),
        home.join(".asdf/shims"),
        home.join(".nix-profile/bin"),
    ];
    path.into_iter()
        .chain(usual)
        .map(|dir| dir.join(command))
        .find(|p| executable(p))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
