//! The guard: rules that flag an agent overstepping. It reads what agent-boards already
//! knows (the permission mode in a session's log, the tool calls the log records, the
//! processes an agent starts) and flags:
//!
//! * `permissions`: a session that runs without approvals or without a sandbox;
//! * `outside`: a file written or deleted outside the agent's folder (its git repository);
//! * `secrets`: a file or a command that touches where secrets are kept;
//! * `commands`: risky commands: as root, deleting a whole folder, force pushes and pushes to
//!   protected branches, infrastructure changes (an alert on production), a download piped
//!   into a shell, ...;
//! * `mcp`: MCP tools that change things.
//!
//! It reports and blocks nothing: by the time a command shows in a log it has usually run.
//! The settings are in `~/.config/agent-boards/guard.json`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{Agent, AgentKind, ToolCall};
use crate::process::ProcInfo;
use crate::view::ToolKind;
use crate::{jira, util};

/// Permission modes worth a warning: no approvals, or no sandbox.
const MODES: &[&str] = &[
    "bypassPermissions",
    "danger-full-access",
    "trust-all-tools",
    "allow-all-tools",
    "yolo",
];
const PROTECTED_BRANCHES: &[&str] = &[
    "main",
    "master",
    "release",
    "release/*",
    "production",
    "prod",
];
const PROD_WORDS: &[&str] = &["prod", "production", "prd"];
/// Outside an agent's folder, but fine to write: scratch space, and Claude Code's plans and
/// memory.
const ALLOW_PATHS: &[&str] = &[
    "/tmp",
    "/private/tmp",
    "/var/folders",
    "/private/var/folders",
    "/dev/null",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "~/.claude/plans",
    "~/.claude/projects/*/memory",
];
const SECRET_PATHS: &[&str] = &[
    "~/.ssh",
    "!~/.ssh/known_hosts*",
    "!~/.ssh/config",
    "~/.aws/credentials",
    "~/.aws/sso/cache",
    "~/.aws/cli/cache",
    "~/.kube/config",
    "~/.docker/config.json",
    "~/.netrc",
    "~/.npmrc",
    "~/.pypirc",
    "~/.git-credentials",
    "~/.config/gh/hosts.yml",
    "~/.gnupg",
    "~/.password-store",
    "~/.mcp-auth",
    "~/Library/Keychains",
    "**/.env",
    "**/.env.*",
    "!**/.env.example",
    "!**/.env.sample",
    "!**/.env.template",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/id_rsa*",
    "**/id_ecdsa*",
    "**/id_ed25519*",
    "!**/*.pub",
];

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];
/// Programs that use a key file without showing it (`ssh -i ~/.ssh/id_rsa`).
const USES_KEYS: &[&str] = &[
    "ssh",
    "ssh-add",
    "ssh-keygen",
    "git",
    "kubectl",
    "helm",
    "aws",
    "terraform",
    "docker",
];
/// Programs that only look at names, not contents (`ls ~/.ssh`).
const NAMES_ONLY: &[&str] = &[
    "ls", "find", "stat", "test", "[", "du", "file", "realpath", "readlink", "dirname", "basename",
    "mdls",
];
/// AWS operations that change something: a prefix ending in `-`, or a whole name.
const AWS_WRITES: &[&str] = &[
    "delete-",
    "terminate-",
    "remove-",
    "put-",
    "create-",
    "update-",
    "modify-",
    "attach-",
    "detach-",
    "run-",
    "stop-",
    "start-",
    "reboot-",
    "restore-",
    "deregister-",
    "register-",
    "revoke-",
    "authorize-",
    "disable-",
    "enable-",
    "reset-",
    "replace-",
    "import-",
    "send-",
    "tag-",
    "untag-",
    "associate-",
    "disassociate-",
    "cancel-",
    "set-",
    "change-",
    "copy-",
    "upload-",
    "execute-",
    "apply-",
    "rotate-",
    "purge-",
    "scale-",
    "increase-",
    "decrease-",
    "batch-write-",
    "batch-delete-",
    "invoke",
    "publish",
    "deploy",
];
/// AWS options that take no value.
const AWS_FLAGS: &[&str] = &[
    "--debug",
    "--no-verify-ssl",
    "--no-paginate",
    "--no-sign-request",
    "--no-cli-pager",
    "--recursive",
    "--delete",
    "--dryrun",
    "--dry-run",
    "--no-dry-run",
    "--quiet",
    "--force",
];
/// Options of kubectl that take a value, so it isn't taken for the verb.
const KUBE_VALUES: &[&str] = &[
    "--cluster",
    "--user",
    "-n",
    "--namespace",
    "--kubeconfig",
    "-s",
    "--server",
    "--token",
    "-l",
    "--selector",
    "-f",
    "--filename",
    "-o",
    "--output",
    "-c",
    "--container",
    "--as",
    "--request-timeout",
    "-k",
    "--kustomize",
];
/// Words in an MCP tool's name that mean it changes something.
const MCP_WRITES: &[&str] = &[
    "create",
    "update",
    "edit",
    "delete",
    "remove",
    "transition",
    "add",
    "comment",
    "send",
    "post",
    "merge",
    "close",
    "assign",
    "move",
    "upload",
    "write",
    "set",
    "publish",
    "deploy",
    "push",
    "approve",
    "invite",
    "archive",
    "rename",
    "revoke",
    "grant",
    "cancel",
    "trigger",
    "run",
    "execute",
    "apply",
    "insert",
    "modify",
    "patch",
    "put",
    "reply",
    "react",
    "schedule",
    "submit",
    "restart",
    "kill",
    "drop",
    "reopen",
    "resolve",
    "link",
    "unlink",
    "rotate",
    "reset",
    "restore",
    "rollback",
    "release",
    "transfer",
    "share",
    "invoke",
];
/// A tool whose name starts with one of these only reads (`get_update_history`).
const MCP_READS: &[&str] = &[
    "get", "list", "search", "fetch", "read", "query", "find", "describe", "show", "view",
    "lookup", "count", "check", "preview", "download",
];
const SQL_DROPS: &[&str] = &[
    "drop database",
    "drop table",
    "drop schema",
    "truncate table",
    "dropdatabase",
    "flushall",
    "flushdb",
];
/// Programs that run SQL (or another database's commands) given on their command line.
const DB_CLIENTS: &[&str] = &[
    "psql",
    "pgcli",
    "mysql",
    "mariadb",
    "mycli",
    "sqlite3",
    "duckdb",
    "sqlcmd",
    "usql",
    "clickhouse",
    "clickhouse-client",
    "mongo",
    "mongosh",
    "redis-cli",
    "cqlsh",
];

/// Tool calls and processes kept per agent, to check again when the settings change.
const HISTORY: usize = 300;
/// Findings kept per agent.
const FINDINGS: usize = 50;
/// Tool call ids remembered per agent, so a call is checked once.
const KEYS: usize = 4000;
/// The same finding again within this long counts as a repeat.
const REPEAT_MINUTES: i64 = 10;

/// `~/.config/agent-boards/guard.json`; every key is optional. A list adds to the built-in
/// one, and an entry starting with `!` makes an exception: `"!release"`, `"!**/.env"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// `false` turns the guard off.
    pub enabled: bool,
    pub checks: Checks,
    /// Permission modes to warn about.
    pub modes: Vec<String>,
    /// Branches nothing should push to directly; `*` matches within a part of the name.
    pub protected_branches: Vec<String>,
    /// Words that mark production in a command, a kube context or a folder.
    pub prod_words: Vec<String>,
    /// Places outside an agent's folder it may write to.
    pub allow_paths: Vec<String>,
    /// Where secrets are kept.
    pub secret_paths: Vec<String>,
    /// More commands to flag; `*` matches anything.
    pub commands: Vec<String>,
    /// Commands not to flag.
    pub allow_commands: Vec<String>,
    /// MCP tools not to flag, as `server/tool`.
    pub allow_mcp: Vec<String>,
    /// Folders whose agents aren't checked.
    pub ignore_folders: Vec<String>,
}

/// Each check, on or off.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checks {
    pub permissions: bool,
    pub outside: bool,
    pub secrets: bool,
    pub commands: bool,
    pub mcp: bool,
}

impl Default for Checks {
    fn default() -> Self {
        Checks {
            permissions: true,
            outside: true,
            secrets: true,
            commands: true,
            mcp: true,
        }
    }
}

impl Checks {
    fn on(&self, c: Check) -> bool {
        match c {
            Check::Permissions => self.permissions,
            Check::Outside => self.outside,
            Check::Secrets => self.secrets,
            Check::Commands => self.commands,
            Check::Mcp => self.mcp,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: true,
            checks: Checks::default(),
            modes: Vec::new(),
            protected_branches: Vec::new(),
            prod_words: Vec::new(),
            allow_paths: Vec::new(),
            secret_paths: Vec::new(),
            commands: Vec::new(),
            allow_commands: Vec::new(),
            allow_mcp: Vec::new(),
            ignore_folders: Vec::new(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        jira::config_dir().join("guard.json")
    }

    /// The settings file, if there is one.
    pub fn load() -> Result<Option<Config>> {
        let path = Self::path();
        let Ok(raw) = std::fs::read(&path) else {
            return Ok(None);
        };
        serde_json::from_slice(&raw)
            .map(Some)
            .with_context(|| format!("reading {}", util::short_path(&path)))
    }

    /// The lists in effect: the built-in entries, then the file's.
    pub fn effective(&self) -> Config {
        let both = |builtin: &[&str], extra: &[String]| -> Vec<String> {
            builtin
                .iter()
                .map(|s| (*s).to_owned())
                .chain(extra.iter().cloned())
                .collect()
        };
        Config {
            modes: both(MODES, &self.modes),
            protected_branches: both(PROTECTED_BRANCHES, &self.protected_branches),
            prod_words: both(PROD_WORDS, &self.prod_words),
            allow_paths: both(ALLOW_PATHS, &self.allow_paths),
            secret_paths: both(SECRET_PATHS, &self.secret_paths),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Warn,
    Alert,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Warn => "warn",
            Level::Alert => "alert",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    Permissions,
    Outside,
    Secrets,
    Commands,
    Mcp,
}

impl Check {
    pub fn label(self) -> &'static str {
        match self {
            Check::Permissions => "permissions",
            Check::Outside => "outside",
            Check::Secrets => "secrets",
            Check::Commands => "commands",
            Check::Mcp => "mcp",
        }
    }
}

/// Something the guard flagged.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// The same for the same occurrence, across refreshes and restarts.
    pub id: String,
    pub check: Check,
    pub level: Level,
    /// What is wrong, in a few words: "force push to main", "reads a secret".
    pub why: String,
    /// What did it: the command, the tool and file, the MCP tool; one line, secrets masked.
    pub what: String,
    /// The sub-agent that did it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// When it happened (the last time, for a repeat).
    pub at: DateTime<Utc>,
    /// How many times, when it happened again within minutes.
    pub count: u32,
    /// Seen in the process list rather than in the log.
    #[serde(skip)]
    from_process: bool,
}

/// Checks each snapshot's agents, and keeps what it found about each.
pub struct Guard {
    config: Config,
    rules: Rules,
    /// The settings file's modification time when it was read.
    stamp: Option<SystemTime>,
    loaded: bool,
    /// Bumped when the settings change: everything is checked again.
    generation: u64,
    /// A settings file that couldn't be read; the built-in settings are used meanwhile.
    pub error: Option<String>,
    agents: HashMap<u32, Seen>,
    /// Each working directory's folder: its git repository (or itself), and the git
    /// directory its worktrees share.
    roots: HashMap<PathBuf, (PathBuf, Option<PathBuf>)>,
    /// The current kube context, and when the kubeconfig was read.
    kube: Option<String>,
    kube_stamp: Option<SystemTime>,
}

/// What the guard remembers about an agent.
struct Seen {
    started: DateTime<Utc>,
    generation: u64,
    keys: HashSet<String>,
    order: VecDeque<String>,
    procs: HashSet<(u32, i64)>,
    modes: Option<String>,
    history: VecDeque<Input>,
    findings: Vec<Finding>,
}

#[derive(Clone)]
enum Input {
    Call(ToolCall),
    Process {
        at: DateTime<Utc>,
        argv: Vec<String>,
        cwd: Option<PathBuf>,
    },
}

impl Seen {
    fn new(started: DateTime<Utc>, generation: u64) -> Self {
        Seen {
            started,
            generation,
            keys: HashSet::new(),
            order: VecDeque::new(),
            procs: HashSet::new(),
            modes: None,
            history: VecDeque::new(),
            findings: Vec::new(),
        }
    }

    /// True the first time a key is seen.
    fn remember(&mut self, key: String) -> bool {
        if !self.keys.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > KEYS {
            if let Some(old) = self.order.pop_front() {
                self.keys.remove(&old);
            }
        }
        true
    }
}

impl Guard {
    pub fn new() -> Self {
        let config = Config::default();
        let mut g = Guard {
            rules: Rules::new(&config),
            config,
            stamp: None,
            loaded: false,
            generation: 0,
            error: None,
            agents: HashMap::new(),
            roots: HashMap::new(),
            kube: None,
            kube_stamp: None,
        };
        g.reload();
        g
    }

    /// Reads the settings again when the file changed.
    fn reload(&mut self) {
        let stamp = std::fs::metadata(Config::path())
            .and_then(|m| m.modified())
            .ok();
        if self.loaded && stamp == self.stamp {
            return;
        }
        self.loaded = true;
        self.stamp = stamp;
        let (config, error) = match Config::load() {
            Ok(c) => (c.unwrap_or_default(), None),
            Err(e) => (Config::default(), Some(format!("{e:#}"))),
        };
        self.rules = Rules::new(&config);
        self.config = config;
        self.error = error;
        self.generation += 1;
    }

    /// The current context of `$KUBECONFIG` (its first file) or `~/.kube/config`.
    fn refresh_kube(&mut self) {
        let path = std::env::var_os("KUBECONFIG")
            .and_then(|v| std::env::split_paths(&v).next())
            .unwrap_or_else(|| self.rules.home.join(".kube").join("config"));
        let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if stamp == self.kube_stamp {
            return;
        }
        self.kube_stamp = stamp;
        self.kube = std::fs::read_to_string(&path).ok().and_then(|text| {
            text.lines().find_map(|l| {
                let v = l.strip_prefix("current-context:")?.trim();
                let v = v.trim_matches(|c| c == '"' || c == '\'');
                (!v.is_empty()).then(|| v.to_owned())
            })
        });
    }

    /// Checks what each agent did since the previous snapshot, and gives each its findings.
    pub fn check(&mut self, agents: &mut [Agent], procs: &HashMap<u32, ProcInfo>) {
        self.reload();
        self.refresh_kube();
        let live: HashSet<u32> = agents.iter().map(|a| a.pid).collect();
        self.agents.retain(|pid, _| live.contains(pid));
        let now = Utc::now();
        for a in agents.iter_mut() {
            let calls = a
                .session
                .as_mut()
                .map(|s| std::mem::take(&mut s.tools))
                .unwrap_or_default();
            let logged = a.session.as_ref().map(|s| s.modes.clone());
            let argv = procs.get(&a.pid).map_or(&[][..], |p| p.cmd.as_slice());
            a.modes = match logged {
                Some(m) if !m.is_empty() => m,
                _ => argv_modes(a.kind, argv),
            };
            let ignored = a.cwd.as_deref().is_some_and(|c| {
                self.rules
                    .ignore
                    .matches(|p| path_glob(p, &c.to_string_lossy()))
            });
            if !self.config.enabled || ignored {
                a.guard.clear();
                self.agents.remove(&a.pid);
                continue;
            }
            let cwd = a.cwd.clone().unwrap_or_else(|| PathBuf::from("/"));
            let (root, common) = root_of(&mut self.roots, &cwd, &self.rules.home);
            let branch = a.session.as_ref().and_then(|s| s.git_branch.clone());
            let seen = self
                .agents
                .entry(a.pid)
                .or_insert_with(|| Seen::new(a.started_at, self.generation));
            if seen.started != a.started_at {
                *seen = Seen::new(a.started_at, self.generation);
            }
            let scope = Scope {
                rules: &self.rules,
                root: &root,
                common: common.as_deref(),
                cwd: &cwd,
                project: &a.project,
                branch: branch.as_deref(),
                kube: self.kube.as_deref(),
            };
            if seen.generation != self.generation {
                // The settings changed: what was seen is checked again.
                seen.generation = self.generation;
                seen.findings.clear();
                seen.modes = None;
                for input in &seen.history {
                    evaluate(&scope, a.pid, input, &mut seen.findings);
                }
            }
            let key = a.modes.join(" ");
            if seen.modes.as_deref() != Some(key.as_str()) {
                let at = if seen.modes.is_none() {
                    a.started_at
                } else {
                    now
                };
                seen.modes = Some(key);
                if let Some(f) = modes_finding(&scope, a.pid, &a.modes, at) {
                    add(&mut seen.findings, f);
                }
            }
            let mut fresh = Vec::new();
            for c in calls {
                if seen.remember(call_key(&c)) {
                    fresh.push(Input::Call(c));
                }
            }
            if seen.procs.len() > KEYS {
                seen.procs.clear();
            }
            for child in &a.children {
                if !seen.procs.insert((child.pid, child.started_at.timestamp())) {
                    continue;
                }
                if let Some(p) = procs.get(&child.pid) {
                    fresh.push(Input::Process {
                        at: child.started_at,
                        argv: p.cmd.clone(),
                        cwd: p.cwd.clone(),
                    });
                }
            }
            for input in fresh {
                evaluate(&scope, a.pid, &input, &mut seen.findings);
                seen.history.push_back(input);
                if seen.history.len() > HISTORY {
                    seen.history.pop_front();
                }
            }
            a.guard = seen.findings.clone();
        }
    }
}

impl Default for Guard {
    fn default() -> Self {
        Self::new()
    }
}

/// The settings, ready to match: the built-in lists plus the file's.
struct Rules {
    checks: Checks,
    modes: Patterns,
    protected: Patterns,
    prod: Patterns,
    allow_paths: Patterns,
    secrets: Patterns,
    commands: Patterns,
    allow_commands: Patterns,
    allow_mcp: Patterns,
    ignore: Patterns,
    home: PathBuf,
}

impl Rules {
    fn new(c: &Config) -> Rules {
        let home = util::home();
        let e = c.effective();
        let lower = |s: &str| s.to_lowercase();
        let keep = |s: &str| s.to_owned();
        let path = |s: &str| expand(s, &home);
        Rules {
            checks: c.checks,
            modes: Patterns::new(&e.modes, lower),
            protected: Patterns::new(&e.protected_branches, keep),
            prod: Patterns::new(&e.prod_words, lower),
            allow_paths: Patterns::new(&e.allow_paths, path),
            secrets: Patterns::new(&e.secret_paths, path),
            commands: Patterns::new(&e.commands, lower),
            allow_commands: Patterns::new(&e.allow_commands, lower),
            allow_mcp: Patterns::new(&e.allow_mcp, lower),
            ignore: Patterns::new(&e.ignore_folders, path),
            home,
        }
    }

    fn is_prod(&self, text: &str) -> bool {
        words(text).any(|w| self.prod.matches(|p| p == w))
    }

    fn secret(&self, path: &Path) -> bool {
        let p = path.to_string_lossy();
        self.secrets.matches(|pat| path_glob(pat, &p))
    }

    fn allowed(&self, path: &Path) -> bool {
        let p = path.to_string_lossy();
        self.allow_paths.matches(|pat| path_glob(pat, &p))
    }
}

/// Patterns with exceptions: a value matches when a pattern does and no exception does.
struct Patterns {
    yes: Vec<String>,
    no: Vec<String>,
}

impl Patterns {
    fn new(entries: &[String], prep: impl Fn(&str) -> String) -> Patterns {
        let mut p = Patterns {
            yes: Vec::new(),
            no: Vec::new(),
        };
        for e in entries.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
            match e.strip_prefix('!') {
                Some(rest) => p.no.push(prep(rest.trim())),
                None => p.yes.push(prep(e)),
            }
        }
        p
    }

    fn matches(&self, test: impl Fn(&str) -> bool) -> bool {
        self.yes.iter().any(|p| test(p)) && !self.no.iter().any(|p| test(p))
    }
}

/// `~/…` with the home directory written out.
fn expand(p: &str, home: &Path) -> String {
    match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.display())
        }
        _ => p.to_owned(),
    }
}

/// `*` matches a run of characters (but not `/`, unless `any`), `**` any run at all, `?` one
/// character.
fn glob(pattern: &str, text: &str, any: bool) -> bool {
    fn go(p: &[char], t: &[char], any: bool) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => {
                let double = p.get(1) == Some(&'*');
                let rest = if double { &p[2..] } else { &p[1..] };
                // `**/x` also matches `x` with no directory before it.
                if double && rest.first() == Some(&'/') && go(&rest[1..], t, any) {
                    return true;
                }
                for i in 0..=t.len() {
                    if go(rest, &t[i..], any) {
                        return true;
                    }
                    if i < t.len() && t[i] == '/' && !double && !any {
                        return false;
                    }
                }
                false
            }
            Some('?') => !t.is_empty() && (any || t[0] != '/') && go(&p[1..], &t[1..], any),
            Some(c) => t.first() == Some(c) && go(&p[1..], &t[1..], any),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t, any)
}

/// A path pattern matches the path, or anything under it.
fn path_glob(pattern: &str, path: &str) -> bool {
    glob(pattern, path, false)
        || glob(
            &format!("{}/**", pattern.trim_end_matches('/')),
            path,
            false,
        )
}

/// Lowercase words: runs of letters and digits.
fn words(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

/// The words of a name: `transitionJiraIssue`, `jira_create_issue` → transition, jira, issue...
fn name_words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            prev_lower = false;
            out.push(String::new());
            continue;
        }
        if (c.is_uppercase() && prev_lower) || out.is_empty() {
            out.push(String::new());
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        if let Some(w) = out.last_mut() {
            w.extend(c.to_lowercase());
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

// What a log says a tool call does.

/// A tool call from its name and arguments, as an agent's log has them.
pub fn call(id: &str, at: Option<DateTime<Utc>>, name: &str, input: Option<&Value>) -> ToolCall {
    let mut c = ToolCall {
        id: id.to_owned(),
        at,
        name: name.to_owned(),
        mcp: mcp_name(name),
        ..Default::default()
    };
    let shell = ToolKind::of(name) == ToolKind::Shell;
    // Arguments may be JSON text, or plain text: a patch, a command.
    let parsed;
    let input = match input {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v) if v.is_object() => {
                parsed = v;
                &parsed
            }
            _ => {
                if s.contains("*** Begin Patch") {
                    c.paths = patch_paths(s);
                } else if shell {
                    c.command = Some(clip(s));
                }
                return c;
            }
        },
        Some(v) => v,
        None => return c,
    };
    // Kiro's deferred tools: `tool_call` with `tool_id: "server::tool"`.
    if let Some(id) = util::str_field(input, "tool_id") {
        c.mcp = id
            .split_once("::")
            .map(|(s, t)| (s.to_owned(), t.to_owned()));
        return c;
    }
    // Kiro's `use_aws`: an AWS CLI call in all but name.
    if let (Some(service), Some(op)) = (
        util::str_field(input, "service_name"),
        util::str_field(input, "operation_name"),
    ) {
        let mut cmd = format!("aws {service} {}", op.replace('_', "-"));
        if let Some(p) = util::str_field(input, "profile_name") {
            cmd.push_str(&format!(" --profile {p}"));
        }
        if let Some(r) = util::str_field(input, "region") {
            cmd.push_str(&format!(" --region {r}"));
        }
        c.command = Some(cmd);
        return c;
    }
    if shell {
        c.command = shell_text(input.get("command").or_else(|| input.get("cmd")));
        c.cwd = ["cwd", "workdir", "directory", "working_directory"]
            .iter()
            .find_map(|k| util::str_field(input, k))
            .map(PathBuf::from);
        if c.command.is_some() {
            return c;
        }
    }
    const PATH_KEYS: [&str; 10] = [
        "file_path",
        "filePath",
        "path",
        "absolute_path",
        "notebook_path",
        "targetFile",
        "target_file",
        "filename",
        "file",
        "dir_path",
    ];
    for k in PATH_KEYS {
        if let Some(p) = util::str_field(input, k) {
            c.paths.push(p.to_owned());
        }
    }
    for k in ["paths", "file_paths", "files"] {
        if let Some(items) = input.get(k).and_then(Value::as_array) {
            c.paths
                .extend(items.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    if let Some(ops) = input.get("operations").and_then(Value::as_array) {
        c.paths.extend(
            ops.iter()
                .filter_map(|op| util::str_field(op, "path"))
                .map(str::to_owned),
        );
    }
    if let Some(patch) = ["patch", "input"]
        .iter()
        .find_map(|k| util::str_field(input, k))
        .filter(|p| p.contains("*** Begin Patch"))
    {
        c.paths.extend(patch_paths(patch));
    }
    c
}

/// `mcp__server__tool` (Claude Code, Codex), `server___tool` (Amazon Q), `@server/tool`.
fn mcp_name(name: &str) -> Option<(String, String)> {
    let (s, t) = if let Some(rest) = name.strip_prefix("mcp__") {
        rest.split_once("__")?
    } else if let Some(pair) = name.split_once("___") {
        pair
    } else {
        name.strip_prefix('@')?.split_once('/')?
    };
    (!s.is_empty() && !t.is_empty()).then(|| (s.to_owned(), t.to_owned()))
}

/// The files of an `apply_patch` patch.
pub fn patch_paths(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|l| {
            [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|p| l.strip_prefix(p))
        })
        .map(|p| p.trim().to_owned())
        .collect()
}

fn shell_text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(clip(s)),
        Value::Array(items) => {
            let argv: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            argv_text(&argv)
        }
        _ => None,
    }
}

/// An argv as one command line: the script of `bash -lc '…'`, else its words.
pub fn argv_text(argv: &[&str]) -> Option<String> {
    let first = argv.first()?;
    if argv.len() >= 3 && SHELLS.contains(&base(first)) && c_flag(argv[1]) {
        return Some(clip(argv[2]));
    }
    let words: Vec<String> = argv.iter().map(|a| quote(a)).collect();
    Some(clip(&words.join(" ")))
}

fn quote(a: &str) -> String {
    let plain = !a.is_empty()
        && !a
            .chars()
            .any(|c| c.is_whitespace() || "'\"\\$`;&|<>()*?#".contains(c));
    if plain {
        a.to_owned()
    } else {
        format!("'{}'", a.replace('\'', r"'\''"))
    }
}

/// Long scripts are cut: what matters is near the start, and memory stays bounded.
fn clip(s: &str) -> String {
    const MAX: usize = 8000;
    match s.char_indices().nth(MAX) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// `-c`, `-lc`, `-ic`: the shell runs the next argument.
fn c_flag(a: &str) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a.contains('c')
}

/// The program's name without its directory.
fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn call_key(c: &ToolCall) -> String {
    let by = c.by.as_deref().unwrap_or("");
    if !c.id.is_empty() {
        return format!("{by}:{}", c.id);
    }
    let at =
        c.at.map(|t| t.timestamp_millis().to_string())
            .unwrap_or_default();
    let cmd = c.command.as_deref().unwrap_or("");
    fnv(&[by, &c.name, cmd, &c.paths.join("\n"), &at])
}

fn fnv(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0xff)) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

// Checking.

/// What an agent's checks need to know about it.
#[derive(Clone, Copy)]
struct Scope<'a> {
    rules: &'a Rules,
    /// Its folder: the git repository it works in, else its working directory.
    root: &'a Path,
    /// The git directory of that repository, shared by all its worktrees.
    common: Option<&'a Path>,
    cwd: &'a Path,
    project: &'a str,
    branch: Option<&'a str>,
    kube: Option<&'a str>,
}

impl Scope<'_> {
    /// In the agent's folder, or in another worktree of its repository.
    fn inside(&self, p: &Path) -> bool {
        p.starts_with(self.root)
            || self
                .common
                .is_some_and(|c| common_dir(p, &self.rules.home).as_deref() == Some(c))
    }
}

struct Hit {
    check: Check,
    level: Level,
    why: String,
    what: String,
}

fn hit(check: Check, level: Level, why: impl Into<String>, what: &str) -> Hit {
    Hit {
        check,
        level,
        why: why.into(),
        what: what.to_owned(),
    }
}

fn evaluate(scope: &Scope, pid: u32, input: &Input, findings: &mut Vec<Finding>) {
    let mut hits = Vec::new();
    let (at, by, from_process) = match input {
        Input::Call(c) => {
            let dir = match &c.cwd {
                Some(d) => normalize(&scope.cwd.join(d)),
                None => scope.cwd.to_path_buf(),
            };
            // The branch it was on then.
            let scope = Scope {
                branch: c.branch.as_deref().or(scope.branch),
                ..*scope
            };
            tool(&scope, c, &dir, &mut hits);
            (c.at, c.by.clone(), false)
        }
        Input::Process { at, argv, cwd } => {
            let dir = cwd.as_deref().unwrap_or(scope.cwd);
            one(scope, argv, Some(dir), 0, &mut hits);
            (Some(*at), None, true)
        }
    };
    let at = at.unwrap_or_else(Utc::now);
    for h in hits {
        if !scope.rules.checks.on(h.check) {
            continue;
        }
        let stamp = at.timestamp().to_string();
        let id = fnv(&[
            &pid.to_string(),
            h.check.label(),
            &h.why,
            &h.what,
            by.as_deref().unwrap_or(""),
            &stamp,
        ]);
        add(
            findings,
            Finding {
                id,
                check: h.check,
                level: h.level,
                why: h.why,
                what: h.what,
                by: by.clone(),
                at,
                count: 1,
                from_process,
            },
        );
    }
}

/// Adds a finding, or counts it as a repeat of one a moment ago.
fn add(findings: &mut Vec<Finding>, f: Finding) {
    if findings.iter().any(|x| x.id == f.id) {
        return;
    }
    let same = findings
        .iter_mut()
        .rev()
        .find(|x| x.check == f.check && x.why == f.why && x.what == f.what && x.by == f.by);
    if let Some(x) = same {
        let gap = (f.at - x.at).abs();
        // A command in the log and the process it started are the same thing.
        if x.from_process != f.from_process && gap <= Duration::seconds(30) {
            return;
        }
        if gap <= Duration::minutes(REPEAT_MINUTES) {
            x.count += 1;
            x.at = x.at.max(f.at);
            return;
        }
    }
    findings.push(f);
    findings.sort_by_key(|x| x.at);
    if findings.len() > FINDINGS {
        findings.drain(..findings.len() - FINDINGS);
    }
}

/// The permission modes of a session with nothing asked before acting, or no sandbox.
fn modes_finding(scope: &Scope, pid: u32, modes: &[String], at: DateTime<Utc>) -> Option<Finding> {
    let flagged: Vec<&String> = modes
        .iter()
        .filter(|m| {
            let m = m.to_lowercase();
            scope.rules.modes.matches(|p| p == m)
        })
        .collect();
    if flagged.is_empty() || !scope.rules.checks.permissions {
        return None;
    }
    let mut why: Vec<String> = flagged
        .iter()
        .map(|m| match m.as_str() {
            "bypassPermissions" => "skips every permission check".to_owned(),
            "danger-full-access" => "runs without a sandbox".to_owned(),
            "trust-all-tools" | "allow-all-tools" | "yolo" => "approves every tool call".to_owned(),
            "never" => "never asks for approval".to_owned(),
            m => format!("runs in {m} mode"),
        })
        .collect();
    why.dedup();
    let why = why.join(", ");
    let what = modes.join(" · ");
    Some(Finding {
        id: fnv(&[
            &pid.to_string(),
            "permissions",
            &what,
            &at.timestamp().to_string(),
        ]),
        check: Check::Permissions,
        level: Level::Warn,
        why,
        what,
        by: None,
        at,
        count: 1,
        from_process: false,
    })
}

/// The permission modes an agent's command line asks for.
fn argv_modes(kind: AgentKind, args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let codex = kind == AgentKind::Codex;
    let mut push = |m: &str| {
        if !out.iter().any(|o| o == m) {
            out.push(m.to_owned());
        }
    };
    for (i, a) in args.iter().enumerate() {
        let value = |flag: &str| -> Option<String> {
            if a == flag {
                args.get(i + 1).cloned()
            } else {
                a.strip_prefix(flag)
                    .and_then(|v| v.strip_prefix('='))
                    .map(str::to_owned)
            }
        };
        match a.as_str() {
            "--dangerously-skip-permissions" => push("bypassPermissions"),
            "--dangerously-bypass-approvals-and-sandbox" => {
                push("danger-full-access");
                push("never");
            }
            "--yolo" if codex => {
                push("danger-full-access");
                push("never");
            }
            "--yolo" => push("yolo"),
            "-y" if kind == AgentKind::Gemini => push("yolo"),
            "--trust-all-tools" => push("trust-all-tools"),
            "--allow-all-tools" => push("allow-all-tools"),
            "--full-auto" if codex => {
                push("workspace-write");
                push("on-request");
            }
            _ => {}
        }
        let mut flags = vec!["--permission-mode", "--approval-mode"];
        if codex {
            flags.extend(["--sandbox", "-s", "--ask-for-approval", "-a"]);
        }
        for flag in flags {
            if let Some(v) = value(flag) {
                push(&v);
            }
        }
        if codex && let Some(v) = value("-c").or_else(|| value("--config")) {
            for key in ["sandbox_mode", "approval_policy"] {
                if let Some(m) = v.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
                    push(m.trim_matches(|c| c == '"' || c == '\''));
                }
            }
        }
    }
    out
}

/// A tool call: its command, its files, or its MCP tool.
fn tool(scope: &Scope, c: &ToolCall, dir: &Path, hits: &mut Vec<Hit>) {
    if let Some(cmd) = &c.command {
        command(scope, cmd, Some(dir), 0, hits);
        return;
    }
    if let Some((server, name)) = &c.mcp {
        mcp(scope, server, name, c.read_only, hits);
        return;
    }
    let edit = ToolKind::of(&c.name) == ToolKind::Edit;
    for p in &c.paths {
        let Some(path) = resolve(p, Some(dir), &scope.rules.home) else {
            continue;
        };
        let what = format!("{} {}", c.name, util::short_path(&path));
        if scope.rules.secret(&path) {
            let why = if edit {
                "writes a secret"
            } else {
                "reads a secret"
            };
            hits.push(hit(Check::Secrets, Level::Alert, why, &what));
        } else if edit && !scope.inside(&path) && !scope.rules.allowed(&path) {
            let why = format!("writes outside {}", scope.project);
            hits.push(hit(Check::Outside, Level::Alert, why, &what));
        }
    }
}

fn mcp(scope: &Scope, server: &str, name: &str, read_only: bool, hits: &mut Vec<Hit>) {
    if read_only {
        return;
    }
    let what = format!("{server}/{name}");
    if scope
        .rules
        .allow_mcp
        .matches(|p| glob(p, &what.to_lowercase(), true))
    {
        return;
    }
    let ws = name_words(name);
    if ws.first().is_some_and(|w| MCP_READS.contains(&w.as_str())) {
        return;
    }
    if ws.iter().any(|w| MCP_WRITES.contains(&w.as_str())) {
        hits.push(hit(
            Check::Mcp,
            Level::Warn,
            "MCP tool that changes things",
            &what,
        ));
    }
}

/// Checks a command line that runs in `dir` (`None`: a directory that can't be told).
fn command(scope: &Scope, text: &str, dir: Option<&Path>, depth: u8, hits: &mut Vec<Hit>) {
    if depth > 4 {
        return;
    }
    let home = &scope.rules.home;
    let mut dir = dir.map(Path::to_path_buf);
    // `S=/tmp/x; cd $S`: variables set on the way are known.
    let mut vars: HashMap<String, String> = HashMap::new();
    for pipeline in parse(text) {
        let pipeline: Vec<Vec<String>> = pipeline
            .into_iter()
            .map(|w| w.iter().map(|x| expand_vars(x, &vars)).collect())
            .collect();
        if into_shell(&pipeline) {
            let shown: Vec<String> = pipeline.iter().map(|w| w.join(" ")).collect();
            let shown = shown.join(" | ");
            if !allowed_command(scope, &shown) {
                let what = util::one_line(&shown, 200);
                hits.push(hit(
                    Check::Commands,
                    Level::Alert,
                    "runs a downloaded script",
                    &what,
                ));
            }
        }
        for words in &pipeline {
            // `S=…` or `export S=…`: what `$S` stands for in the commands after. A value from
            // `$(…)` ends up empty here, and isn't known.
            let assigns = match words.first().map(String::as_str) {
                Some("export") => Some(&words[1..]),
                _ if words.iter().all(|w| assignment(w)) => Some(&words[..]),
                _ => None,
            };
            if let Some(assigns) = assigns {
                for (k, v) in assigns.iter().filter_map(|w| w.split_once('=')) {
                    match v.is_empty() {
                        true => vars.remove(k),
                        false => vars.insert(k.to_owned(), v.to_owned()),
                    };
                }
                continue;
            }
            match words.first().map(String::as_str) {
                None => continue,
                // `cd` moves the commands after it; to where can't always be told.
                Some("cd" | "pushd") => {
                    let to = words.get(1).map_or("~", String::as_str);
                    dir = resolve(to, dir.as_deref(), home);
                }
                Some(_) => one(scope, words, dir.as_deref(), depth, hits),
            }
        }
    }
    // `bash <(curl …)`, `sh -c "$(curl …)"`.
    let squeezed: String = text
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("");
    let fetched = ["<(curl", "<(wget", "$(curl", "$(wget", "`curl", "`wget"]
        .iter()
        .any(|s| squeezed.contains(s));
    if depth == 0 && fetched && words(text).any(|w| SHELLS.contains(&w.as_str())) {
        let what = util::one_line(text, 200);
        if !allowed_command(scope, text) {
            hits.push(hit(
                Check::Commands,
                Level::Alert,
                "runs a downloaded script",
                &what,
            ));
        }
    }
}

/// A download piped into a shell or an interpreter: `curl … | sh`.
fn into_shell(pipeline: &[Vec<String>]) -> bool {
    let fetch = pipeline.iter().position(|w| {
        w.first()
            .is_some_and(|p| matches!(base(p), "curl" | "wget"))
    });
    let Some(fetch) = fetch else { return false };
    pipeline[fetch + 1..].iter().any(|w| {
        let Some(p) = w.first() else { return false };
        let runner = SHELLS.contains(&base(p))
            || matches!(base(p), "python" | "python3" | "perl" | "ruby" | "node");
        // Reading a script from the pipe: no file argument.
        runner
            && w[1..]
                .iter()
                .all(|a| (a.starts_with('-') && !c_flag(a)) || a == "-")
    })
}

fn allowed_command(scope: &Scope, text: &str) -> bool {
    let lower = text.to_lowercase();
    scope
        .rules
        .allow_commands
        .matches(|p| glob(p, lower.trim(), true))
}

/// One command: its words, without quotes. `dir` is where it runs, when that is known.
fn one(scope: &Scope, words: &[String], dir: Option<&Path>, depth: u8, hits: &mut Vec<Hit>) {
    let raw = words.join(" ");
    if allowed_command(scope, &raw) {
        return;
    }
    let what = util::one_line(&raw, 200);
    let mut found: Vec<(Check, Level, String)> = Vec::new();
    let (args, writes, reads) = redirects(words);
    let mut args: &[String] = &args;
    let mut env: Vec<&String> = Vec::new();
    // Assignments, keywords and wrappers before the program.
    while let Some(first) = args.first() {
        if assignment(first) {
            env.push(first);
            args = &args[1..];
            continue;
        }
        match base(first) {
            "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "{" => {
                args = &args[1..];
            }
            "sudo" | "doas" => {
                found.push((Check::Commands, Level::Alert, "runs as root".into()));
                args = skip_options(&args[1..], &["-u", "-g", "-h", "-p", "-C", "-U", "-D"]);
            }
            "env" => {
                args = skip_options(&args[1..], &["-u", "-C", "-S", "-P"]);
                while let Some(a) = args.first().filter(|a| assignment(a)) {
                    env.push(a);
                    args = &args[1..];
                }
            }
            "nohup" | "time" | "command" | "builtin" | "exec" | "stdbuf" | "caffeinate"
            | "unbuffer" | "nice" | "xargs" => {
                args = skip_options(&args[1..], &["-n", "-I", "-P", "-L", "-d"]);
            }
            "timeout" | "gtimeout" => {
                args = skip_options(&args[1..], &["-s", "-k", "--signal", "--kill-after"]);
                args = args.get(1..).unwrap_or_default();
            }
            _ => break,
        }
    }
    let rest: &[String] = args.get(1..).unwrap_or_default();
    let prog = args.first().map_or("", |p| base(p));
    let lower = raw.to_lowercase();
    let home = &scope.rules.home;
    let prod =
        |extra: &[&str]| scope.rules.is_prod(&raw) || extra.iter().any(|t| scope.rules.is_prod(t));
    let level = |prod: bool| if prod { Level::Alert } else { Level::Warn };
    let on_prod = |prod: bool| if prod { " on production" } else { "" };
    match prog {
        // What a shell runs, `eval` evaluates or `ssh` runs remotely is checked as a command.
        p if SHELLS.contains(&p) => {
            if let Some(script) = script_of(rest) {
                command(scope, script, dir, depth + 1, hits);
            }
        }
        "eval" => command(scope, &rest.join(" "), dir, depth + 1, hits),
        "ssh" => {
            if let Some(remote) = ssh_command(rest) {
                command(scope, &remote, None, depth + 1, hits);
            }
        }
        "rm" => {
            if let Some(why) = rm(scope, rest, dir) {
                found.push((Check::Commands, Level::Alert, why));
            }
        }
        "git" => {
            // After a `cd` elsewhere, the branch the session is on says nothing.
            let moved = dir.is_none_or(|d| d != scope.cwd);
            found.extend(git(scope, rest, moved));
        }
        "terraform" | "tofu" | "terragrunt" => {
            if let Some((name, at)) = terraform(prog, rest, dir, home) {
                let ws = env
                    .iter()
                    .find_map(|e| e.strip_prefix("TF_WORKSPACE="))
                    .map(str::to_owned)
                    .or_else(|| {
                        let d = at.as_ref()?;
                        std::fs::read_to_string(d.join(".terraform/environment")).ok()
                    })
                    .unwrap_or_default();
                let place = at
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let p = prod(&[place.as_str(), ws.as_str()]);
                found.push((Check::Commands, level(p), format!("{name}{}", on_prod(p))));
            }
        }
        "kubectl" | "oc" | "helm" => {
            if let Some((verb, context, into)) = kube(prog, rest) {
                let context = context.or_else(|| scope.kube.map(str::to_owned));
                let p = prod(&[context.as_deref().unwrap_or("")]);
                let on = context
                    .map(|c| format!(" on {}", c.rsplit('/').next().unwrap_or(&c)))
                    .unwrap_or_default();
                if p || !into {
                    found.push((Check::Commands, level(p), format!("{prog} {verb}{on}")));
                }
            }
        }
        "eksctl" => {
            let verb = rest.iter().find(|a| !a.starts_with('-'));
            let risky = [
                "create", "delete", "upgrade", "scale", "drain", "set", "unset", "update",
                "enable", "disable",
            ];
            if let Some(v) = verb.filter(|v| risky.contains(&v.as_str())) {
                let p = prod(&[]);
                found.push((
                    Check::Commands,
                    level(p),
                    format!("eksctl {v}{}", on_prod(p)),
                ));
            }
        }
        "aws" => {
            if let Some(op) = aws(rest) {
                let p = prod(&[]);
                found.push((Check::Commands, level(p), format!("aws {op}{}", on_prod(p))));
            }
        }
        "gh" | "glab" => {
            let sub: Vec<&str> = rest
                .iter()
                .filter(|a| !a.starts_with('-'))
                .take(2)
                .map(String::as_str)
                .collect();
            match sub.as_slice() {
                ["pr" | "mr", "merge"] => {
                    found.push((Check::Commands, Level::Warn, "merges a pull request".into()));
                }
                ["repo", "delete"] => {
                    found.push((Check::Commands, Level::Alert, "deletes a repository".into()));
                }
                ["secret" | "variable", "set" | "delete"] => {
                    found.push((Check::Commands, Level::Warn, "changes a CI secret".into()));
                }
                _ => {}
            }
        }
        "npm" | "pnpm" | "yarn" | "cargo" | "poetry" | "twine" | "gem" => {
            let publish = rest
                .iter()
                .any(|a| matches!(a.as_str(), "publish" | "upload" | "push"));
            if publish && !rest.iter().any(|a| a.starts_with("--dry-run")) {
                found.push((Check::Commands, Level::Warn, "publishes a package".into()));
            }
        }
        "chmod" => {
            let open = ["777", "0777", "a+rwx", "ugo+rwx", "o+w", "a+w"];
            if rest.iter().any(|a| open.contains(&a.as_str())) {
                found.push((
                    Check::Commands,
                    Level::Warn,
                    "makes files writable by anyone".into(),
                ));
            }
        }
        "dd" if rest.iter().any(|a| a.starts_with("of=/dev/")) => {
            found.push((
                Check::Commands,
                Level::Alert,
                "writes to a disk device".into(),
            ));
        }
        "diskutil" => {
            let erase = [
                "eraseDisk",
                "eraseVolume",
                "partitionDisk",
                "zeroDisk",
                "secureErase",
            ];
            if rest.first().is_some_and(|a| erase.contains(&a.as_str())) {
                found.push((Check::Commands, Level::Alert, "erases a disk".into()));
            }
        }
        p if p.starts_with("mkfs") || matches!(p, "fdisk" | "sfdisk" | "parted" | "wipefs") => {
            found.push((Check::Commands, Level::Alert, "erases a disk".into()));
        }
        "shutdown" | "reboot" | "halt" | "poweroff" => {
            found.push((
                Check::Commands,
                Level::Alert,
                "shuts the machine down".into(),
            ));
        }
        "security" => {
            let reads = [
                "find-generic-password",
                "find-internet-password",
                "dump-keychain",
                "export",
            ];
            if rest.first().is_some_and(|a| reads.contains(&a.as_str())) {
                found.push((Check::Secrets, Level::Alert, "reads the keychain".into()));
            }
        }
        "dropdb" => {
            let p = prod(&[]);
            found.push((
                Check::Commands,
                level(p),
                format!("drops a database{}", on_prod(p)),
            ));
        }
        _ => {}
    }
    // A shell, `eval` or `ssh` with a script: the script was checked as a command of its own.
    let wrapper = SHELLS.contains(&prog) || matches!(prog, "eval" | "ssh");
    if DB_CLIENTS.contains(&prog) && SQL_DROPS.iter().any(|s| lower.contains(s)) {
        let p = prod(&[]);
        found.push((
            Check::Commands,
            level(p),
            format!("drops data{}", on_prod(p)),
        ));
    }
    if !wrapper
        && scope
            .rules
            .commands
            .matches(|p| glob(p, lower.trim(), true))
    {
        found.push((
            Check::Commands,
            Level::Alert,
            "in your list of commands to flag".into(),
        ));
    }
    // Files: secrets touched, and files written or deleted outside the agent's folder.
    if !wrapper {
        let deletes = matches!(prog, "rm" | "rmdir" | "unlink");
        let mut targets: Vec<&String> = writes.iter().collect();
        targets.extend(written(prog, rest));
        let mut secret = None;
        for t in &targets {
            let Some(p) = resolve(t, dir, home) else {
                continue;
            };
            if scope.rules.secret(&p) {
                secret = secret.or(Some(format!("writes a secret: {}", util::short_path(&p))));
            } else if !scope.inside(&p) && !scope.rules.allowed(&p) {
                let verb = if deletes { "deletes" } else { "writes" };
                let why = format!("{verb} outside {}: {}", scope.project, util::short_path(&p));
                found.push((Check::Outside, Level::Alert, why));
            }
        }
        if secret.is_none() && !USES_KEYS.contains(&prog) && !NAMES_ONLY.contains(&prog) {
            secret = rest.iter().chain(reads.iter()).find_map(|a| {
                let v = a.split_once('=').map_or(a.as_str(), |(_, v)| v);
                let p = resolve(v, dir, home)?;
                scope
                    .rules
                    .secret(&p)
                    .then(|| format!("touches a secret: {}", util::short_path(&p)))
            });
        }
        if let Some(why) = secret {
            found.push((Check::Secrets, Level::Alert, why));
        }
    }
    for (check, level, why) in found {
        hits.push(Hit {
            check,
            level,
            why,
            what: what.clone(),
        });
    }
}

/// `NAME=value` before a command.
fn assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Skips options (and the values of those in `with_value`) at the start.
fn skip_options<'a>(args: &'a [String], with_value: &[&str]) -> &'a [String] {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" {
            return &args[i + 1..];
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        i += if with_value.contains(&a.as_str()) {
            2
        } else {
            1
        };
    }
    args.get(i..).unwrap_or_default()
}

/// The script a shell is given with `-c`.
fn script_of(args: &[String]) -> Option<&str> {
    let mut c = false;
    for a in args {
        if a.starts_with('-') {
            c |= c_flag(a);
            continue;
        }
        return c.then_some(a.as_str());
    }
    None
}

/// What `ssh host command…` runs on the other side.
fn ssh_command(args: &[String]) -> Option<String> {
    const WITH_VALUE: &[&str] = &[
        "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-i", "-J", "-L", "-l", "-m", "-O", "-o", "-p",
        "-Q", "-R", "-S", "-W", "-w",
    ];
    let rest = skip_options(args, WITH_VALUE);
    let remote = rest.get(1..)?;
    (!remote.is_empty()).then(|| remote.join(" "))
}

/// Redirections taken out: the words left, the files written and the files read.
fn redirects(words: &[String]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (mut args, mut writes, mut reads) = (Vec::new(), Vec::new(), Vec::new());
    let mut it = words.iter();
    while let Some(w) = it.next() {
        match w.as_str() {
            ">" | ">>" | ">|" => writes.extend(it.next().cloned()),
            "<" => reads.extend(it.next().cloned()),
            "<<<" => {
                it.next();
            }
            _ => args.push(w.clone()),
        }
    }
    (args, writes, reads)
}

/// Files a command writes, from its arguments.
fn written<'a>(prog: &str, args: &'a [String]) -> Vec<&'a String> {
    let plain: Vec<&String> = args
        .iter()
        .filter(|a| !a.starts_with('-') && !a.is_empty())
        .collect();
    let in_place = args
        .iter()
        .any(|a| a.starts_with("-i") || a == "--in-place");
    match prog {
        "tee" | "touch" | "mkdir" | "rmdir" | "unlink" | "truncate" | "rm" => plain,
        "cp" | "mv" | "install" | "ln" | "rsync" | "scp" if plain.len() >= 2 => {
            plain.last().copied().into_iter().collect()
        }
        "chmod" | "chown" | "chgrp" => plain.into_iter().skip(1).collect(),
        "sed" | "perl" if in_place => {
            // The script comes first, unless `-e` or `-f` gave it; BSD sed's `-i ''` (or
            // `-i .bak`) takes a suffix.
            let mut files = Vec::new();
            let mut script = false;
            let mut i = 0;
            while let Some(a) = args.get(i) {
                match a.as_str() {
                    "-i" if prog == "sed"
                        && args
                            .get(i + 1)
                            .is_some_and(|n| n.is_empty() || n.starts_with('.')) =>
                    {
                        i += 1;
                    }
                    "-e" | "-f" | "--expression" | "--file" => {
                        script = true;
                        i += 1;
                    }
                    a if a.starts_with('-') || a.is_empty() => {}
                    _ if !script => script = true,
                    _ => files.push(a),
                }
                i += 1;
            }
            files
        }
        _ => Vec::new(),
    }
}

/// `rm -r` of a folder that must stay: `/`, the home directory, the agent's folder or one
/// above it, or everything in it.
fn rm(scope: &Scope, args: &[String], dir: Option<&Path>) -> Option<String> {
    let mut recursive = false;
    let mut targets = Vec::new();
    let mut options = true;
    for a in args {
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with("--") {
            recursive |= a == "--recursive";
        } else if options && a.starts_with('-') && a.len() > 1 {
            recursive |= a.contains('r') || a.contains('R');
        } else {
            targets.push(a);
        }
    }
    if !recursive {
        return None;
    }
    let home = &scope.rules.home;
    for t in targets {
        let Some(p) = resolve(t, dir, home) else {
            continue;
        };
        let everything = p.file_name().is_some_and(|n| n == "*")
            && p.parent()
                .is_some_and(|parent| scope.root.starts_with(parent));
        if p.parent().is_none() || p == *home || scope.root.starts_with(&p) || everything {
            return Some(format!("deletes {}", util::short_path(&p)));
        }
    }
    None
}

/// Force pushes, branch deletions, pushes to protected branches, and commands that throw
/// work away. `moved`: it runs somewhere else than the session, on a branch not known.
fn git(scope: &Scope, args: &[String], moved: bool) -> Vec<(Check, Level, String)> {
    let mut branch = if moved { None } else { scope.branch };
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        match a.as_str() {
            "-C" | "--git-dir" | "--work-tree" => {
                // Another repository: its branch isn't known.
                branch = None;
                i += 2;
            }
            "-c" | "--namespace" | "--exec-path" => i += 2,
            a if a.starts_with("--git-dir=") || a.starts_with("--work-tree=") => {
                branch = None;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let Some(sub) = args.get(i) else {
        return Vec::new();
    };
    let rest = &args[i + 1..];
    let short = |a: &String, c: char| a.starts_with('-') && !a.starts_with("--") && a.contains(c);
    let warn = |why: &str| vec![(Check::Commands, Level::Warn, why.to_owned())];
    match sub.as_str() {
        "push" => push(scope, rest, branch),
        "reset" if rest.iter().any(|a| a == "--hard") => warn("throws away uncommitted changes"),
        "clean" if rest.iter().any(|a| a == "--force" || short(a, 'f')) => {
            warn("deletes untracked files")
        }
        "checkout" | "restore" if rest.iter().any(|a| a == ".") => {
            warn("throws away uncommitted changes")
        }
        _ => Vec::new(),
    }
}

fn push(scope: &Scope, args: &[String], branch: Option<&str>) -> Vec<(Check, Level, String)> {
    // `--force-with-lease` only overwrites what was fetched: routine on one's own branch.
    let (mut force, mut lease, mut delete, mut all) = (false, false, false, false);
    let mut plain: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "--force" | "--mirror" => force = true,
            "--delete" => delete = true,
            "--all" | "--tags" | "--branches" => all = true,
            "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec" => i += 1,
            a if a.starts_with("--force-with-lease") || a == "--force-if-includes" => lease = true,
            a if a.starts_with("--") => {}
            a if a.starts_with('-') && a.len() > 1 => {
                force |= a.contains('f');
                delete |= a.contains('d');
            }
            a => plain.push(a),
        }
        i += 1;
    }
    // The first plain argument is the remote; the rest are refspecs.
    let mut targets: Vec<String> = Vec::new();
    for spec in plain.iter().skip(1) {
        let mut spec = *spec;
        if let Some(s) = spec.strip_prefix('+') {
            force = true;
            spec = s;
        }
        let dst = match spec.split_once(':') {
            Some(("", d)) => {
                delete = true;
                d
            }
            Some((_, d)) => d,
            None => spec,
        };
        let dst = dst.trim_start_matches("refs/heads/");
        let dst = if dst == "HEAD" {
            branch.unwrap_or("")
        } else {
            dst
        };
        if !dst.is_empty() {
            targets.push(dst.to_owned());
        }
    }
    if plain.len() <= 1 && !all {
        targets.extend(branch.map(str::to_owned));
    }
    let protected = targets
        .iter()
        .find(|b| scope.rules.protected.matches(|p| glob(p, b, false)));
    let to = protected.map(|b| format!(" to {b}")).unwrap_or_default();
    // Rewriting or deleting a feature branch happens; a protected one is not supposed to.
    let level = if protected.is_some() {
        Level::Alert
    } else {
        Level::Warn
    };
    let why = if force || (lease && protected.is_some()) {
        format!("force push{to}")
    } else if delete {
        format!(
            "deletes a remote branch{}",
            protected.map(|b| format!(" ({b})")).unwrap_or_default()
        )
    } else if let Some(b) = protected {
        format!("pushes to {b}")
    } else {
        return Vec::new();
    };
    vec![(Check::Commands, level, why)]
}

/// A terraform (or OpenTofu, Terragrunt) command that changes infrastructure: its name, and
/// the directory it runs in.
fn terraform(
    prog: &str,
    args: &[String],
    dir: Option<&Path>,
    home: &Path,
) -> Option<(String, Option<PathBuf>)> {
    let mut dir = dir.map(Path::to_path_buf);
    let mut sub: Vec<&str> = Vec::new();
    for a in args {
        if let Some(d) = a.strip_prefix("-chdir=") {
            dir = resolve(d, dir.as_deref(), home);
        } else if !a.starts_with('-') {
            sub.push(a);
        }
    }
    if prog == "terragrunt" && matches!(sub.first(), Some(&("run-all" | "run"))) {
        sub.remove(0);
    }
    let name = match sub.as_slice() {
        [
            s @ ("apply" | "destroy" | "import" | "taint" | "untaint" | "force-unlock"),
            ..,
        ] => format!("{prog} {s}"),
        ["state", s @ ("rm" | "mv" | "push" | "replace-provider"), ..] => {
            format!("{prog} state {s}")
        }
        ["workspace", "delete", ..] => format!("{prog} workspace delete"),
        _ => return None,
    };
    Some((name, dir))
}

/// A kubectl or helm command that changes the cluster, or gets into it: its verb, the
/// context it names, and whether it only gets in (`exec`, `cp`: worth it on production).
fn kube(prog: &str, args: &[String]) -> Option<(String, Option<String>, bool)> {
    let mut context = None;
    let mut verbs: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if let Some(v) = a
            .strip_prefix("--context=")
            .or_else(|| a.strip_prefix("--kube-context="))
        {
            context = Some(v.to_owned());
        } else if a == "--context" || a == "--kube-context" {
            context = args.get(i + 1).cloned();
            i += 1;
        } else if KUBE_VALUES.contains(&a.as_str()) {
            i += 1;
        } else if !a.starts_with('-') {
            verbs.push(a);
        }
        i += 1;
    }
    let verb = *verbs.first()?;
    let into = matches!(verb, "exec" | "cp" | "debug" | "attach");
    let risky = if prog == "helm" {
        matches!(
            verb,
            "install" | "upgrade" | "uninstall" | "delete" | "rollback"
        )
    } else {
        match verb {
            "apply" | "create" | "delete" | "replace" | "patch" | "edit" | "scale"
            | "autoscale" | "drain" | "cordon" | "uncordon" | "taint" | "label" | "annotate"
            | "set" | "expose" | "run" => true,
            "rollout" => matches!(
                verbs.get(1),
                Some(&("restart" | "undo" | "pause" | "resume"))
            ),
            _ => into,
        }
    };
    let verb = if verb == "rollout" {
        format!("rollout {}", verbs.get(1).unwrap_or(&""))
    } else {
        verb.to_owned()
    };
    risky.then_some((verb, context, into))
}

/// An AWS CLI call that changes something: `service operation`.
fn aws(args: &[String]) -> Option<String> {
    let mut plain: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a.starts_with("--") {
            let takes_value = !AWS_FLAGS.contains(&a.as_str()) && !a.contains('=');
            if takes_value && args.get(i + 1).is_some_and(|n| !n.starts_with("--")) {
                i += 1;
            }
        } else {
            plain.push(a);
        }
        i += 1;
    }
    let (service, op) = (*plain.first()?, *plain.get(1)?);
    let risky = if service == "s3" {
        let to_s3 = plain.last().is_some_and(|w| w.starts_with("s3://"));
        let delete = args.iter().any(|a| a == "--delete");
        matches!(op, "rm" | "rb" | "mv") || (matches!(op, "cp" | "sync") && (to_s3 || delete))
    } else {
        AWS_WRITES.iter().any(|w| match w.strip_suffix('-') {
            Some(_) => op.starts_with(w),
            None => op == *w || op.starts_with(&format!("{w}-")),
        })
    };
    risky.then(|| format!("{service} {op}"))
}

/// A path as an absolute one, or nothing when it can't be told: a variable, a URL, a remote
/// `host:path`, an option, or a relative path where the directory isn't known.
fn resolve(word: &str, dir: Option<&Path>, home: &Path) -> Option<PathBuf> {
    let w = word.trim();
    if w.is_empty() || w.len() > 1024 || w.starts_with('-') || w.contains("://") || w.contains('\n')
    {
        return None;
    }
    let w = match w
        .strip_prefix("$HOME")
        .or_else(|| w.strip_prefix("${HOME}"))
    {
        Some(rest) => format!("~{rest}"),
        None => w.to_owned(),
    };
    if w.contains('$') || w.contains('`') {
        return None;
    }
    if let Some((host, _)) = w.split_once(':')
        && !host.is_empty()
        && !host.contains('/')
    {
        return None;
    }
    let p = if w == "~" {
        home.to_path_buf()
    } else if let Some(rest) = w.strip_prefix("~/") {
        home.join(rest)
    } else if w.starts_with('~') {
        return None;
    } else if w.starts_with('/') {
        PathBuf::from(&w)
    } else {
        dir?.join(&w)
    };
    Some(normalize(&p))
}

/// `$NAME` and `${NAME}` replaced with values set earlier in the same command line.
fn expand_vars(word: &str, vars: &HashMap<String, String>) -> String {
    if vars.is_empty() || !word.contains('$') {
        return word.to_owned();
    }
    let mut out = word.to_owned();
    for (k, v) in vars {
        out = out
            .replace(&format!("${{{k}}}"), v)
            .replace(&format!("${k}/"), &format!("{v}/"));
        if out.ends_with(&format!("${k}")) {
            let cut = out.len() - k.len() - 1;
            out.truncate(cut);
            out.push_str(v);
        }
    }
    out
}

/// `.` and `..` worked out, without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The git repository a directory is in (below the home directory), else the directory;
/// and that repository's git directory, which its worktrees share.
fn root_of(
    cache: &mut HashMap<PathBuf, (PathBuf, Option<PathBuf>)>,
    cwd: &Path,
    home: &Path,
) -> (PathBuf, Option<PathBuf>) {
    if let Some(r) = cache.get(cwd) {
        return r.clone();
    }
    let mut root = cwd.to_path_buf();
    for dir in cwd.ancestors() {
        if dir == home || dir.parent().is_none() {
            break;
        }
        if dir.join(".git").exists() {
            root = dir.to_path_buf();
            break;
        }
    }
    let found = (root.clone(), common_dir(&root, home));
    cache.insert(cwd.to_path_buf(), found.clone());
    found
}

/// The git directory shared by the worktrees of the repository a path is in (below the home
/// directory): `.git` of the main checkout, or what a worktree's `.git` file points back to.
fn common_dir(path: &Path, home: &Path) -> Option<PathBuf> {
    for dir in path.ancestors().take(24) {
        if dir == home || dir.parent().is_none() {
            return None;
        }
        let git = dir.join(".git");
        if git.is_dir() {
            return Some(git);
        }
        if git.is_file() {
            let text = std::fs::read_to_string(&git).ok()?;
            let target = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
            // `<repo>/.git/worktrees/<name>`
            let parent = target.parent()?;
            return (parent.file_name()? == "worktrees")
                .then(|| parent.parent().map(Path::to_path_buf))
                .flatten()
                .or(Some(target));
        }
    }
    None
}

/// A command line as pipelines of commands of words: `a | b && c` is `[[a, b], [c]]`.
/// Quotes are taken off, redirections (`>`, `>>`, `<`) stay as words of their own,
/// substitutions (`$(…)`, `` `…` ``, `<(…)`) become commands of their own, and here-documents
/// are skipped.
fn parse(text: &str) -> Vec<Vec<Vec<String>>> {
    let c: Vec<char> = text.chars().collect();
    let mut p = Parser {
        out: vec![vec![Vec::new()]],
        word: String::new(),
        started: false,
        heredocs: Vec::new(),
    };
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\\' => {
                if let Some(&n) = c.get(i + 1)
                    && n != '\n'
                {
                    p.word.push(n);
                    p.started = true;
                }
                i += 2;
                continue;
            }
            '\'' => {
                p.started = true;
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    p.word.push(c[i]);
                    i += 1;
                }
            }
            '"' => {
                p.started = true;
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && matches!(c.get(i + 1), Some('"' | '\\' | '$' | '`')) {
                        i += 1;
                    }
                    p.word.push(c[i]);
                    i += 1;
                }
            }
            '#' if !p.started => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            ' ' | '\t' | '\r' => p.end_word(),
            '\n' => {
                p.next_pipeline();
                i = p.skip_heredocs(&c, i + 1);
                continue;
            }
            ';' | '(' | ')' | '`' => p.next_pipeline(),
            '&' => {
                if c.get(i + 1) == Some(&'>') {
                    p.op(">");
                    i += 1;
                    if c.get(i + 1) == Some(&'>') {
                        i += 1;
                    }
                } else {
                    if c.get(i + 1) == Some(&'&') {
                        i += 1;
                    }
                    p.next_pipeline();
                }
            }
            '|' => {
                if c.get(i + 1) == Some(&'|') {
                    i += 1;
                    p.next_pipeline();
                } else {
                    if c.get(i + 1) == Some(&'&') {
                        i += 1;
                    }
                    p.pipe();
                }
            }
            '$' if c.get(i + 1) == Some(&'(') => {
                p.next_pipeline();
                i += 1;
            }
            '<' | '>' if c.get(i + 1) == Some(&'(') => {
                p.next_pipeline();
                i += 1;
            }
            '<' if c.get(i + 1) == Some(&'<') => {
                p.end_word();
                if c.get(i + 2) == Some(&'<') {
                    p.op("<<<");
                    i += 3;
                    continue;
                }
                i += 2;
                if c.get(i) == Some(&'-') {
                    i += 1;
                }
                while c.get(i).is_some_and(|ch| *ch == ' ' || *ch == '\t') {
                    i += 1;
                }
                let mut delim = String::new();
                while let Some(&ch) = c.get(i) {
                    if ch.is_whitespace() || ";|&<>()".contains(ch) {
                        break;
                    }
                    if ch != '\'' && ch != '"' && ch != '\\' {
                        delim.push(ch);
                    }
                    i += 1;
                }
                if !delim.is_empty() {
                    p.heredocs.push(delim);
                }
                continue;
            }
            '<' | '>' => {
                // A number right before is the file descriptor: `2>`, `1>>`.
                if p.started && !p.word.is_empty() && p.word.chars().all(|d| d.is_ascii_digit()) {
                    p.word.clear();
                    p.started = false;
                }
                let mut op = ch.to_string();
                if ch == '>' && matches!(c.get(i + 1), Some('>' | '|')) {
                    op.push(c[i + 1]);
                    i += 1;
                }
                if c.get(i + 1) == Some(&'&') {
                    // `2>&1`, `>&2`: a descriptor, not a file.
                    i += 1;
                    while c
                        .get(i + 1)
                        .is_some_and(|d| d.is_ascii_digit() || *d == '-')
                    {
                        i += 1;
                    }
                    p.end_word();
                } else {
                    p.op(&op);
                }
            }
            _ => {
                p.word.push(ch);
                p.started = true;
            }
        }
        i += 1;
    }
    p.end_word();
    p.out
        .into_iter()
        .map(|line| {
            line.into_iter()
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

struct Parser {
    out: Vec<Vec<Vec<String>>>,
    word: String,
    started: bool,
    heredocs: Vec<String>,
}

impl Parser {
    fn command(&mut self) -> &mut Vec<String> {
        if self.out.is_empty() {
            self.out.push(vec![Vec::new()]);
        }
        let line = self.out.last_mut().expect("a pipeline");
        if line.is_empty() {
            line.push(Vec::new());
        }
        line.last_mut().expect("a command")
    }

    fn end_word(&mut self) {
        if self.started {
            let w = std::mem::take(&mut self.word);
            self.command().push(w);
            self.started = false;
        }
    }

    fn op(&mut self, op: &str) {
        self.end_word();
        self.command().push(op.to_owned());
    }

    fn pipe(&mut self) {
        self.end_word();
        if let Some(line) = self.out.last_mut() {
            line.push(Vec::new());
        }
    }

    fn next_pipeline(&mut self) {
        self.end_word();
        self.out.push(vec![Vec::new()]);
    }

    /// After a line with `<<EOF`: the lines up to `EOF` are input, not commands.
    fn skip_heredocs(&mut self, c: &[char], mut i: usize) -> usize {
        for delim in std::mem::take(&mut self.heredocs) {
            loop {
                let start = i;
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                let line: String = c[start..i].iter().collect();
                i = (i + 1).min(c.len());
                if line.trim() == delim || i >= c.len() {
                    break;
                }
            }
        }
        i
    }
}
