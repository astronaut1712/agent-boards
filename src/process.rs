//! Process table scanning and agent detection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::editor::{self, Editor};
use crate::model::AgentKind;

#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub cmd: Vec<String>,
    pub exe: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    /// Seconds since the Unix epoch.
    pub start_time: u64,
    pub cpu: f32,
    pub memory: u64,
}

impl ProcInfo {
    /// Command line with credential-looking values masked.
    pub fn command_line(&self) -> String {
        if self.cmd.is_empty() {
            self.name.clone()
        } else {
            crate::util::redact(&self.cmd.join(" "))
        }
    }
}

pub struct Scanner {
    sys: System,
}

impl Scanner {
    pub fn new() -> Self {
        Self { sys: System::new() }
    }

    pub fn refresh(&mut self) {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_cmd(UpdateKind::OnlyIfNotSet)
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_cwd(UpdateKind::OnlyIfNotSet)
                .without_tasks(),
        );
    }

    pub fn scan(&mut self) -> HashMap<u32, ProcInfo> {
        self.refresh();
        self.sys
            .processes()
            .values()
            .filter(|p| p.thread_kind().is_none())
            .map(|p| {
                let pid = p.pid().as_u32();
                let info = ProcInfo {
                    pid,
                    ppid: p.parent().map(|pp| pp.as_u32()),
                    name: p.name().to_string_lossy().into_owned(),
                    cmd: p
                        .cmd()
                        .iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect(),
                    exe: p.exe().map(Path::to_path_buf),
                    cwd: p.cwd().map(Path::to_path_buf),
                    start_time: p.start_time(),
                    cpu: p.cpu_usage(),
                    memory: p.memory(),
                };
                (pid, info)
            })
            .collect()
    }
}

/// How to recognise one agent CLI in the process table.
struct Signature {
    kind: AgentKind,
    /// Exact executable names, compared with argv[0], the process name and the exe file name.
    names: &'static [&'static str],
    /// Substrings of the script path when the agent runs under node/bun/deno/python.
    scripts: &'static [&'static str],
    /// Arguments that mean "not an interactive agent session" (servers, login, config...).
    skip_args: &'static [&'static str],
}

const COMMON_SKIP: &[&str] = &[
    "--version",
    "-V",
    "--help",
    "-h",
    "help",
    "completion",
    "login",
    "logout",
];

const SIGNATURES: &[Signature] = &[
    Signature {
        kind: AgentKind::Claude,
        names: &["claude", "claude.exe"],
        scripts: &["@anthropic-ai/claude-code", "claude-code/cli.js"],
        skip_args: &[
            "mcp",
            "config",
            "doctor",
            "update",
            "install",
            "setup-token",
            "migrate-installer",
            "plugin",
            // A headless run that keeps nothing, such as agent-boards' own master.
            "--no-session-persistence",
        ],
    },
    Signature {
        kind: AgentKind::Codex,
        names: &["codex", "codex.exe"],
        scripts: &["@openai/codex"],
        skip_args: &[
            "app-server",
            "exec-server",
            "mcp-server",
            "mcp",
            "sandbox",
            "debug",
            "apply",
            "cloud",
            "features",
            "proto",
            "responses-api-proxy",
            "stdio-to-uds",
            // A run that keeps no rollout, such as agent-boards' own master.
            "--ephemeral",
        ],
    },
    Signature {
        kind: AgentKind::Kiro,
        names: &["kiro-cli", "kiro-cli-chat"],
        scripts: &[],
        skip_args: &[
            // `kiro-cli _ pre-cmd` etc. are shell-integration hooks run on every prompt.
            "_",
            "whoami",
            "profile",
            "settings",
            "setting",
            "doctor",
            "update",
            "diagnostic",
            "issue",
            "version",
            "init",
            "integrations",
            "inline",
            "hook",
            "theme",
            "translate",
            "mcp",
            "user",
            "quit",
            "restart",
            "dashboard",
        ],
    },
    Signature {
        kind: AgentKind::Gemini,
        names: &["gemini"],
        scripts: &["@google/gemini-cli", "/gemini-cli/", "/bin/gemini"],
        skip_args: &["mcp", "extensions", "extension"],
    },
    Signature {
        kind: AgentKind::Antigravity,
        names: &["agy"],
        scripts: &[],
        skip_args: &[
            "agent",
            "agents",
            "changelog",
            "install",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "update",
        ],
    },
    Signature {
        kind: AgentKind::OpenCode,
        names: &["opencode"],
        scripts: &["opencode-ai"],
        skip_args: &[
            "serve", "auth", "mcp", "models", "upgrade", "stats", "export", "import", "github",
            "web",
        ],
    },
    Signature {
        kind: AgentKind::Copilot,
        names: &["copilot"],
        scripts: &["@github/copilot"],
        skip_args: &["mcp", "update"],
    },
    Signature {
        kind: AgentKind::CursorAgent,
        names: &["cursor-agent"],
        scripts: &[],
        skip_args: &["status", "update", "mcp"],
    },
    Signature {
        kind: AgentKind::Aider,
        names: &["aider"],
        scripts: &["/bin/aider", "aider/main.py"],
        skip_args: &[],
    },
    Signature {
        kind: AgentKind::Amp,
        names: &["amp"],
        scripts: &["@sourcegraph/amp"],
        skip_args: &[
            "mcp",
            "update",
            "logout",
            "permissions",
            "threads",
            "tools",
            "config",
        ],
    },
    Signature {
        kind: AgentKind::Qwen,
        names: &["qwen"],
        scripts: &["@qwen-code/qwen-code"],
        skip_args: &["mcp", "extensions"],
    },
    Signature {
        kind: AgentKind::Crush,
        names: &["crush"],
        scripts: &[],
        skip_args: &["logs", "update-providers", "schema"],
    },
    Signature {
        kind: AgentKind::Droid,
        names: &["droid"],
        scripts: &[],
        skip_args: &["mcp", "update"],
    },
];

const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3", "uv", "pypy3"];

fn base(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

fn is_interpreter(name: &str) -> bool {
    let name = name.strip_suffix(".exe").unwrap_or(name);
    INTERPRETERS.contains(&name) || (name.starts_with("python3.") && name.len() <= 10)
}

/// Returns the agent kind for a process, if it is an agent session.
fn classify(p: &ProcInfo, procs: &HashMap<u32, ProcInfo>) -> Option<AgentKind> {
    let argv0 = p.cmd.first().map(|s| base(s)).unwrap_or("");
    let exe_name = p
        .exe
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let candidates = [argv0, p.name.as_str(), exe_name];

    let (sig, rest) = if candidates.iter().any(|c| is_interpreter(c)) {
        // `node /path/to/cli.js args...`: the script is the first non-flag argument.
        let idx = p.cmd.iter().skip(1).position(|a| !a.starts_with('-'))? + 1;
        let script = p.cmd[idx].as_str();
        let sig = SIGNATURES.iter().find(|s| {
            s.names.contains(&base(script)) || s.scripts.iter().any(|m| script.contains(m))
        })?;
        (sig, &p.cmd[idx + 1..])
    } else {
        let sig = SIGNATURES
            .iter()
            .find(|s| candidates.iter().any(|c| s.names.contains(c)))?;
        (sig, p.cmd.get(1..).unwrap_or(&[]))
    };

    let skips: Vec<&str> = rest
        .iter()
        .map(String::as_str)
        .filter(|a| COMMON_SKIP.contains(a) || sig.skip_args.contains(a))
        .collect();
    // Codex's app server is a background server for the ChatGPT app, but in an editor it is
    // the extension's session.
    let in_editor = || editor_of(p, procs).is_some();
    let session = skips.is_empty()
        || (sig.kind == AgentKind::Codex && skips == ["app-server"] && in_editor());
    session.then_some(sig.kind)
}

/// Codex's app server, which an editor's extension runs instead of the CLI.
pub fn app_server(args: &[String]) -> bool {
    args.iter().skip(1).any(|a| a == "app-server")
}

/// The program a process runs, as a path when there is one.
fn program(p: &ProcInfo) -> String {
    p.exe
        .as_ref()
        .map(|e| e.to_string_lossy().into_owned())
        .or_else(|| p.cmd.first().cloned())
        .unwrap_or_else(|| p.name.clone())
}

/// The editor whose extension runs `p`, if one does.
fn editor_of(p: &ProcInfo, procs: &HashMap<u32, ProcInfo>) -> Option<Editor> {
    let mut above = Vec::new();
    let mut cur = p.ppid;
    while let Some(pid) = cur.filter(|&pid| pid > 1 && above.len() < 4) {
        let Some(q) = procs.get(&pid) else { break };
        above.push(program(q));
        cur = q.ppid;
    }
    let above: Vec<&str> = above.iter().map(String::as_str).collect();
    editor::of(&program(p), &above)
}

/// One detected agent: the user-facing root process plus everything it spawned.
#[derive(Debug, Clone)]
pub struct Detected {
    pub kind: AgentKind,
    pub root: u32,
    /// Root and all descendants, excluding the subtrees of other detected agents.
    pub members: Vec<u32>,
    /// Root PID of the agent whose process tree this one runs in, if any.
    pub parent: Option<u32>,
    /// The editor whose extension runs it, instead of a terminal.
    pub editor: Option<Editor>,
}

/// Launchers re-exec themselves (npm shims, `gemini` relaunching with a bigger heap,
/// `kiro-cli` -> `kiro-cli-chat`). A same-kind descendant started within this window is
/// treated as part of the same agent instead of a nested one.
const WRAPPER_WINDOW_SECS: u64 = 10;

pub fn detect(procs: &HashMap<u32, ProcInfo>) -> Vec<Detected> {
    let matched: HashMap<u32, AgentKind> = procs
        .values()
        .filter_map(|p| classify(p, procs).map(|k| (p.pid, k)))
        .collect();

    // Fold wrapper chains into their top-most process.
    let mut roots: HashSet<u32> = HashSet::new();
    for (&pid, &kind) in &matched {
        let me = &procs[&pid];
        let mut root = pid;
        let mut cur = me.ppid;
        let mut hops = 0;
        while let Some(ppid) = cur {
            if hops > 64 || ppid == 0 {
                break;
            }
            hops += 1;
            let Some(parent) = procs.get(&ppid) else {
                break;
            };
            if matched.get(&ppid) == Some(&kind)
                && me.start_time.saturating_sub(parent.start_time) <= WRAPPER_WINDOW_SECS
            {
                root = ppid;
            }
            cur = parent.ppid;
        }
        roots.insert(root);
    }

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs.values() {
        if let Some(ppid) = p.ppid
            && ppid != p.pid
        {
            children.entry(ppid).or_default().push(p.pid);
        }
    }

    let mut out: Vec<Detected> = roots
        .iter()
        .map(|&root| {
            let mut members = vec![root];
            let mut stack = children.get(&root).cloned().unwrap_or_default();
            let mut seen: HashSet<u32> = HashSet::from([root]);
            while let Some(pid) = stack.pop() {
                if roots.contains(&pid) || !seen.insert(pid) {
                    continue;
                }
                members.push(pid);
                if let Some(c) = children.get(&pid) {
                    stack.extend(c.iter().copied());
                }
            }
            Detected {
                kind: matched[&root],
                root,
                members,
                parent: parent_agent(root, procs, &roots),
                editor: editor_of(&procs[&root], procs),
            }
        })
        .collect();
    out.sort_by_key(|d| d.root);
    out
}

/// The nearest other agent among `pid`'s ancestors: an agent started by another agent.
fn parent_agent(pid: u32, procs: &HashMap<u32, ProcInfo>, roots: &HashSet<u32>) -> Option<u32> {
    let mut cur = procs.get(&pid)?.ppid;
    for _ in 0..64 {
        let ppid = cur.filter(|p| *p > 1)?;
        if roots.contains(&ppid) {
            return Some(ppid);
        }
        cur = procs.get(&ppid)?.ppid;
    }
    None
}
