//! Kiro CLI.
//!
//! * v3 chat (`kiro-cli --v3`): `~/.kiro/sessions/<workspace hash>/sess_<uuid>/` holds
//!   `.lock` (`{"pid", "started_at"}` of the process that owns the session), `session.json`
//!   (title, modelId, status) and `messages.jsonl` (turn, tool and approval events).
//!   Sub-agents appear there as `sub_agent_start` / `sub_agent_complete`; each one logs its
//!   own events to `sub-executions/<subSessionId>.jsonl`.
//! * Legacy chat: `<data dir>/kiro-cli/data.sqlite3`, table `conversations_v2` keyed by cwd.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;

use super::ProcCtx;
use crate::activity;
use crate::guard;
use crate::jsonl::Follower;
use crate::model::{
    SUBAGENT_LINGER_SECS, SUBAGENT_STALE_SECS, SessionInfo, SubAgent, ToolCall, Turn,
    sort_subagents,
};
use crate::util::{self, describe_tool, later, parse_ts, str_field};

pub struct Kiro {
    sessions_dir: PathBuf,
    db_path: Option<PathBuf>,
    logs: HashMap<PathBuf, Log>,
    sub_logs: HashMap<PathBuf, SubLog>,
}

struct Lock {
    dir: PathBuf,
    pid: u32,
    started: Option<DateTime<Utc>>,
}

struct Log {
    follower: Follower,
    state: State,
}

/// A sub-agent as announced in the parent's log.
#[derive(Clone)]
struct KiroSub {
    id: String,
    name: String,
    task: Option<String>,
    started: Option<DateTime<Utc>>,
    done: Option<DateTime<Utc>>,
    ok: bool,
}

/// What a running sub-agent did last, from its own `sub-executions` log.
struct SubLog {
    follower: Follower,
    last_ts: Option<DateTime<Utc>>,
    activity: Option<String>,
    /// Kiro logs a tool call only once it has finished, so a running tool shows as unknown.
    turn: Turn,
    /// Tool calls logged since the guard last took them.
    tools: Vec<ToolCall>,
}

/// Tool calls a log holds for the guard at most.
const TOOLS: usize = 500;

fn keep(tools: &mut Vec<ToolCall>, call: ToolCall) {
    tools.push(call);
    if tools.len() > TOOLS {
        tools.drain(..tools.len() - TOOLS);
    }
}

#[derive(Default)]
struct State {
    last_ts: Option<DateTime<Utc>>,
    turn: Turn,
    turn_since: Option<DateTime<Utc>>,
    in_turn: bool,
    pending: Vec<(String, String)>,
    interaction: Option<String>,
    turn_failed: bool,
    last_prompt: Option<String>,
    last_reply: Option<String>,
    reasoning_model: Option<String>,
    context_pct: Option<f64>,
    credits: f64,
    subs: Vec<KiroSub>,
    /// Tool calls logged since the guard last took them.
    tools: Vec<ToolCall>,
    /// What it did lately, for the logs layout.
    log: activity::Log,
}

impl Kiro {
    pub fn new() -> Self {
        Self {
            sessions_dir: util::home().join(".kiro").join("sessions"),
            db_path: dirs::data_local_dir().map(|d| d.join("kiro-cli").join("data.sqlite3")),
            logs: HashMap::new(),
            sub_logs: HashMap::new(),
        }
    }

    pub fn sessions(&mut self, procs: &[ProcCtx]) -> HashMap<u32, SessionInfo> {
        let mut out = HashMap::new();
        if procs.is_empty() {
            self.logs.clear();
            self.sub_logs.clear();
            return out;
        }
        let locks = self.locks();
        let mut live: HashSet<PathBuf> = HashSet::new();
        let mut sub_live: HashSet<PathBuf> = HashSet::new();
        for p in procs {
            let slack = Duration::seconds(60);
            let lock = locks
                .iter()
                .filter(|l| p.pids.contains(&l.pid))
                .filter(|l| l.started.is_none_or(|s| s + slack >= p.started))
                .max_by_key(|l| l.started);
            let info = match lock {
                Some(lock) => {
                    live.insert(lock.dir.clone());
                    Some(self.v3_session(&lock.dir, &mut sub_live))
                }
                None => p.cwd.and_then(|cwd| self.legacy_session(cwd, p.started)),
            };
            if let Some(info) = info {
                out.insert(p.pid, info);
            }
        }
        self.logs.retain(|dir, _| live.contains(dir));
        self.sub_logs.retain(|path, _| sub_live.contains(path));
        out
    }

    fn locks(&self) -> Vec<Lock> {
        let mut out = Vec::new();
        for workspace in util::read_dir(&self.sessions_dir) {
            for dir in util::read_dir(&workspace) {
                if !util::file_name(&dir).starts_with("sess_") {
                    continue;
                }
                let Ok(raw) = fs::read(dir.join(".lock")) else {
                    continue;
                };
                let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
                    continue;
                };
                let Some(pid) = v.get("pid").and_then(Value::as_u64) else {
                    continue;
                };
                out.push(Lock {
                    started: v.get("started_at").and_then(parse_ts),
                    pid: pid as u32,
                    dir,
                });
            }
        }
        out
    }

    fn v3_session(&mut self, dir: &Path, sub_live: &mut HashSet<PathBuf>) -> SessionInfo {
        let meta: Value = fs::read(dir.join("session.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or(Value::Null);
        let log = self.logs.entry(dir.to_path_buf()).or_insert_with(|| Log {
            follower: Follower::new(dir.join("messages.jsonl")),
            state: State::default(),
        });
        if let Ok(batch) = log.follower.poll() {
            if batch.reset {
                log.state = State::default();
            }
            for v in &batch.values {
                log.state.apply(v);
            }
        }
        let mut tools = std::mem::take(&mut log.state.tools);
        let entries = log.state.log.shared();
        let s = &log.state;

        let mut turn = s.turn.clone();
        if turn == Turn::Unknown {
            turn = match str_field(&meta, "status") {
                Some("in_progress") => Turn::Thinking,
                Some("failed") => Turn::Failed("last turn failed".into()),
                _ => Turn::Idle,
            };
        }
        let model = str_field(&meta, "modelId").map(|m| match (&s.reasoning_model, m) {
            (Some(actual), "auto") => format!("auto ({actual})"),
            _ => m.to_owned(),
        });
        let subagents = collect_subs(&mut self.sub_logs, dir, &s.subs, sub_live, &mut tools);
        SessionInfo {
            id: str_field(&meta, "id").map(str::to_owned),
            title: str_field(&meta, "title")
                .filter(|t| *t != "New Session")
                .map(str::to_owned),
            model: model.or_else(|| s.reasoning_model.clone()),
            log_path: Some(dir.join("messages.jsonl")),
            last_activity: later(s.last_ts, meta.get("lastModifiedAt").and_then(parse_ts)),
            turn,
            turn_since: s.turn_since,
            last_prompt: s.last_prompt.clone(),
            last_reply: s.last_reply.clone(),
            context_pct: s.context_pct,
            credits: (s.credits > 0.0).then_some(s.credits),
            subagents,
            tools,
            log: entries,
            ..Default::default()
        }
    }

    /// The pre-v3 chat keeps one row per (cwd, conversation) in SQLite.
    fn legacy_session(&self, cwd: &Path, started: DateTime<Utc>) -> Option<SessionInfo> {
        let db = self.db_path.as_ref().filter(|p| p.exists())?;
        let conn = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let row: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT conversation_id, value, updated_at FROM conversations_v2 \
                 WHERE key = ?1 ORDER BY updated_at DESC LIMIT 1",
                [cwd.to_string_lossy()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (id, value, updated_at) = row?;
        let updated = util::from_epoch_ms(updated_at)?;
        if updated + Duration::seconds(5) < started {
            return None;
        }
        let v: Value = serde_json::from_str(&value).unwrap_or(Value::Null);
        let model = v
            .get("model_info")
            .and_then(|m| str_field(m, "model_id"))
            .or_else(|| str_field(&v, "model"))
            .map(str::to_owned);
        Some(SessionInfo {
            id: Some(id),
            model,
            last_activity: Some(updated),
            turn: Turn::Unknown,
            ..Default::default()
        })
    }
}

impl State {
    fn apply(&mut self, v: &Value) {
        let ts = v.get("timestamp").and_then(parse_ts);
        self.last_ts = later(self.last_ts, ts);
        let p = &v["payload"];
        match str_field(p, "type") {
            Some("sub_agent_start") => {
                if let Some(id) = str_field(p, "subSessionId") {
                    self.subs.retain(|s| s.id != id);
                    // Long sessions start hundreds of sub-agents; old finished ones don't matter.
                    if self.subs.len() > 64 {
                        self.subs.drain(..self.subs.len() - 64);
                    }
                    let name = str_field(p, "subAgentName").unwrap_or("sub-agent");
                    let task = str_field(p, "explanation").or_else(|| str_field(p, "prompt"));
                    self.log.sub(
                        ts,
                        None,
                        &match task {
                            Some(t) => format!("{name}: {t}"),
                            None => name.to_owned(),
                        },
                    );
                    self.subs.push(KiroSub {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        task: task.map(str::to_owned),
                        started: ts,
                        done: None,
                        ok: true,
                    });
                }
            }
            Some("sub_agent_complete") => {
                if let Some(id) = str_field(p, "subSessionId")
                    && let Some(sub) = self.subs.iter_mut().find(|s| s.id == id)
                {
                    sub.done = ts.or_else(|| Some(Utc::now()));
                    sub.ok = str_field(p, "status").is_none_or(|s| s == "success");
                    self.log.sub(ts, Some(sub.ok), &sub.name);
                }
            }
            Some("turn_start") => {
                self.turn = Turn::Thinking;
                self.turn_since = ts;
                self.in_turn = true;
                self.pending.clear();
                self.interaction = None;
                self.turn_failed = false;
            }
            Some("turn_end") => {
                let failed = self.turn_failed || str_field(p, "stopReason") == Some("error");
                if failed {
                    self.log.error(ts, "turn ended with an error");
                }
                self.turn = if failed {
                    Turn::Failed("turn ended with an error".into())
                } else {
                    Turn::Idle
                };
                self.turn_since = ts;
                self.in_turn = false;
                self.pending.clear();
                self.interaction = None;
            }
            // Kiro writes tool_call and tool_result together once the tool has finished.
            Some("tool_call") => {
                let id = str_field(p, "toolCallId").unwrap_or_default().to_owned();
                if !self.pending.iter().any(|(pid, _)| *pid == id) {
                    let name = str_field(p, "toolName")
                        .or_else(|| str_field(p, "title"))
                        .unwrap_or("tool");
                    keep(&mut self.tools, guard::call(&id, ts, name, p.get("args")));
                    let desc = describe_tool(name, p.get("args"));
                    self.log.tool(ts, &id, &desc);
                    self.pending.push((id, desc));
                }
                self.sync(ts);
            }
            Some("tool_result") => {
                if let Some(id) = str_field(p, "toolCallId") {
                    self.pending.retain(|(pid, _)| pid != id);
                    let ok = p.get("success").and_then(Value::as_bool) != Some(false)
                        && str_field(p, "status") != Some("failed");
                    self.log.ended(id, ts, ok);
                }
                self.sync(ts);
            }
            Some("pending_interaction") => {
                let kind = str_field(p, "interactionType").unwrap_or("input");
                let kind = if kind == "tool_approval" {
                    "approve"
                } else {
                    kind
                };
                let what = match str_field(p, "question") {
                    Some(q) => format!("{kind}: {}", util::one_line(q, 100)),
                    None => kind.to_owned(),
                };
                self.log.asks(ts, &what);
                self.interaction = Some(what);
                self.sync(ts);
            }
            Some("interaction_resolved") => {
                self.interaction = None;
                self.sync(ts);
            }
            Some("user") => {
                if let Some(c) = str_field(p, "content") {
                    self.log.prompt(ts, c);
                    self.last_prompt = Some(c.to_owned());
                }
            }
            Some("assistant") => {
                if let Some(m) = str_field(p, "reasoningModelId") {
                    self.reasoning_model = Some(m.trim_start_matches("qdev::").to_owned());
                }
                if str_field(p, "operationType") != Some("Reasoning")
                    && let Some(c) = str_field(p, "content")
                {
                    self.log.reply(ts, c);
                    self.last_reply = Some(c.to_owned());
                }
            }
            Some("usage_summary") => {
                if let Some(turns) = p.get("promptTurnSummaries").and_then(Value::as_array) {
                    self.credits += turns
                        .iter()
                        .filter_map(|t| t.get("usage")?.as_f64())
                        .sum::<f64>();
                }
                if str_field(p, "status") == Some("failed") {
                    self.turn_failed = true;
                }
            }
            Some("session_metadata") if str_field(p, "key") == Some("contextUsage") => {
                if let Some(pct) = p["value"]["usagePercentage"].as_f64() {
                    self.context_pct = Some(pct);
                }
            }
            _ => {}
        }
    }

    /// Recomputes the in-turn state after a tool or interaction event.
    fn sync(&mut self, ts: Option<DateTime<Utc>>) {
        if !self.in_turn && self.interaction.is_none() {
            return;
        }
        self.turn = if let Some(q) = &self.interaction {
            Turn::Input(q.clone())
        } else if let Some((_, desc)) = self.pending.last() {
            Turn::Tool(desc.clone())
        } else {
            Turn::Thinking
        };
        self.turn_since = ts;
    }
}

/// Running sub-agents (with what they did last) plus the ones that finished a moment ago.
/// The tool calls of running ones go to `calls`.
fn collect_subs(
    sub_logs: &mut HashMap<PathBuf, SubLog>,
    dir: &Path,
    subs: &[KiroSub],
    live: &mut HashSet<PathBuf>,
    calls: &mut Vec<ToolCall>,
) -> Vec<SubAgent> {
    let now = Utc::now();
    let mut out = Vec::new();
    for s in subs {
        if let Some(done) = s.done {
            if (now - done).num_seconds() <= SUBAGENT_LINGER_SECS {
                out.push(SubAgent {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    task: s.task.clone(),
                    running: false,
                    failed: !s.ok,
                    activity: Some(if s.ok { "done" } else { "failed" }.to_owned()),
                    turn: Turn::Idle,
                    started_at: s.started,
                    last_activity: Some(done),
                });
            }
            continue;
        }
        let path = dir.join("sub-executions").join(format!("{}.jsonl", s.id));
        live.insert(path.clone());
        let log = sub_logs.entry(path.clone()).or_insert_with(|| SubLog {
            follower: Follower::new(&path),
            last_ts: None,
            activity: None,
            turn: Turn::Unknown,
            tools: Vec::new(),
        });
        log.refresh();
        calls.extend(std::mem::take(&mut log.tools).into_iter().map(|mut c| {
            c.by = Some(s.name.clone());
            c
        }));
        let last = later(log.last_ts, s.started);
        // No completion event and silent for a long time: the parent probably died mid-run.
        if last.is_some_and(|t| (now - t).num_seconds() > SUBAGENT_STALE_SECS) {
            continue;
        }
        out.push(SubAgent {
            id: s.id.clone(),
            name: s.name.clone(),
            task: s.task.clone(),
            running: true,
            failed: false,
            activity: log.activity.clone().or_else(|| Some("starting…".into())),
            turn: log.turn.clone(),
            started_at: s.started,
            last_activity: last,
        });
    }
    sort_subagents(&mut out);
    out
}

impl SubLog {
    fn refresh(&mut self) {
        let Ok(batch) = self.follower.poll() else {
            return;
        };
        for v in &batch.values {
            let ts = v.get("timestamp").and_then(parse_ts);
            self.last_ts = later(self.last_ts, ts);
            let p = &v["payload"];
            match str_field(p, "type") {
                Some("tool_call") => {
                    let name = str_field(p, "toolName")
                        .or_else(|| str_field(p, "title"))
                        .unwrap_or("tool");
                    if name != "subagent_response" {
                        let id = str_field(p, "toolCallId").unwrap_or_default();
                        keep(&mut self.tools, guard::call(id, ts, name, p.get("args")));
                        self.activity = Some(describe_tool(name, p.get("args")));
                        self.turn = Turn::Unknown;
                    }
                }
                Some("assistant") => {
                    self.activity = Some("thinking…".into());
                    self.turn = Turn::Thinking;
                }
                Some("pending_interaction") => {
                    self.activity = Some("waiting for approval".into());
                    self.turn = Turn::Input("waiting for approval".into());
                }
                Some("interaction_resolved") => self.turn = Turn::Unknown,
                _ => {}
            }
        }
    }
}
