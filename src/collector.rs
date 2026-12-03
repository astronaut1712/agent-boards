//! Builds a snapshot: scan processes, detect agents, read their sessions, decide status.

use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};

use crate::guard::Guard;
use crate::model::{Agent, AgentKind, ChildProc, SessionInfo, Status, Turn};
use crate::names;
use crate::process::{self, Detected, ProcInfo, Scanner};
use crate::providers::{
    ProcCtx, antigravity::Antigravity, claude::Claude, codex::Codex, gemini::Gemini, kiro::Kiro,
};
use crate::util;

#[derive(Debug, Clone)]
pub struct Options {
    /// Only these agents; empty means all.
    pub kinds: Vec<AgentKind>,
    /// How long after a finished turn an agent still counts as "waiting" rather than "idle".
    pub idle_after: Duration,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub agents: Vec<Agent>,
    pub taken_at: DateTime<Utc>,
    /// A guard settings file that couldn't be read.
    pub guard_error: Option<String>,
}

pub struct Collector {
    opts: Options,
    scanner: Scanner,
    claude: Claude,
    codex: Codex,
    kiro: Kiro,
    gemini: Gemini,
    agy: Antigravity,
    guard: Guard,
}

/// Processes started this long after the agent are its tool runs and jobs, not its runtime.
const HELPER_WINDOW_SECS: u64 = 10;

impl Collector {
    pub fn new(opts: Options) -> Self {
        Self {
            opts,
            scanner: Scanner::new(),
            claude: Claude::new(),
            codex: Codex::new(),
            kiro: Kiro::new(),
            gemini: Gemini::new(),
            agy: Antigravity::new(),
            guard: Guard::new(),
        }
    }

    /// Takes a first CPU sample; call `collect` at least `sysinfo::MINIMUM_CPU_UPDATE_INTERVAL` later.
    pub fn prime(&mut self) {
        self.scanner.refresh();
    }

    pub fn collect(&mut self) -> Snapshot {
        let now = Utc::now();
        let procs = self.scanner.scan();
        let mut detected = process::detect(&procs);
        if !self.opts.kinds.is_empty() {
            detected.retain(|d| self.opts.kinds.contains(&d.kind));
        }

        let ctxs: Vec<(AgentKind, ProcCtx)> = detected
            .iter()
            .map(|d| {
                let root = &procs[&d.root];
                let ctx = ProcCtx {
                    pid: d.root,
                    pids: &d.members,
                    cwd: root.cwd.as_deref(),
                    started: util::from_epoch_secs(root.start_time),
                    args: &root.cmd,
                };
                (d.kind, ctx)
            })
            .collect();
        let of_kind = |kind: AgentKind| -> Vec<ProcCtx> {
            ctxs.iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, c)| c.clone())
                .collect()
        };

        let mut sessions: HashMap<u32, SessionInfo> = HashMap::new();
        sessions.extend(self.claude.sessions(&of_kind(AgentKind::Claude)));
        sessions.extend(self.codex.sessions(&of_kind(AgentKind::Codex)));
        sessions.extend(self.kiro.sessions(&of_kind(AgentKind::Kiro)));
        sessions.extend(self.gemini.sessions(&of_kind(AgentKind::Gemini)));
        sessions.extend(self.agy.sessions(&of_kind(AgentKind::Antigravity)));

        let mut agents: Vec<Agent> = detected
            .iter()
            .filter_map(|d| {
                let session = sessions.remove(&d.root);
                // An editor's Codex app server with no thread open has no session to show.
                let server = process::app_server(&procs[&d.root].cmd);
                if d.kind == AgentKind::Codex && server && session.is_none() {
                    return None;
                }
                Some(build_agent(d, &procs, session, now, self.opts.idle_after))
            })
            .collect();
        names::apply(&mut agents);
        self.guard.check(&mut agents, &procs);
        Snapshot {
            agents,
            taken_at: now,
            guard_error: self.guard.error.clone(),
        }
    }
}

fn build_agent(
    d: &Detected,
    procs: &HashMap<u32, ProcInfo>,
    session: Option<SessionInfo>,
    now: DateTime<Utc>,
    idle_after: Duration,
) -> Agent {
    let root = &procs[&d.root];
    let members: Vec<&ProcInfo> = d.members.iter().filter_map(|pid| procs.get(pid)).collect();
    let mut children: Vec<ChildProc> = members
        .iter()
        .filter(|p| p.pid != d.root && p.start_time > root.start_time + HELPER_WINDOW_SECS)
        .map(|p| ChildProc {
            pid: p.pid,
            name: p.name.clone(),
            command: util::one_line(&p.command_line(), 200),
            started_at: util::from_epoch_secs(p.start_time),
            cpu: p.cpu,
        })
        .collect();
    // Newest first; processes started in the same second (a pipeline) keep a stable order.
    children.sort_by_key(|c| (Reverse(c.started_at), c.pid));
    let cpu: f32 = members.iter().map(|p| p.cpu).sum();
    let (status, detail) = resolve(session.as_ref(), &children, cpu, now, idle_after);
    let cwd = session
        .as_ref()
        .and_then(|s| s.cwd.clone())
        .or_else(|| root.cwd.clone());
    Agent {
        kind: d.kind,
        pid: d.root,
        status,
        detail,
        project: util::project_name(cwd.as_deref()),
        cwd,
        label: None,
        command: util::one_line(&root.command_line(), 300),
        started_at: util::from_epoch_secs(root.start_time),
        cpu,
        memory: members.iter().map(|p| p.memory).sum(),
        process_count: members.len(),
        children,
        parent_agent: d.parent,
        session,
        modes: Vec::new(),
        guard: Vec::new(),
        editor: d.editor.clone(),
    }
}

/// Combines what the session log says with what the process tree is doing.
fn resolve(
    session: Option<&SessionInfo>,
    children: &[ChildProc],
    cpu: f32,
    now: DateTime<Utc>,
    idle_after: Duration,
) -> (Status, Option<String>) {
    let busy_cpu = || {
        if cpu >= 5.0 {
            Status::Working
        } else {
            Status::Running
        }
    };
    let Some(s) = session else {
        return (busy_cpu(), None);
    };
    let since = s.turn_since.or(s.last_activity);
    // A process started during the current step is the command being run right now.
    let active_child = children
        .iter()
        .find(|c| since.is_none_or(|t| c.started_at + Duration::seconds(2) >= t));
    let recent = |t: Option<DateTime<Utc>>| t.is_some_and(|t| now - t <= idle_after);

    match &s.turn {
        Turn::Input(what) => (Status::Input, Some(what.clone())),
        Turn::Failed(msg) => {
            let status = if recent(s.last_activity) {
                Status::Failed
            } else {
                Status::Idle
            };
            (status, Some(util::one_line(msg, 160)))
        }
        Turn::Tool(desc) => {
            let stalled = since.is_some_and(|t| now - t > Duration::seconds(8));
            if s.infer_approval && stalled && active_child.is_none() && cpu < 1.0 {
                (Status::Input, Some(format!("approval? {desc}")))
            } else {
                (Status::Working, Some(desc.clone()))
            }
        }
        Turn::Thinking => {
            let detail = match active_child {
                Some(c) => format!("$ {}", c.command),
                None => "thinking…".to_owned(),
            };
            (Status::Working, Some(detail))
        }
        Turn::Idle => {
            let status = if recent(s.last_activity) {
                Status::Waiting
            } else {
                Status::Idle
            };
            (status, None)
        }
        Turn::Unknown => (busy_cpu(), None),
    }
}
