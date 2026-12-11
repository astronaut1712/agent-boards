//! Codex CLI.
//!
//! * `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<local time>-<thread id>.jsonl` — one file per
//!   thread. The first line is `session_meta` (id, cwd, cli_version, git); then `turn_context`,
//!   `event_msg` (task_started / task_complete / token_count / ...) and `response_item` records.
//!   Sub-agent threads (spawned agents, auto-review "guardian") have their own rollout whose
//!   `session_meta` carries `parent_thread_id` / `source.subagent`.
//! * `$CODEX_HOME/session_index.jsonl` — thread names.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde_json::Value;

use super::{Candidate, ProcCtx, assign_by_time, by_cwd};
use crate::activity::Log;
use crate::guard;
use crate::jsonl::{Follower, first_line};
use crate::model::{
    SUBAGENT_LINGER_SECS, SUBAGENT_STALE_SECS, SessionInfo, SubAgent, ToolCall, Turn,
    sort_subagents,
};
use crate::process;
use crate::util::{self, content_text, describe_tool, later, parse_ts, str_field};

pub struct Codex {
    home: PathBuf,
    metas: HashMap<PathBuf, Option<Meta>>,
    rollouts: HashMap<PathBuf, Rollout>,
    index: Follower,
    names: HashMap<String, String>,
}

#[derive(Clone)]
struct Meta {
    id: Option<String>,
    cwd: Option<PathBuf>,
    created: Option<DateTime<Utc>>,
    /// Thread spawned by another thread (sub-agent, auto-review).
    is_sub: bool,
    parent: Option<String>,
    sub_name: Option<String>,
}

struct Rollout {
    follower: Follower,
    state: State,
}

#[derive(Default)]
struct State {
    id: Option<String>,
    /// The folder the thread works in.
    cwd: Option<PathBuf>,
    version: Option<String>,
    git_branch: Option<String>,
    model: Option<String>,
    approval_policy: Option<String>,
    last_ts: Option<DateTime<Utc>>,
    turn: Turn,
    turn_since: Option<DateTime<Utc>>,
    pending: Vec<(String, String)>,
    last_prompt: Option<String>,
    last_reply: Option<String>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    total_tokens: Option<u64>,
    /// `read-only`, `workspace-write` or `danger-full-access`.
    sandbox: Option<String>,
    /// Tool calls logged since the guard last took them.
    tools: Vec<ToolCall>,
    /// What it did lately, for the logs layout.
    log: Log,
    /// The rollout has `item_completed` records for commands, file changes and MCP calls;
    /// the raw function calls then only repeat them.
    structured: bool,
}

/// Tool calls a rollout holds for the guard at most.
const TOOLS: usize = 500;

impl Codex {
    pub fn new() -> Self {
        let home = util::env_dir("CODEX_HOME", ".codex");
        Self {
            index: Follower::new(home.join("session_index.jsonl")),
            home,
            metas: HashMap::new(),
            rollouts: HashMap::new(),
            names: HashMap::new(),
        }
    }

    pub fn sessions(&mut self, procs: &[ProcCtx]) -> HashMap<u32, SessionInfo> {
        if procs.is_empty() {
            self.rollouts.clear();
            return HashMap::new();
        }
        self.refresh_names();
        // An editor's app server holds open the rollout of each thread it has open; the CLI's
        // rollouts are matched by folder and time.
        let (servers, clis): (Vec<ProcCtx>, Vec<ProcCtx>) = procs
            .iter()
            .cloned()
            .partition(|p| process::app_server(p.args));

        let oldest = clis
            .iter()
            .map(|p| p.started)
            .min()
            .unwrap_or_else(Utc::now);
        // The servers' sub-agent threads count while they wrote in the last minutes.
        let oldest = match servers.is_empty() {
            true => oldest,
            false => oldest.min(Utc::now() - Duration::seconds(SUBAGENT_STALE_SECS)),
        };
        // `codex resume` appends to an old rollout, possibly in an old date directory.
        let resumed = clis
            .iter()
            .any(|p| p.args.iter().any(|a| a == "resume" || a == "fork"));
        let since = if resumed {
            None
        } else {
            Some(oldest.with_timezone(&Local).date_naive() - Duration::days(1))
        };

        let mut files: Vec<(PathBuf, DateTime<Utc>)> = Vec::new();
        for dir in day_dirs(&self.home.join("sessions"), since) {
            for f in util::read_dir(&dir) {
                let is_rollout = f.extension().is_some_and(|e| e == "jsonl")
                    && util::file_name(&f).starts_with("rollout-");
                if !is_rollout {
                    continue;
                }
                if let Some(m) = util::mtime(&f)
                    && m + Duration::seconds(5) >= oldest
                {
                    files.push((f, m));
                }
            }
        }

        let mut paths: HashMap<u32, PathBuf> = HashMap::new();
        // The server's session: the thread written last.
        let sessions_dir = self.home.join("sessions");
        let sessions_dir = std::fs::canonicalize(&sessions_dir).unwrap_or(sessions_dir);
        for p in &servers {
            let newest = util::open_files(p.pid)
                .into_iter()
                .filter(|f| {
                    f.starts_with(&sessions_dir)
                        && util::file_name(f).starts_with("rollout-")
                        && f.extension().is_some_and(|e| e == "jsonl")
                })
                .filter(|f| self.meta(f).is_some_and(|m| !m.is_sub))
                .max_by_key(|f| util::mtime(f));
            if let Some(path) = newest {
                paths.insert(p.pid, path);
            }
        }
        for (cwd, group) in by_cwd(&clis) {
            let items: Vec<Candidate<PathBuf>> = files
                .iter()
                .filter_map(|(f, modified)| {
                    let meta = self.meta(f)?;
                    // Sub-agent threads share the cwd but are never the main session.
                    (meta.cwd.as_deref() == Some(cwd) && !meta.is_sub).then(|| Candidate {
                        key: f.clone(),
                        created: meta.created.unwrap_or(*modified),
                        modified: *modified,
                    })
                })
                .collect();
            let starts: Vec<(u32, DateTime<Utc>)> =
                group.iter().map(|p| (p.pid, p.started)).collect();
            paths.extend(assign_by_time(&starts, &items));
        }

        for path in paths.values() {
            self.refresh_rollout(path);
        }

        // Sub-agent threads (spawned agents, auto-review) point at their parent thread.
        let now = Utc::now();
        let mut subs_by_parent: HashMap<String, Vec<(PathBuf, DateTime<Utc>, Meta)>> =
            HashMap::new();
        for (f, modified) in &files {
            if let Some(meta) = self.meta(f)
                && let Some(parent) = meta.parent.clone()
                && (now - *modified).num_seconds() <= SUBAGENT_STALE_SECS
            {
                subs_by_parent
                    .entry(parent)
                    .or_default()
                    .push((f.clone(), *modified, meta));
            }
        }
        let mut live: HashSet<PathBuf> = paths.values().cloned().collect();
        let mut out = HashMap::new();
        for (pid, path) in &paths {
            let id = self.rollouts.get(path).and_then(|r| r.state.id.clone());
            let title = id.as_ref().and_then(|id| self.names.get(id)).cloned();
            let Some(s) = self.rollouts.get_mut(path).map(|r| &mut r.state) else {
                continue;
            };
            let mut info = s.info(path, title);
            info.tools = std::mem::take(&mut s.tools);
            info.log = s.log.shared();
            if servers.iter().any(|p| p.pid == *pid) {
                info.cwd = s.cwd.clone();
            }
            let candidates = id
                .as_ref()
                .and_then(|id| subs_by_parent.get(id))
                .cloned()
                .unwrap_or_default();
            for (f, modified, meta) in candidates {
                let st = &mut self.refresh_rollout(&f).state;
                let running = st.turn.in_flight();
                let name = meta.sub_name.clone().unwrap_or_else(|| "sub-agent".into());
                info.tools
                    .extend(std::mem::take(&mut st.tools).into_iter().map(|mut c| {
                        c.by = Some(name.clone());
                        c
                    }));
                if !running && (now - modified).num_seconds() > SUBAGENT_LINGER_SECS {
                    continue;
                }
                live.insert(f.clone());
                info.subagents.push(SubAgent {
                    id: meta.id.clone().unwrap_or_default(),
                    name,
                    task: st.last_prompt.clone(),
                    running,
                    failed: matches!(st.turn, Turn::Failed(_)),
                    activity: st.turn.describe(),
                    turn: st.turn.clone(),
                    started_at: meta.created,
                    last_activity: Some(later(st.last_ts, Some(modified)).unwrap_or(modified)),
                });
            }
            sort_subagents(&mut info.subagents);
            out.insert(*pid, info);
        }
        self.rollouts.retain(|p, _| live.contains(p));
        self.metas.retain(|p, _| files.iter().any(|(f, _)| f == p));
        out
    }

    fn refresh_rollout(&mut self, path: &Path) -> &mut Rollout {
        let rollout = self
            .rollouts
            .entry(path.to_path_buf())
            .or_insert_with(|| Rollout {
                follower: Follower::new(path),
                state: State::default(),
            });
        rollout.refresh();
        rollout
    }

    fn meta(&mut self, path: &Path) -> Option<Meta> {
        self.metas
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                let v = first_line(path)?;
                let payload = v.get("payload")?;
                let sub_source = payload.get("source").and_then(|s| s.get("subagent"));
                let thread_source = str_field(payload, "thread_source");
                let parent = str_field(payload, "parent_thread_id")
                    .or_else(|| {
                        sub_source
                            .and_then(|s| s.get("thread_spawn"))
                            .and_then(|t| str_field(t, "parent_thread_id"))
                    })
                    .map(str::to_owned);
                let sub_name = str_field(payload, "agent_nickname")
                    .or_else(|| str_field(payload, "agent_role"))
                    .map(str::to_owned)
                    .or_else(|| match sub_source? {
                        Value::String(s) => Some(s.clone()),
                        Value::Object(m) => m
                            .get("other")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| m.keys().find(|k| *k != "thread_spawn").cloned()),
                        _ => None,
                    })
                    .or_else(|| thread_source.filter(|t| *t != "user").map(str::to_owned));
                Some(Meta {
                    id: str_field(payload, "id").map(str::to_owned),
                    cwd: str_field(payload, "cwd").map(PathBuf::from),
                    created: payload
                        .get("timestamp")
                        .and_then(parse_ts)
                        .or_else(|| v.get("timestamp").and_then(parse_ts)),
                    is_sub: parent.is_some()
                        || sub_source.is_some()
                        || thread_source.is_some_and(|t| t != "user"),
                    parent,
                    sub_name,
                })
            })
            .clone()
    }

    fn refresh_names(&mut self) {
        let Ok(batch) = self.index.poll() else { return };
        if batch.reset {
            self.names.clear();
        }
        for v in batch.values {
            if let (Some(id), Some(name)) = (str_field(&v, "id"), str_field(&v, "thread_name")) {
                self.names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
}

/// `sessions/YYYY/MM/DD` directories, optionally only those on or after `since`.
fn day_dirs(root: &Path, since: Option<NaiveDate>) -> Vec<PathBuf> {
    let num = |p: &Path| util::file_name(p).parse::<u32>().ok();
    let mut out = Vec::new();
    for y in util::read_dir(root) {
        let Some(year) = num(&y) else { continue };
        for m in util::read_dir(&y) {
            let Some(month) = num(&m) else { continue };
            for d in util::read_dir(&m) {
                let Some(day) = num(&d) else { continue };
                let date = NaiveDate::from_ymd_opt(year as i32, month, day);
                if since.is_none_or(|s| date.is_none_or(|date| date >= s)) {
                    out.push(d);
                }
            }
        }
    }
    out
}

impl Rollout {
    fn refresh(&mut self) {
        let Ok(batch) = self.follower.poll() else {
            return;
        };
        if batch.reset {
            self.state = State::default();
        }
        for v in &batch.values {
            self.state.apply(v);
        }
    }
}

impl State {
    fn info(&self, path: &Path, title: Option<String>) -> SessionInfo {
        SessionInfo {
            id: self.id.clone(),
            title,
            model: self.model.clone(),
            version: self.version.clone(),
            git_branch: self.git_branch.clone(),
            log_path: Some(path.to_path_buf()),
            last_activity: self.last_ts,
            turn: self.turn.clone(),
            turn_since: self.turn_since,
            last_prompt: self.last_prompt.clone(),
            last_reply: self.last_reply.clone(),
            context_tokens: self.context_tokens,
            context_window: self.context_window,
            total_tokens: self.total_tokens,
            // Approval prompts are not written to the rollout, so a stalled tool call may be one.
            infer_approval: self.approval_policy.as_deref() != Some("never"),
            modes: self
                .sandbox
                .iter()
                .chain(self.approval_policy.iter())
                .cloned()
                .collect(),
            ..Default::default()
        }
    }

    fn apply(&mut self, v: &Value) {
        let ts = v.get("timestamp").and_then(parse_ts);
        self.last_ts = later(self.last_ts, ts);
        let p = &v["payload"];
        match str_field(v, "type") {
            Some("session_meta") => {
                self.id = str_field(p, "id").map(str::to_owned);
                self.cwd = str_field(p, "cwd").map(PathBuf::from);
                self.version = str_field(p, "cli_version").map(str::to_owned);
                self.git_branch = p
                    .get("git")
                    .and_then(|g| str_field(g, "branch"))
                    .map(str::to_owned);
            }
            Some("turn_context") => {
                if let Some(m) = str_field(p, "model") {
                    self.model = Some(m.to_owned());
                }
                if let Some(a) = str_field(p, "approval_policy") {
                    self.approval_policy = Some(a.to_owned());
                }
                if let Some(s) = sandbox(p) {
                    self.sandbox = Some(s);
                }
            }
            Some("event_msg") => self.on_event(p, ts),
            Some("response_item") => self.on_item(p, ts),
            _ => {}
        }
    }

    fn on_event(&mut self, p: &Value, ts: Option<DateTime<Utc>>) {
        match str_field(p, "type") {
            Some("task_started" | "turn_started") => {
                self.turn = Turn::Thinking;
                self.turn_since = ts;
                self.pending.clear();
                if let Some(w) = p.get("model_context_window").and_then(Value::as_u64) {
                    self.context_window = Some(w);
                }
            }
            Some("task_complete" | "turn_complete") => {
                if let Some(m) = str_field(p, "last_agent_message") {
                    self.log.reply(ts, m);
                    self.last_reply = Some(m.to_owned());
                }
                self.finish(ts);
            }
            Some("turn_aborted") => {
                self.log.error(ts, "interrupted");
                self.finish(ts);
            }
            Some("error") => {
                let message = str_field(p, "message").unwrap_or("error");
                self.log.error(ts, message);
                self.turn = Turn::Failed(message.to_owned());
                self.turn_since = ts;
                self.pending.clear();
            }
            Some("exec_approval_request" | "apply_patch_approval_request") => {
                let what = p
                    .get("command")
                    .map(|c| describe_tool("approve", Some(&serde_json::json!({ "command": c }))))
                    .unwrap_or_else(|| "approval".into());
                self.log.asks(ts, &what);
                self.turn = Turn::Input(what);
                self.turn_since = ts;
                // What waits for approval hasn't run yet: the guard sees it first.
                if let Some(c) = p.get("command") {
                    let id = str_field(p, "call_id").unwrap_or_default();
                    let mut call = guard::call(id, ts, "exec_command", None);
                    call.command = match c {
                        Value::String(s) => Some(s.clone()),
                        Value::Array(items) => {
                            let argv: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                            guard::argv_text(&argv)
                        }
                        _ => None,
                    };
                    call.cwd = str_field(p, "cwd").map(PathBuf::from);
                    self.keep(call);
                }
            }
            Some("request_user_input" | "elicitation_request") => {
                self.log.asks(ts, "a question");
                self.turn = Turn::Input("question".into());
                self.turn_since = ts;
            }
            Some("user_message") => {
                if let Some(m) = str_field(p, "message") {
                    self.log.prompt(ts, m);
                    self.last_prompt = Some(m.to_owned());
                }
            }
            Some("agent_message") => {
                if let Some(m) = str_field(p, "message") {
                    self.log.reply(ts, m);
                    self.last_reply = Some(m.to_owned());
                }
            }
            Some("token_count") => {
                let info = &p["info"];
                if let Some(n) = info["last_token_usage"]["input_tokens"].as_u64() {
                    self.context_tokens = Some(n);
                }
                if let Some(w) = info["model_context_window"].as_u64() {
                    self.context_window = Some(w);
                }
                if let Some(t) = info["total_token_usage"]["total_tokens"].as_u64() {
                    self.total_tokens = Some(t);
                }
            }
            Some("thread_settings_applied") => {
                let s = &p["thread_settings"];
                if let Some(m) = str_field(s, "model") {
                    self.model = Some(m.to_owned());
                }
                if let Some(a) = str_field(s, "approval_policy") {
                    self.approval_policy = Some(a.to_owned());
                }
                if let Some(sb) = sandbox(s) {
                    self.sandbox = Some(sb);
                }
            }
            Some("item_completed") => {
                let item = &p["item"];
                let text = content_text(&item["content"]);
                match str_field(item, "type") {
                    Some("UserMessage") => {
                        if let Some(t) = &text {
                            self.log.prompt(ts, t);
                        }
                        self.last_prompt = text.or(self.last_prompt.take());
                    }
                    Some("AgentMessage") => {
                        if let Some(t) = &text {
                            self.log.reply(ts, t);
                        }
                        self.last_reply = text.or(self.last_reply.take());
                    }
                    Some(kind @ ("CommandExecution" | "FileChange" | "McpToolCall")) => {
                        self.structured = true;
                        self.on_completed(kind, item, ts);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_item(&mut self, p: &Value, ts: Option<DateTime<Utc>>) {
        match str_field(p, "type") {
            Some("function_call" | "custom_tool_call" | "local_shell_call") => {
                let name = str_field(p, "name").unwrap_or("shell");
                let args = p
                    .get("arguments")
                    .or_else(|| p.get("input"))
                    .or_else(|| p.get("action"));
                let id = str_field(p, "call_id").unwrap_or_default().to_owned();
                // Code mode's `exec` runs JavaScript that calls the tools; what they do comes
                // as `item_completed` records.
                if !self.structured && name != "exec" {
                    self.keep(guard::call(&id, ts, name, args));
                }
                let desc = match (name, args) {
                    // A patch reads better as the files it changes.
                    ("apply_patch", Some(Value::String(patch)))
                        if !guard::patch_paths(patch).is_empty() =>
                    {
                        let files = guard::patch_paths(patch).join(" ");
                        format!("apply_patch: {}", util::one_line(&files, 100))
                    }
                    _ => describe_tool(name, args),
                };
                if !(self.structured && name == "exec") {
                    self.log.tool(ts, &id, &desc);
                }
                self.pending.push((id, desc));
                if !matches!(self.turn, Turn::Input(_)) {
                    self.in_flight(ts);
                }
            }
            Some(
                "function_call_output" | "custom_tool_call_output" | "local_shell_call_output",
            ) => {
                if let Some(id) = str_field(p, "call_id") {
                    self.pending.retain(|(pid, _)| pid != id);
                    self.log.ended(id, ts, output_ok(p));
                }
                self.in_flight(ts);
            }
            _ => {}
        }
    }

    fn in_flight(&mut self, ts: Option<DateTime<Utc>>) {
        self.turn = match self.pending.last() {
            Some((_, desc)) => Turn::Tool(desc.clone()),
            None => Turn::Thinking,
        };
        self.turn_since = ts;
    }

    fn finish(&mut self, ts: Option<DateTime<Utc>>) {
        self.turn = Turn::Idle;
        self.turn_since = ts;
        self.pending.clear();
    }

    fn keep(&mut self, call: ToolCall) {
        self.tools.push(call);
        if self.tools.len() > TOOLS {
            self.tools.drain(..self.tools.len() - TOOLS);
        }
    }

    /// A command that ran, files a patch changed, or an MCP tool that was called.
    fn on_completed(&mut self, kind: &str, item: &Value, ts: Option<DateTime<Utc>>) {
        let id = str_field(item, "id").unwrap_or_default();
        let call = match kind {
            "CommandExecution" => {
                let mut call = guard::call(id, ts, "exec_command", None);
                call.command = match &item["command"] {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(items) => {
                        let argv: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                        guard::argv_text(&argv)
                    }
                    _ => None,
                };
                call.cwd = str_field(item, "cwd")
                    .map(|c| PathBuf::from(c.strip_prefix("file://").unwrap_or(c)));
                call
            }
            "FileChange" => {
                let mut call = guard::call(id, ts, "apply_patch", None);
                // The paths are the keys of `changes`, an object or its JSON text.
                let parsed;
                let changes = match &item["changes"] {
                    Value::String(s) => {
                        parsed = serde_json::from_str::<Value>(s).unwrap_or(Value::Null);
                        &parsed
                    }
                    v => v,
                };
                if let Value::Object(m) = changes {
                    call.paths = m.keys().cloned().collect();
                }
                call
            }
            _ => {
                let server = str_field(item, "server").unwrap_or("mcp");
                let tool = str_field(item, "tool").unwrap_or("tool");
                let mut call = guard::call(id, ts, &format!("mcp__{server}__{tool}"), None);
                call.read_only = item.get("readOnlyHint").and_then(Value::as_bool) == Some(true);
                call
            }
        };
        // Logged once done, so with how it went.
        let arg = call.command.clone().unwrap_or_else(|| call.paths.join(" "));
        let desc = describe_tool(&call.name, Some(&serde_json::json!({ "command": arg })));
        self.log.done(ts, id, &desc, went_well(item));
        self.keep(call);
    }
}

/// Whether a tool call's output says it went well: a shell command's has its exit code, as
/// JSON (`metadata.exit_code`) or as text (`Exit code: 1`). What says nothing went well.
fn output_ok(p: &Value) -> bool {
    let Some(text) = p.get("output").and_then(Value::as_str) else {
        return true;
    };
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(code) = v["metadata"]["exit_code"].as_i64()
    {
        return code == 0;
    }
    text.strip_prefix("Exit code: ")
        .and_then(|rest| rest.split_whitespace().next()?.parse::<i64>().ok())
        .is_none_or(|code| code == 0)
}

/// Whether a completed item went well, as far as it says: its exit code, or its status.
fn went_well(item: &Value) -> bool {
    let code = item
        .get("exitCode")
        .or_else(|| item.get("exit_code"))
        .and_then(Value::as_i64);
    code.is_none_or(|c| c == 0)
        && !matches!(
            str_field(item, "status"),
            Some("failed" | "error" | "declined")
        )
}

/// The sandbox in a turn context: `{"type": "danger-full-access"}`, or the name alone.
fn sandbox(p: &Value) -> Option<String> {
    let s = p.get("sandbox_policy")?;
    str_field(s, "type")
        .or_else(|| str_field(s, "mode"))
        .or_else(|| s.as_str())
        .map(str::to_owned)
}
