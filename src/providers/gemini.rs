//! Gemini CLI.
//!
//! `~/.gemini/tmp/<project>/chats/session-<time>-<id>.jsonl`, where `<project>` is a short
//! name (its `.project_root` file holds the directory) or, in older versions, sha256 of the
//! directory. Since 0.4x the file is JSONL: a metadata line, message records keyed by `id`
//! (later records replace earlier ones), `{"$set": {...}}` updates and `{"$rewindTo": id}`.
//! Older versions write a single JSON document with a `messages` array.
//! Subagent chats (metadata `kind: "subagent"`) go to `chats/<parent session id>/<id>.jsonl`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Candidate, ProcCtx, assign_by_time, by_cwd};
use crate::activity::{self, Log};
use crate::guard;
use crate::jsonl::{Follower, first_line};
use crate::model::{
    SUBAGENT_LINGER_SECS, SUBAGENT_STALE_SECS, SessionInfo, SubAgent, ToolCall, Turn,
    sort_subagents,
};
use crate::util::{self, describe_tool, later, parse_ts, str_field};

pub struct Gemini {
    tmp: PathBuf,
    chats: HashMap<PathBuf, Chat>,
    heads: HashMap<PathBuf, Head>,
}

/// First line of a chat file: when it started and whether it is a subagent's.
#[derive(Clone, Default)]
struct Head {
    start: Option<DateTime<Utc>>,
    subagent: bool,
}

struct Chat {
    source: Source,
    state: State,
}

enum Source {
    Jsonl(Follower),
    Json { modified: Option<DateTime<Utc>> },
}

#[derive(Default)]
struct State {
    session_id: Option<String>,
    summary: Option<String>,
    last_updated: Option<DateTime<Utc>>,
    order: Vec<String>,
    messages: HashMap<String, Msg>,
    /// Tool calls read since the guard last took them; a message rewritten with its result
    /// repeats its calls, and the guard knows them by id.
    tools: Vec<ToolCall>,
    /// What it did lately, for the logs layout: written again from the messages when they
    /// change, since a message can be rewritten with its calls' results.
    log: Log,
    log_stale: bool,
}

/// Tool calls a chat holds for the guard at most.
const TOOLS: usize = 500;
/// The latest messages the log is written from.
const LOG_MESSAGES: usize = 60;

#[derive(Clone)]
struct Msg {
    kind: String,
    ts: Option<DateTime<Utc>>,
    text: Option<String>,
    model: Option<String>,
    input_tokens: Option<u64>,
    total_tokens: Option<u64>,
    has_tool_calls: bool,
    last_tool_ts: Option<DateTime<Utc>>,
    calls: Vec<Call>,
}

/// A tool call of a message, as the log shows it.
#[derive(Clone)]
struct Call {
    id: String,
    /// As `util::describe_tool` has it.
    desc: String,
    ts: Option<DateTime<Utc>>,
    /// How it ended, once it has: `success`, or `error` and `cancelled`.
    ok: Option<bool>,
}

impl Gemini {
    pub fn new() -> Self {
        Self {
            tmp: util::home().join(".gemini").join("tmp"),
            chats: HashMap::new(),
            heads: HashMap::new(),
        }
    }

    pub fn sessions(&mut self, procs: &[ProcCtx]) -> HashMap<u32, SessionInfo> {
        if procs.is_empty() {
            self.chats.clear();
            return HashMap::new();
        }
        let projects = self.project_dirs();
        let mut paths: HashMap<u32, PathBuf> = HashMap::new();
        for (cwd, group) in by_cwd(procs) {
            let dir = projects
                .get(cwd)
                .cloned()
                .unwrap_or_else(|| self.tmp.join(sha256_hex(cwd)));
            let items: Vec<Candidate<PathBuf>> = util::read_dir(&dir.join("chats"))
                .into_iter()
                .filter(|f| {
                    let name = util::file_name(f);
                    name.starts_with("session-")
                        && (name.ends_with(".jsonl") || name.ends_with(".json"))
                })
                .filter_map(|f| {
                    let modified = util::mtime(&f)?;
                    let head = self.head(&f);
                    if head.subagent {
                        return None;
                    }
                    Some(Candidate {
                        key: f,
                        created: head.start.unwrap_or(modified),
                        modified,
                    })
                })
                .collect();
            let starts: Vec<(u32, DateTime<Utc>)> =
                group.iter().map(|p| (p.pid, p.started)).collect();
            paths.extend(assign_by_time(&starts, &items));
        }

        for path in paths.values() {
            self.refresh_chat(path);
        }

        // Subagent chats live in `chats/<parent session id>/<subagent session id>.jsonl`.
        let now = Utc::now();
        let mut live: HashSet<PathBuf> = paths.values().cloned().collect();
        let mut out = HashMap::new();
        for (pid, path) in &paths {
            let Some(state) = self.chats.get_mut(path).map(|c| &mut c.state) else {
                continue;
            };
            let mut info = state.info(path);
            info.tools = std::mem::take(&mut state.tools);
            info.log = state.log();
            let sub_dir = state
                .session_id
                .as_ref()
                .and_then(|id| Some(path.parent()?.join(id)));
            for f in sub_dir.map(|d| util::read_dir(&d)).unwrap_or_default() {
                if f.extension().is_none_or(|e| e != "jsonl") {
                    continue;
                }
                let Some(modified) = util::mtime(&f) else {
                    continue;
                };
                let age = (now - modified).num_seconds();
                if age > SUBAGENT_STALE_SECS {
                    continue;
                }
                let started = self.head(&f).start;
                let chat = self.refresh_chat(&f);
                let sub = chat.state.info(&f);
                info.tools
                    .extend(
                        std::mem::take(&mut chat.state.tools)
                            .into_iter()
                            .map(|mut c| {
                                c.by = Some("subagent".into());
                                c
                            }),
                    );
                let task = chat
                    .state
                    .first_prompt()
                    .or_else(|| sub.last_prompt.clone());
                let running = sub.turn.in_flight();
                if !running && age > SUBAGENT_LINGER_SECS {
                    continue;
                }
                live.insert(f.clone());
                info.subagents.push(SubAgent {
                    id: sub.id.clone().unwrap_or_default(),
                    name: "subagent".into(),
                    task,
                    running,
                    failed: matches!(sub.turn, Turn::Failed(_)),
                    activity: sub.turn.describe(),
                    turn: sub.turn.clone(),
                    started_at: started,
                    last_activity: Some(sub.last_activity.unwrap_or(modified)),
                });
            }
            sort_subagents(&mut info.subagents);
            out.insert(*pid, info);
        }
        self.chats.retain(|p, _| live.contains(p));
        out
    }

    fn refresh_chat(&mut self, path: &Path) -> &mut Chat {
        let chat = self
            .chats
            .entry(path.to_path_buf())
            .or_insert_with(|| Chat {
                source: if path.extension().is_some_and(|e| e == "jsonl") {
                    Source::Jsonl(Follower::new(path))
                } else {
                    Source::Json { modified: None }
                },
                state: State::default(),
            });
        chat.refresh(path);
        chat
    }

    /// Maps project directories to their `~/.gemini/tmp/<name>` folder via `.project_root`.
    fn project_dirs(&self) -> HashMap<PathBuf, PathBuf> {
        util::read_dir(&self.tmp)
            .into_iter()
            .filter_map(|dir| {
                let root = fs::read_to_string(dir.join(".project_root")).ok()?;
                Some((PathBuf::from(root.trim()), dir))
            })
            .collect()
    }

    fn head(&mut self, path: &Path) -> Head {
        self.heads
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                let Some(v) = path
                    .extension()
                    .is_some_and(|e| e == "jsonl")
                    .then(|| first_line(path))
                    .flatten()
                else {
                    return Head::default();
                };
                Head {
                    start: v.get("startTime").and_then(parse_ts),
                    subagent: str_field(&v, "kind") == Some("subagent"),
                }
            })
            .clone()
    }
}

fn sha256_hex(path: &Path) -> String {
    let digest = Sha256::digest(path.to_string_lossy().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Chat {
    fn refresh(&mut self, path: &Path) {
        match &mut self.source {
            Source::Jsonl(follower) => {
                let Ok(batch) = follower.poll() else { return };
                if batch.reset {
                    self.state = State::default();
                }
                for v in &batch.values {
                    self.state.apply(v);
                }
            }
            Source::Json { modified } => {
                let now = util::mtime(path);
                if now.is_some() && now == *modified {
                    return;
                }
                *modified = now;
                let Some(v) = fs::read(path)
                    .ok()
                    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                else {
                    return;
                };
                self.state = State::default();
                self.state.apply(&v);
            }
        }
    }
}

impl State {
    fn apply(&mut self, v: &Value) {
        // Any record may change the messages the log is written from.
        self.log_stale = true;
        if let Some(target) = str_field(v, "$rewindTo") {
            match self.order.iter().position(|id| id == target) {
                Some(i) => {
                    for id in self.order.drain(i..) {
                        self.messages.remove(&id);
                    }
                }
                None => {
                    self.order.clear();
                    self.messages.clear();
                }
            }
        } else if str_field(v, "id").is_some() {
            self.upsert(v);
        } else if let Some(set) = v.get("$set") {
            if let Some(msgs) = set.get("messages").and_then(Value::as_array) {
                self.order.clear();
                self.messages.clear();
                msgs.iter().for_each(|m| self.upsert(m));
            }
            self.metadata(set);
        } else if str_field(v, "sessionId").is_some() {
            self.metadata(v);
            if let Some(msgs) = v.get("messages").and_then(Value::as_array) {
                msgs.iter().for_each(|m| self.upsert(m));
            }
        }
    }

    fn metadata(&mut self, v: &Value) {
        if let Some(id) = str_field(v, "sessionId") {
            self.session_id = Some(id.to_owned());
        }
        if let Some(s) = str_field(v, "summary") {
            self.summary = Some(s.to_owned());
        }
        self.last_updated = later(self.last_updated, v.get("lastUpdated").and_then(parse_ts));
    }

    fn upsert(&mut self, m: &Value) {
        let Some(id) = str_field(m, "id") else { return };
        let tool_calls = m.get("toolCalls").and_then(Value::as_array);
        let mut calls = Vec::new();
        for t in tool_calls.into_iter().flatten() {
            let call_id = str_field(t, "id").unwrap_or_default();
            let name = str_field(t, "name").unwrap_or("tool");
            let ts = t
                .get("timestamp")
                .and_then(parse_ts)
                .or_else(|| m.get("timestamp").and_then(parse_ts));
            self.tools
                .push(guard::call(call_id, ts, name, t.get("args")));
            calls.push(Call {
                id: call_id.to_owned(),
                desc: describe_tool(name, t.get("args")),
                ts,
                ok: match str_field(t, "status") {
                    Some("success") => Some(true),
                    Some("error" | "cancelled") => Some(false),
                    _ => None,
                },
            });
        }
        if self.tools.len() > TOOLS {
            self.tools.drain(..self.tools.len() - TOOLS);
        }
        let tokens = m.get("tokens");
        let msg = Msg {
            kind: str_field(m, "type").unwrap_or_default().to_owned(),
            ts: m.get("timestamp").and_then(parse_ts),
            text: message_text(m.get("content").unwrap_or(&Value::Null)),
            model: str_field(m, "model").map(str::to_owned),
            input_tokens: tokens.and_then(|t| t.get("input")).and_then(Value::as_u64),
            total_tokens: tokens.and_then(|t| t.get("total")).and_then(Value::as_u64),
            has_tool_calls: tool_calls.is_some_and(|c| !c.is_empty()),
            last_tool_ts: tool_calls.and_then(|c| {
                c.iter()
                    .filter_map(|t| t.get("timestamp").and_then(parse_ts))
                    .max()
            }),
            calls,
        };
        if !self.messages.contains_key(id) {
            self.order.push(id.to_owned());
        }
        self.messages.insert(id.to_owned(), msg);
    }

    /// The log, written again from the latest messages when they changed.
    fn log(&mut self) -> Arc<[activity::Entry]> {
        if self.log_stale {
            let mut log = Log::default();
            let start = self.order.len().saturating_sub(LOG_MESSAGES);
            for m in self.order[start..]
                .iter()
                .filter_map(|id| self.messages.get(id))
            {
                let text = m.text.as_deref();
                match m.kind.as_str() {
                    "user" => text.into_iter().for_each(|t| log.prompt(m.ts, t)),
                    "gemini" => {
                        text.into_iter().for_each(|t| log.reply(m.ts, t));
                        for c in &m.calls {
                            match c.ok {
                                Some(ok) => log.done(c.ts, &c.id, &c.desc, ok),
                                None => log.tool(c.ts, &c.id, &c.desc),
                            }
                        }
                    }
                    "error" => text.into_iter().for_each(|t| log.error(m.ts, t)),
                    _ => {}
                }
            }
            self.log = log;
            self.log_stale = false;
        }
        self.log.shared()
    }

    /// The first user message: a subagent's task.
    fn first_prompt(&self) -> Option<String> {
        self.order
            .iter()
            .filter_map(|id| self.messages.get(id))
            .find(|m| m.kind == "user")
            .and_then(|m| m.text.clone())
    }

    fn info(&self, path: &Path) -> SessionInfo {
        let msgs: Vec<&Msg> = self
            .order
            .iter()
            .filter_map(|id| self.messages.get(id))
            .collect();
        let convo = || {
            msgs.iter()
                .rev()
                .filter(|m| matches!(m.kind.as_str(), "user" | "gemini" | "error"))
        };
        let last = convo().next();
        let (turn, turn_since) = match last {
            None => (Turn::Idle, None),
            Some(m) if m.kind == "user" => (Turn::Thinking, m.ts),
            Some(m) if m.kind == "error" => (
                Turn::Failed(m.text.clone().unwrap_or_else(|| "error".into())),
                m.ts,
            ),
            // Tool calls are recorded once they finish; their results then go back to the model.
            Some(m) if m.has_tool_calls => (Turn::Thinking, later(m.ts, m.last_tool_ts)),
            Some(m) => (Turn::Idle, m.ts),
        };
        let gemini = || msgs.iter().rev().filter(|m| m.kind == "gemini");
        let last_activity = msgs
            .iter()
            .filter_map(|m| later(m.ts, m.last_tool_ts))
            .max();
        let total: u64 = gemini().filter_map(|m| m.total_tokens).sum();
        SessionInfo {
            id: self.session_id.clone(),
            title: self.summary.clone(),
            model: gemini().find_map(|m| m.model.clone()),
            log_path: Some(path.to_path_buf()),
            last_activity: later(last_activity, self.last_updated),
            turn,
            turn_since,
            last_prompt: convo()
                .filter(|m| m.kind == "user")
                .find_map(|m| m.text.clone()),
            last_reply: gemini().find_map(|m| m.text.clone()),
            context_tokens: gemini().find_map(|m| m.input_tokens),
            total_tokens: (total > 0).then_some(total),
            ..Default::default()
        }
    }
}

/// Text of a Gemini `content` (string or list of parts), without the injected session context.
fn message_text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .filter(|t| !t.trim_start().starts_with("<session_context>"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    Some(text).filter(|t| !t.trim().is_empty())
}
