use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::activity;
pub use crate::editor::Editor;
pub use crate::guard::Finding;

/// The agent CLIs we know how to detect.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    Claude,
    Codex,
    Kiro,
    Gemini,
    #[value(name = "agy", alias = "antigravity")]
    #[serde(rename = "agy")]
    Antigravity,
    #[value(name = "opencode")]
    #[serde(rename = "opencode")]
    OpenCode,
    Copilot,
    #[value(name = "cursor", alias = "cursor-agent")]
    #[serde(rename = "cursor")]
    CursorAgent,
    Aider,
    Amp,
    Qwen,
    Crush,
    Droid,
}

impl AgentKind {
    /// Short label used in tables.
    pub fn label(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Kiro => "kiro",
            AgentKind::Gemini => "gemini",
            AgentKind::Antigravity => "agy",
            AgentKind::OpenCode => "opencode",
            AgentKind::Copilot => "copilot",
            AgentKind::CursorAgent => "cursor",
            AgentKind::Aider => "aider",
            AgentKind::Amp => "amp",
            AgentKind::Qwen => "qwen",
            AgentKind::Crush => "crush",
            AgentKind::Droid => "droid",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            AgentKind::Claude => "Claude Code",
            AgentKind::Codex => "Codex CLI",
            AgentKind::Kiro => "Kiro CLI",
            AgentKind::Gemini => "Gemini CLI",
            AgentKind::Antigravity => "Antigravity CLI",
            AgentKind::OpenCode => "OpenCode",
            AgentKind::Copilot => "GitHub Copilot CLI",
            AgentKind::CursorAgent => "Cursor Agent",
            AgentKind::Aider => "Aider",
            AgentKind::Amp => "Amp",
            AgentKind::Qwen => "Qwen Code",
            AgentKind::Crush => "Crush",
            AgentKind::Droid => "Factory Droid",
        }
    }
}

/// What the dashboard shows in the STATUS column, ordered by how urgently it needs a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Blocked on the user: permission prompt, question, dialog.
    Input,
    /// Finished its turn recently and is waiting for the next prompt.
    Waiting,
    /// The last turn ended with an error.
    Failed,
    /// Generating or running tools.
    Working,
    /// Finished a while ago, nothing happening.
    Idle,
    /// Process is alive but we have no session insight for it.
    Running,
}

impl Status {
    pub const ALL: [Status; 6] = [
        Status::Input,
        Status::Waiting,
        Status::Failed,
        Status::Working,
        Status::Idle,
        Status::Running,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Status::Input => "input",
            Status::Waiting => "waiting",
            Status::Failed => "failed",
            Status::Working => "working",
            Status::Idle => "idle",
            Status::Running => "running",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Status::Input => "◆",
            Status::Waiting => "◔",
            Status::Failed => "✕",
            Status::Working => "●",
            Status::Idle => "○",
            Status::Running => "◌",
        }
    }

    /// Sort key: lower means "look at me first".
    pub fn rank(self) -> u8 {
        match self {
            Status::Input => 0,
            Status::Waiting => 1,
            Status::Failed => 2,
            Status::Working => 3,
            Status::Idle => 4,
            Status::Running => 5,
        }
    }
}

/// Turn state as reconstructed from an agent's own session files.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Turn {
    #[default]
    Unknown,
    /// No turn in flight (finished, interrupted, or never started).
    Idle,
    /// A request is in flight / the model is working.
    Thinking,
    /// A tool call was issued and has no result yet.
    Tool(String),
    /// The agent explicitly reported it is blocked on the user.
    Input(String),
    /// The last turn ended with an error.
    Failed(String),
}

impl Turn {
    /// Short description for sub-agent rows: the pending tool, "thinking…", "done"…
    pub fn describe(&self) -> Option<String> {
        match self {
            Turn::Unknown => None,
            Turn::Idle => Some("done".into()),
            Turn::Thinking => Some("thinking…".into()),
            Turn::Tool(d) | Turn::Input(d) | Turn::Failed(d) => Some(d.clone()),
        }
    }

    pub fn in_flight(&self) -> bool {
        matches!(self, Turn::Thinking | Turn::Tool(_) | Turn::Input(_))
    }
}

/// Everything we could learn about the session an agent process is running.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionInfo {
    pub id: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub version: Option<String>,
    pub git_branch: Option<String>,
    pub log_path: Option<PathBuf>,
    pub last_activity: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub turn: Turn,
    /// When the current turn state started (e.g. when the pending tool call was issued).
    pub turn_since: Option<DateTime<Utc>>,
    pub last_prompt: Option<String>,
    pub last_reply: Option<String>,
    /// Tokens currently in the context window (prompt size of the latest request).
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    /// Context usage reported directly by the agent, 0-100.
    pub context_pct: Option<f64>,
    /// Cumulative tokens processed by the session, when the agent reports it.
    pub total_tokens: Option<u64>,
    /// Cumulative credits spent (Kiro).
    pub credits: Option<f64>,
    /// Set when a pending tool call may actually be an approval prompt the log can't show (Codex).
    #[serde(skip)]
    pub infer_approval: bool,
    /// The folder the session works in, when the process runs elsewhere (Codex's app server
    /// in an editor runs in `/`, each of its threads in a folder of its own).
    #[serde(skip)]
    pub cwd: Option<PathBuf>,
    /// Helper agents this session spawned: running ones first, then recently finished ones.
    pub subagents: Vec<SubAgent>,
    /// The permission mode, sandbox and approval policy its log reports (Claude Code's
    /// `permissionMode`, Codex's `sandbox_policy` and `approval_policy`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// Tool calls logged since the previous snapshot, for the guard.
    #[serde(skip)]
    pub tools: Vec<ToolCall>,
    /// What it did lately, oldest first, for the logs layout.
    #[serde(skip)]
    pub log: Arc<[activity::Entry]>,
}

/// A tool call as an agent's log records it: what the guard checks.
#[derive(Debug, Clone, Default)]
pub struct ToolCall {
    /// The log's id for the call; empty when it has none.
    pub id: String,
    pub at: Option<DateTime<Utc>>,
    /// The tool's name, as the agent calls it (`Bash`, `exec_command`, `mcp__jira__getIssue`).
    pub name: String,
    /// The command line, for a shell tool.
    pub command: Option<String>,
    /// Files it reads or writes, as given: absolute, `~/…` or relative to `cwd`.
    pub paths: Vec<String>,
    /// Where it runs, when the call says.
    pub cwd: Option<PathBuf>,
    /// An MCP tool: its server and its name.
    pub mcp: Option<(String, String)>,
    /// The MCP server marks the tool as read-only.
    pub read_only: bool,
    /// The git branch the session was on when it made the call.
    pub branch: Option<String>,
    /// The sub-agent that made it.
    pub by: Option<String>,
}

/// A helper agent spawned by the main one: Claude's Agent tool, Kiro sub-agents,
/// Codex spawned threads and auto-review, Gemini subagents, Antigravity subagent steps.
#[derive(Debug, Clone, Serialize)]
pub struct SubAgent {
    pub id: String,
    pub name: String,
    pub task: Option<String>,
    pub running: bool,
    pub failed: bool,
    /// What it is doing now, or what it did last.
    pub activity: Option<String>,
    /// The same as a turn state, when known: thinking, running a tool, waiting for approval.
    #[serde(skip)]
    pub turn: Turn,
    pub started_at: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
}

/// A running sub-agent that has written nothing for this long is treated as dead.
pub const SUBAGENT_STALE_SECS: i64 = 600;
/// Finished sub-agents stay listed this long.
pub const SUBAGENT_LINGER_SECS: i64 = 30;

/// Running first, then most recently active.
pub fn sort_subagents(subs: &mut [SubAgent]) {
    subs.sort_by_key(|s| (!s.running, std::cmp::Reverse(s.last_activity)));
}

impl SessionInfo {
    pub fn running_subagents(&self) -> impl Iterator<Item = &SubAgent> {
        self.subagents.iter().filter(|s| s.running)
    }

    pub fn context_percent(&self) -> Option<f64> {
        if let Some(p) = self.context_pct {
            return Some(p);
        }
        match (self.context_tokens, self.context_window) {
            (Some(t), Some(w)) if w > 0 => Some(t as f64 * 100.0 / w as f64),
            _ => None,
        }
    }
}

/// A process spawned by an agent (tool command, MCP server, ...).
#[derive(Debug, Clone, Serialize)]
pub struct ChildProc {
    pub pid: u32,
    pub name: String,
    pub command: String,
    pub started_at: DateTime<Utc>,
    pub cpu: f32,
}

/// One row of the board: a running agent process (plus its helpers) and its session.
#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub kind: AgentKind,
    pub pid: u32,
    pub status: Status,
    /// Short explanation of the status: pending tool, what input is needed, error...
    pub detail: Option<String>,
    pub cwd: Option<PathBuf>,
    pub project: String,
    /// The name it was given (`names.json`); shown instead of the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub command: String,
    pub started_at: DateTime<Utc>,
    /// CPU % summed over the agent's process tree.
    pub cpu: f32,
    /// Resident memory summed over the agent's process tree, in bytes.
    pub memory: u64,
    pub process_count: usize,
    /// Processes the agent started after launch (tools, jobs), newest first.
    pub children: Vec<ChildProc>,
    /// PID of the agent that started this one (e.g. Kiro running `codex exec`).
    pub parent_agent: Option<u32>,
    pub session: Option<SessionInfo>,
    /// How freely it may act: its permission mode, sandbox and approval policy, from its
    /// log or its command line (`auto`, `danger-full-access`, `trust-all-tools`...).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// What the guard flagged, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub guard: Vec<Finding>,
    /// The editor whose extension runs it, instead of a terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<Editor>,
}

impl Agent {
    /// What to call it: the name it was given, else its project.
    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.project)
    }

    pub fn last_activity(&self) -> Option<DateTime<Utc>> {
        self.session.as_ref().and_then(|s| s.last_activity)
    }

    pub fn title(&self) -> Option<&str> {
        let s = self.session.as_ref()?;
        s.title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .or(s.last_prompt.as_deref())
    }
}
