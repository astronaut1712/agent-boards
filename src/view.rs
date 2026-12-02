//! Presentation helpers shared by the dashboard and `list`.

use std::cmp::Reverse;

use chrono::{DateTime, Utc};
use clap::ValueEnum;

use crate::model::{Agent, Status, SubAgent, Turn};
use crate::util;

/// What a working agent or sub-agent is doing right now, as far as its logs tell.
#[derive(Debug, Clone, PartialEq)]
pub enum Doing {
    /// Waiting on the model.
    Thinking,
    /// Running a tool: `name` as the agent calls it, `arg` its main argument.
    Tool {
        kind: ToolKind,
        name: String,
        arg: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Shell,
    Read,
    Edit,
    Search,
    Web,
    Agent,
    Other,
}

impl ToolKind {
    /// A stable name for other programs (`agent-boards stream`).
    pub fn name(self) -> &'static str {
        match self {
            ToolKind::Shell => "shell",
            ToolKind::Read => "read",
            ToolKind::Edit => "edit",
            ToolKind::Search => "search",
            ToolKind::Web => "web",
            ToolKind::Agent => "agent",
            ToolKind::Other => "other",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            ToolKind::Shell => "$",
            ToolKind::Read => "≡",
            ToolKind::Edit => "±",
            ToolKind::Search => "⌕",
            ToolKind::Web => "◎",
            ToolKind::Agent => "↳",
            ToolKind::Other => "▸",
        }
    }

    /// Guesses the kind from the words of a tool name (`run_shell_command`, `WebFetch`).
    pub fn of(name: &str) -> Self {
        let mut words: Vec<String> = Vec::new();
        let mut prev_lower = false;
        for c in name.chars() {
            if !c.is_alphanumeric() {
                prev_lower = false;
                words.push(String::new());
                continue;
            }
            if (c.is_uppercase() && prev_lower) || words.is_empty() {
                words.push(String::new());
            }
            prev_lower = c.is_lowercase();
            if let Some(w) = words.last_mut() {
                w.extend(c.to_lowercase());
            }
        }
        let has = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
        if has(&["todo", "plan"]) {
            ToolKind::Other
        } else if has(&["web", "fetch", "url", "browser", "http", "navigate"]) {
            ToolKind::Web
        } else if has(&["task", "agent", "subagent", "delegate", "spawn"]) {
            ToolKind::Agent
        } else if has(&[
            "bash", "shell", "exec", "command", "terminal", "run", "kill",
        ]) {
            ToolKind::Shell
        } else if has(&[
            "edit", "write", "patch", "replace", "insert", "create", "notebook", "delete", "move",
            "append",
        ]) {
            ToolKind::Edit
        } else if has(&["grep", "glob", "search", "find", "rg"]) {
            ToolKind::Search
        } else if has(&[
            "read", "view", "cat", "open", "list", "ls", "get", "show", "tree",
        ]) {
            ToolKind::Read
        } else {
            ToolKind::Other
        }
    }
}

/// A tool description as written by `util::describe_tool`: `Name: argument` or `Name`.
fn tool(desc: &str) -> Doing {
    let (name, arg) = match desc.split_once(": ") {
        Some((n, a)) => (n, Some(a.to_owned())),
        None => (desc, None),
    };
    Doing::Tool {
        kind: ToolKind::of(name),
        name: name.to_owned(),
        arg,
    }
}

/// For a working agent: thinking, or which tool it runs. `None` when the logs don't say.
pub fn doing(a: &Agent) -> Option<Doing> {
    if a.status != Status::Working {
        return None;
    }
    match &a.session.as_ref()?.turn {
        Turn::Tool(desc) => Some(tool(desc)),
        // A process started during this step is a command the agent is running.
        Turn::Thinking => match a.detail.as_deref().and_then(|d| d.strip_prefix("$ ")) {
            Some(cmd) => {
                let (prog, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
                Some(Doing::Tool {
                    kind: ToolKind::Shell,
                    name: prog.rsplit('/').next().unwrap_or(prog).to_owned(),
                    arg: Some(arg.to_owned()).filter(|a| !a.is_empty()),
                })
            }
            None => Some(Doing::Thinking),
        },
        _ => None,
    }
}

pub fn sub_doing(sub: &SubAgent) -> Option<Doing> {
    if !sub.running {
        return None;
    }
    match &sub.turn {
        Turn::Tool(desc) => Some(tool(desc)),
        Turn::Thinking => Some(Doing::Thinking),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Sort {
    /// Agents that need you first: input, waiting, failed, working, idle.
    #[default]
    Attention,
    /// Most recent session activity first.
    Recent,
    /// By agent, then attention.
    Agent,
    /// By project directory name.
    Project,
    /// Highest CPU use first.
    Cpu,
    /// Longest running first.
    Uptime,
}

impl Sort {
    pub fn next(self) -> Self {
        match self {
            Sort::Attention => Sort::Recent,
            Sort::Recent => Sort::Agent,
            Sort::Agent => Sort::Project,
            Sort::Project => Sort::Cpu,
            Sort::Cpu => Sort::Uptime,
            Sort::Uptime => Sort::Attention,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Sort::Attention => "attention",
            Sort::Recent => "recent",
            Sort::Agent => "agent",
            Sort::Project => "project",
            Sort::Cpu => "cpu",
            Sort::Uptime => "uptime",
        }
    }
}

pub fn sort(agents: &mut [&Agent], sort: Sort) {
    let recent = |a: &Agent| Reverse(a.last_activity().unwrap_or(a.started_at));
    match sort {
        Sort::Attention => agents.sort_by_key(|a| (a.status.rank(), recent(a), a.pid)),
        Sort::Recent => agents.sort_by_key(|a| (recent(a), a.pid)),
        Sort::Agent => agents.sort_by_key(|a| (a.kind, a.status.rank(), recent(a))),
        Sort::Project => agents.sort_by(|a, b| {
            a.project
                .to_lowercase()
                .cmp(&b.project.to_lowercase())
                .then(a.pid.cmp(&b.pid))
        }),
        Sort::Cpu => agents.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
        Sort::Uptime => agents.sort_by_key(|a| (a.started_at, a.pid)),
    }
}

pub fn status_counts(agents: &[Agent]) -> Vec<(Status, usize)> {
    Status::ALL
        .iter()
        .map(|s| (*s, agents.iter().filter(|a| a.status == *s).count()))
        .filter(|(_, n)| *n > 0)
        .collect()
}

pub fn ctx_cell(a: &Agent) -> String {
    let Some(s) = &a.session else {
        return "-".into();
    };
    if let Some(p) = s.context_percent() {
        return format!("{p:.0}%");
    }
    s.context_tokens
        .map(util::fmt_tokens)
        .unwrap_or_else(|| "-".into())
}

pub fn cpu_cell(cpu: f32) -> String {
    if cpu < 10.0 {
        format!("{cpu:.1}%")
    } else {
        format!("{cpu:.0}%")
    }
}

pub fn model_cell(a: &Agent) -> String {
    a.session
        .as_ref()
        .and_then(|s| s.model.clone())
        .unwrap_or_else(|| "-".into())
}

/// The free-text column: what the agent is doing, what it needs, or what the session is about.
pub fn activity_cell(a: &Agent) -> String {
    let subs = matches!(a.status, Status::Working | Status::Waiting | Status::Idle)
        .then(|| subagent_summary(a))
        .flatten();
    let text = subs.or_else(|| match a.status {
        Status::Input | Status::Working | Status::Failed => {
            a.detail.clone().or_else(|| a.title().map(str::to_owned))
        }
        _ => a.title().map(str::to_owned).or_else(|| a.detail.clone()),
    });
    text.map(|t| util::one_line(&t, 300)).unwrap_or_default()
}

/// `↳ Explore: Grep foo` or `↳ 3 sub-agents · Explore: Grep foo` while sub-agents run.
pub fn subagent_summary(a: &Agent) -> Option<String> {
    let s = a.session.as_ref()?;
    let running: Vec<&SubAgent> = s.running_subagents().collect();
    let first = running.first()?;
    let what = first
        .activity
        .as_deref()
        .or(first.task.as_deref())
        .unwrap_or("working");
    let head = match running.len() {
        1 => "↳ ".to_owned(),
        n => format!("↳ {n} sub-agents · "),
    };
    Some(format!("{head}{}: {what}", first.name))
}

pub fn last_cell(a: &Agent, now: DateTime<Utc>) -> String {
    util::fmt_ago(a.last_activity(), now)
}

/// When the agent's current state began: the step it is on while it works or needs you, else
/// its last activity.
pub fn since(a: &Agent) -> Option<DateTime<Utc>> {
    let s = a.session.as_ref();
    match a.status {
        Status::Working | Status::Input => s.and_then(|s| s.turn_since).or(a.last_activity()),
        _ => a.last_activity().or(s.and_then(|s| s.turn_since)),
    }
}

pub fn uptime_cell(a: &Agent, now: DateTime<Utc>) -> String {
    util::fmt_duration(now - a.started_at)
}
