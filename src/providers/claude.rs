//! Claude Code.
//!
//! * `~/.claude/sessions/<pid>.json` — live registry written by Claude Code 2.x:
//!   session id, cwd and `status` (`busy` | `idle` | `waiting` + `waitingFor`).
//! * `~/.claude/projects/<cwd with non-alphanumerics as '-'>/<session-id>.jsonl` — transcript.
//! * `~/.claude/projects/<…>/<session-id>/subagents/agent-<id>.{jsonl,meta.json}` — one
//!   transcript per sub-agent (Agent tool, forked skills); the meta file says when it finished.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{Candidate, ProcCtx, assign_by_time, by_cwd};
use crate::activity::Log;
use crate::guard;
use crate::jsonl::Follower;
use crate::model::{
    SUBAGENT_LINGER_SECS, SUBAGENT_STALE_SECS, SessionInfo, SubAgent, ToolCall, Turn,
    sort_subagents,
};
use crate::util::{self, content_text, describe_tool, later, parse_ts, str_field};

pub struct Claude {
    root: PathBuf,
    transcripts: HashMap<PathBuf, Transcript>,
    located: HashMap<String, PathBuf>,
    metas: HashMap<PathBuf, (Option<SystemTime>, Value)>,
}

struct Transcript {
    follower: Follower,
    state: State,
}

#[derive(Default)]
struct State {
    session_id: Option<String>,
    ai_title: Option<String>,
    summary: Option<String>,
    last_prompt: Option<String>,
    last_reply: Option<String>,
    model: Option<String>,
    git_branch: Option<String>,
    version: Option<String>,
    last_ts: Option<DateTime<Utc>>,
    turn: Turn,
    turn_since: Option<DateTime<Utc>>,
    /// Tool calls without a result yet: (tool_use_id, description).
    pending: Vec<(String, String)>,
    context_tokens: Option<u64>,
    /// This transcript belongs to a sub-agent (every line is marked as sidechain).
    subagent: bool,
    /// The latest `permissionMode` (`default`, `auto`, `acceptEdits`, `bypassPermissions`...).
    permission_mode: Option<String>,
    /// Tool calls logged since the guard last took them.
    tools: Vec<ToolCall>,
    /// What it did lately, for the logs layout.
    log: Log,
}

/// Tool calls a transcript holds for the guard at most; a first read of a long one has more.
const TOOLS: usize = 500;

struct Registry {
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    status: Option<String>,
    waiting_for: Option<String>,
    version: Option<String>,
    status_updated_at: Option<DateTime<Utc>>,
}

impl Claude {
    pub fn new() -> Self {
        Self {
            root: util::env_dir("CLAUDE_CONFIG_DIR", ".claude"),
            transcripts: HashMap::new(),
            located: HashMap::new(),
            metas: HashMap::new(),
        }
    }

    pub fn sessions(&mut self, procs: &[ProcCtx]) -> HashMap<u32, SessionInfo> {
        let mut registries: HashMap<u32, Registry> = HashMap::new();
        let mut paths: HashMap<u32, PathBuf> = HashMap::new();
        let mut unresolved: Vec<ProcCtx> = Vec::new();

        for p in procs {
            let reg = p
                .pids
                .iter()
                .find_map(|pid| self.read_registry(*pid, p.started));
            let path = reg.as_ref().and_then(|r| {
                let id = r.session_id.as_deref()?;
                let cwd = r.cwd.as_deref().or(p.cwd)?;
                self.locate(cwd, id)
            });
            match path {
                Some(path) => {
                    paths.insert(p.pid, path);
                }
                None => unresolved.push(p.clone()),
            }
            if let Some(reg) = reg {
                registries.insert(p.pid, reg);
            }
        }

        // Older Claude Code versions have no registry: match transcripts by directory and time.
        for (cwd, group) in by_cwd(&unresolved) {
            let dir = self.root.join("projects").join(sanitize(cwd));
            let items: Vec<Candidate<PathBuf>> = util::read_dir(&dir)
                .into_iter()
                .filter(|f| f.extension().is_some_and(|e| e == "jsonl"))
                .filter_map(|f| {
                    let meta = fs::metadata(&f).ok()?;
                    let modified = util::from_system_time(meta.modified().ok()?);
                    let created = meta
                        .created()
                        .map(util::from_system_time)
                        .unwrap_or(modified);
                    Some(Candidate {
                        key: f,
                        created,
                        modified,
                    })
                })
                .collect();
            let starts: Vec<(u32, DateTime<Utc>)> =
                group.iter().map(|p| (p.pid, p.started)).collect();
            paths.extend(assign_by_time(&starts, &items));
        }

        for path in paths.values() {
            self.transcripts
                .entry(path.clone())
                .or_insert_with(|| Transcript::new(path, false))
                .refresh();
        }

        let mut out = HashMap::new();
        for p in procs {
            let registry = registries.get(&p.pid);
            let path = paths.get(&p.pid);
            let state = path
                .and_then(|path| self.transcripts.get_mut(path))
                .map(|t| &mut t.state);
            if state.is_some() || registry.is_some() {
                out.insert(p.pid, build_info(state, registry, path));
            }
        }

        let now = Utc::now();
        let mut live: HashSet<PathBuf> = paths.values().cloned().collect();
        let mut metas_seen: HashSet<PathBuf> = HashSet::new();
        for (pid, path) in &paths {
            let mut calls = Vec::new();
            let subs = self.subagents(path, now, &mut live, &mut metas_seen, &mut calls);
            if let Some(info) = out.get_mut(pid) {
                info.subagents = subs;
                info.tools.extend(calls);
            }
        }
        self.transcripts.retain(|path, _| live.contains(path));
        self.metas.retain(|path, _| metas_seen.contains(path));
        out
    }

    /// Sub-agents of a session: `<project>/<session-id>/subagents/agent-*.{jsonl,meta.json}`.
    /// The tool calls of running ones go to `calls`.
    fn subagents(
        &mut self,
        main: &Path,
        now: DateTime<Utc>,
        live: &mut HashSet<PathBuf>,
        metas_seen: &mut HashSet<PathBuf>,
        calls: &mut Vec<ToolCall>,
    ) -> Vec<SubAgent> {
        let dir = main.with_extension("").join("subagents");
        let mut out = Vec::new();
        for meta_path in util::read_dir(&dir) {
            let file = util::file_name(&meta_path);
            let Some(stem) = file.strip_suffix(".meta.json") else {
                continue;
            };
            let log = dir.join(format!("{stem}.jsonl"));
            let Some(modified) = util::mtime(&log) else {
                continue;
            };
            metas_seen.insert(meta_path.clone());
            let meta = self.meta(&meta_path);
            let finished = meta
                .get("finished")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let age = (now - modified).num_seconds();
            let running = !finished && age <= SUBAGENT_STALE_SECS;
            let lingering = finished && age <= SUBAGENT_LINGER_SECS;
            if !running && !lingering {
                continue;
            }
            let mut activity = Some("done".to_owned());
            let mut turn = Turn::Idle;
            let mut last = Some(modified);
            let name = str_field(&meta, "name")
                .or_else(|| str_field(&meta, "agentType"))
                .unwrap_or("agent")
                .to_owned();
            if running {
                live.insert(log.clone());
                let t = self
                    .transcripts
                    .entry(log.clone())
                    .or_insert_with(|| Transcript::new(&log, true));
                t.refresh();
                activity = t.state.turn.describe();
                turn = t.state.turn.clone();
                last = later(t.state.last_ts, last);
                calls.extend(std::mem::take(&mut t.state.tools).into_iter().map(|mut c| {
                    c.by = Some(name.clone());
                    c
                }));
            }
            out.push(SubAgent {
                id: stem.trim_start_matches("agent-").to_owned(),
                name,
                task: str_field(&meta, "description").map(str::to_owned),
                running,
                failed: false,
                activity,
                turn,
                started_at: None,
                last_activity: last,
            });
        }
        sort_subagents(&mut out);
        out
    }

    fn meta(&mut self, path: &Path) -> Value {
        let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((m, v)) = self.metas.get(path)
            && *m == modified
        {
            return v.clone();
        }
        let v: Value = fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or(Value::Null);
        self.metas.insert(path.to_path_buf(), (modified, v.clone()));
        v
    }

    fn read_registry(&self, pid: u32, started: DateTime<Utc>) -> Option<Registry> {
        let raw = fs::read(self.root.join("sessions").join(format!("{pid}.json"))).ok()?;
        let v: Value = serde_json::from_slice(&raw).ok()?;
        // Guard against a stale file left behind by an earlier process with a recycled PID.
        if let Some(reg_start) = v.get("startedAt").and_then(parse_ts)
            && (reg_start - started).num_seconds().abs() > 300
        {
            return None;
        }
        Some(Registry {
            session_id: str_field(&v, "sessionId").map(str::to_owned),
            cwd: str_field(&v, "cwd").map(PathBuf::from),
            status: str_field(&v, "status").map(str::to_owned),
            waiting_for: str_field(&v, "waitingFor").map(str::to_owned),
            version: str_field(&v, "version").map(str::to_owned),
            status_updated_at: v
                .get("statusUpdatedAt")
                .or_else(|| v.get("updatedAt"))
                .and_then(parse_ts),
        })
    }

    fn locate(&mut self, cwd: &Path, session_id: &str) -> Option<PathBuf> {
        if let Some(p) = self.located.get(session_id)
            && p.exists()
        {
            return Some(p.clone());
        }
        let file = format!("{session_id}.jsonl");
        let direct = self.root.join("projects").join(sanitize(cwd)).join(&file);
        let found = if direct.exists() {
            Some(direct)
        } else {
            // Long paths get a hashed directory name; search instead of re-implementing it.
            util::read_dir(&self.root.join("projects"))
                .into_iter()
                .map(|d| d.join(&file))
                .find(|p| p.exists())
        }?;
        self.located.insert(session_id.to_owned(), found.clone());
        Some(found)
    }
}

/// Claude Code's project directory naming: every non-alphanumeric character becomes '-'.
fn sanitize(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn build_info(
    state: Option<&mut State>,
    reg: Option<&Registry>,
    path: Option<&PathBuf>,
) -> SessionInfo {
    let mut empty = State::default();
    let s = state.unwrap_or(&mut empty);
    let tools = std::mem::take(&mut s.tools);
    let log = s.log.shared();
    let s = &*s;
    let mut turn = s.turn.clone();
    let mut turn_since = s.turn_since;
    // The registry is the live UI state; the transcript only fills in details.
    if let Some(reg) = reg {
        match reg.status.as_deref() {
            Some("waiting") => {
                turn = Turn::Input(
                    reg.waiting_for
                        .clone()
                        .unwrap_or_else(|| "input needed".into()),
                );
                turn_since = reg.status_updated_at;
            }
            Some("busy") => {
                if !matches!(turn, Turn::Thinking | Turn::Tool(_)) {
                    turn = Turn::Thinking;
                    turn_since = reg.status_updated_at;
                }
            }
            Some("idle") => {
                if !matches!(turn, Turn::Failed(_) | Turn::Idle) {
                    turn = Turn::Idle;
                    turn_since = reg.status_updated_at;
                }
            }
            _ => {}
        }
    }
    SessionInfo {
        id: reg
            .and_then(|r| r.session_id.clone())
            .or_else(|| s.session_id.clone()),
        title: s.ai_title.clone().or_else(|| s.summary.clone()),
        model: s.model.clone(),
        version: s
            .version
            .clone()
            .or_else(|| reg.and_then(|r| r.version.clone())),
        git_branch: s.git_branch.clone(),
        log_path: path.cloned(),
        last_activity: later(s.last_ts, reg.and_then(|r| r.status_updated_at)),
        turn,
        turn_since,
        last_prompt: s.last_prompt.clone(),
        last_reply: s.last_reply.clone(),
        context_tokens: s.context_tokens,
        modes: s.permission_mode.iter().cloned().collect(),
        tools,
        log,
        ..Default::default()
    }
}

impl Transcript {
    fn new(path: &Path, subagent: bool) -> Self {
        Self {
            follower: Follower::new(path),
            state: State {
                subagent,
                ..State::default()
            },
        }
    }

    fn refresh(&mut self) {
        let Ok(batch) = self.follower.poll() else {
            return;
        };
        if batch.reset {
            self.state = State {
                subagent: self.state.subagent,
                ..State::default()
            };
        }
        for v in &batch.values {
            self.state.apply(v);
        }
    }
}

const INTERRUPTED: &str = "[Request interrupted by user";

/// Slash-command echoes and bash-mode output are logged as user messages but start no turn.
fn is_local_echo(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<command-")
        || t.starts_with("<local-command")
        || t.starts_with("<bash-")
        || t.starts_with("Caveat:")
}

impl State {
    fn apply(&mut self, v: &Value) {
        let ts = v.get("timestamp").and_then(parse_ts);
        self.last_ts = later(self.last_ts, ts);
        if let Some(b) = str_field(v, "gitBranch") {
            self.git_branch = Some(b.to_owned());
        }
        if let Some(ver) = str_field(v, "version") {
            self.version = Some(ver.to_owned());
        }
        if let Some(id) = str_field(v, "sessionId") {
            self.session_id = Some(id.to_owned());
        }
        if let Some(m) = str_field(v, "permissionMode") {
            self.permission_mode = Some(m.to_owned());
        }
        // A sub-agent transcript is all sidechain; there it is the main line.
        let sidechain = !self.subagent
            && v.get("isSidechain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if str_field(v, "type") == Some("assistant") {
            self.record_tools(v, ts, sidechain);
        }
        match str_field(v, "type") {
            Some("ai-title") => self.ai_title = str_field(v, "aiTitle").map(str::to_owned),
            Some("summary") => self.summary = str_field(v, "summary").map(str::to_owned),
            Some("last-prompt") => {
                if let Some(p) = str_field(v, "lastPrompt") {
                    self.last_prompt = Some(p.to_owned());
                }
            }
            Some("user") if !sidechain => self.on_user(v, ts),
            Some("assistant") if !sidechain => self.on_assistant(v, ts),
            Some("system") if !sidechain && str_field(v, "subtype") == Some("turn_duration") => {
                self.finish_turn(ts)
            }
            _ => {}
        }
    }

    fn finish_turn(&mut self, ts: Option<DateTime<Utc>>) {
        if !matches!(self.turn, Turn::Failed(_)) {
            self.turn = Turn::Idle;
        }
        self.turn_since = ts;
        self.pending.clear();
    }

    /// Keeps the tool calls of an assistant message for the guard; inline sub-agent messages
    /// (sidechain) count too.
    fn record_tools(&mut self, v: &Value, ts: Option<DateTime<Utc>>, sidechain: bool) {
        let Value::Array(blocks) = &v["message"]["content"] else {
            return;
        };
        for b in blocks
            .iter()
            .filter(|b| str_field(b, "type") == Some("tool_use"))
        {
            let id = str_field(b, "id").unwrap_or_default();
            let name = str_field(b, "name").unwrap_or("tool");
            let mut call = guard::call(id, ts, name, b.get("input"));
            call.branch = str_field(v, "gitBranch").map(str::to_owned);
            if sidechain {
                call.by = Some("sub-agent".into());
            }
            self.tools.push(call);
        }
        if self.tools.len() > TOOLS {
            self.tools.drain(..self.tools.len() - TOOLS);
        }
    }

    fn in_flight(&mut self, ts: Option<DateTime<Utc>>) {
        self.turn = match self.pending.last() {
            Some((_, desc)) => Turn::Tool(desc.clone()),
            None => Turn::Thinking,
        };
        self.turn_since = ts;
    }

    fn on_user(&mut self, v: &Value, ts: Option<DateTime<Utc>>) {
        if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let content = &v["message"]["content"];
        let mut had_result = false;
        if let Value::Array(blocks) = content {
            for b in blocks
                .iter()
                .filter(|b| str_field(b, "type") == Some("tool_result"))
            {
                had_result = true;
                if let Some(id) = str_field(b, "tool_use_id") {
                    self.pending.retain(|(pending_id, _)| pending_id != id);
                    let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
                    self.log.ended(id, ts, !failed);
                }
            }
        }
        match content_text(content) {
            Some(t) if t.trim_start().starts_with(INTERRUPTED) => {
                self.log.error(ts, "interrupted");
                self.turn = Turn::Idle;
                self.turn_since = ts;
                self.pending.clear();
                return;
            }
            Some(t) if is_local_echo(&t) => return,
            Some(t) if !had_result => {
                // A new prompt starts a new turn.
                self.log.prompt(ts, &t);
                self.last_prompt = Some(t);
                self.pending.clear();
            }
            None if !had_result => return,
            _ => {}
        }
        self.in_flight(ts);
    }

    fn on_assistant(&mut self, v: &Value, ts: Option<DateTime<Utc>>) {
        let msg = &v["message"];
        if let Some(m) = str_field(msg, "model")
            && m != "<synthetic>"
        {
            self.model = Some(m.to_owned());
        }
        if let Some(u) = msg.get("usage") {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            let total =
                n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
            if total > 0 {
                self.context_tokens = Some(total);
            }
        }
        if v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
            let text = content_text(&msg["content"]).unwrap_or_else(|| "API error".into());
            self.log.error(ts, &text);
            self.turn = Turn::Failed(text);
            self.turn_since = ts;
            self.pending.clear();
            return;
        }
        // A regular reply means any earlier error was recovered from.
        if matches!(self.turn, Turn::Failed(_)) {
            self.turn = Turn::Thinking;
        }
        if let Value::Array(blocks) = &msg["content"] {
            for b in blocks {
                match str_field(b, "type") {
                    Some("text") => {
                        if let Some(t) = str_field(b, "text").filter(|t| !t.trim().is_empty()) {
                            self.log.reply(ts, t);
                            self.last_reply = Some(t.to_owned());
                        }
                    }
                    Some("tool_use") => {
                        let id = str_field(b, "id").unwrap_or_default().to_owned();
                        let name = str_field(b, "name").unwrap_or("tool");
                        let desc = describe_tool(name, b.get("input"));
                        self.log.tool(ts, &id, &desc);
                        self.pending.push((id, desc));
                    }
                    _ => {}
                }
            }
        }
        match str_field(msg, "stop_reason") {
            Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal") => self.finish_turn(ts),
            _ => self.in_flight(ts),
        }
    }
}
