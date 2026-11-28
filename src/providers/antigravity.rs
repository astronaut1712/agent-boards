//! Antigravity CLI (`agy`).
//!
//! * `~/.gemini/antigravity-cli/history.jsonl` — one line per prompt: workspace, conversationId.
//! * `~/.gemini/antigravity-cli/conversations/<id>.db` — SQLite trajectory. Payloads are
//!   protobuf, but `steps(idx, step_type, status)` alone tells what the agent is doing.
//!   Enum values come from the CortexStep* descriptors embedded in the `agy` binary.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::{Candidate, ProcCtx, assign_by_time, by_cwd};
use crate::jsonl::Follower;
use crate::model::{SessionInfo, SubAgent, Turn};
use crate::util::{self, later, parse_ts, str_field};

pub struct Antigravity {
    root: PathBuf,
    history: Follower,
    conversations: HashMap<String, Conversation>,
}

#[derive(Default)]
struct Conversation {
    workspace: PathBuf,
    first_ts: Option<DateTime<Utc>>,
    last_ts: Option<DateTime<Utc>>,
    first_prompt: Option<String>,
    last_prompt: Option<String>,
}

// CortexStepStatus
const PENDING: i64 = 1;
const RUNNING: i64 = 2;
const DONE: i64 = 3;
const CANCELED: i64 = 6;
const ERROR: i64 = 7;
const GENERATING: i64 = 8;
const WAITING: i64 = 9;
const QUEUED: i64 = 11;
const INTERRUPTED: i64 = 12;

// CortexStepType
const USER_INPUT: i64 = 14;
const PLANNER_RESPONSE: i64 = 15;
const ERROR_MESSAGE: i64 = 17;
const BROWSER_SUBAGENT: i64 = 85;
const INVOKE_SUBAGENT: i64 = 127;

fn step_name(step_type: i64) -> String {
    let name = match step_type {
        2 => "finish",
        5 => "code_action",
        6 => "git_commit",
        7 => "grep_search",
        8 => "view_file",
        9 => "list_directory",
        14 => "user_input",
        15 => "planner",
        17 => "error",
        21 => "run_command",
        24 => "propose_code",
        25 => "find",
        28 => "command_status",
        31 => "read_url",
        33 => "search_web",
        38 => "mcp_tool",
        47 => "view_file_outline",
        65 => "read_terminal",
        73 => "code_search",
        81 => "task_boundary",
        82 => "notify_user",
        85 => "browser_subagent",
        86 => "file_change",
        87 => "move",
        92 => "delete_directory",
        100 => "send_command_input",
        101 => "system_message",
        102 => "wait",
        112 => "shell_exec",
        127 => "invoke_subagent",
        132 => "tool",
        138 => "ask_question",
        _ => return format!("step#{step_type}"),
    };
    name.to_owned()
}

impl Antigravity {
    pub fn new() -> Self {
        let root = util::home().join(".gemini").join("antigravity-cli");
        Self {
            history: Follower::new(root.join("history.jsonl")),
            root,
            conversations: HashMap::new(),
        }
    }

    pub fn sessions(&mut self, procs: &[ProcCtx]) -> HashMap<u32, SessionInfo> {
        if procs.is_empty() {
            return HashMap::new();
        }
        self.refresh_history();
        let default_model = self.default_model();

        let mut assigned: HashMap<u32, String> = HashMap::new();
        for (cwd, group) in by_cwd(procs) {
            let items: Vec<Candidate<String>> = self
                .conversations
                .iter()
                .filter(|(_, c)| c.workspace == cwd)
                .filter_map(|(id, c)| {
                    let db_mtime = self.db_mtime(id);
                    Some(Candidate {
                        key: id.clone(),
                        created: c.first_ts?,
                        modified: later(c.last_ts, db_mtime)?,
                    })
                })
                .collect();
            let starts: Vec<(u32, DateTime<Utc>)> =
                group.iter().map(|p| (p.pid, p.started)).collect();
            assigned.extend(assign_by_time(&starts, &items));
        }

        let mut out = HashMap::new();
        for p in procs {
            let mut info = match assigned.get(&p.pid) {
                Some(id) => self.conversation_info(id),
                // Interactive session that hasn't received a prompt yet.
                None => SessionInfo {
                    turn: Turn::Idle,
                    ..Default::default()
                },
            };
            info.model = model_arg(p.args).or_else(|| default_model.clone());
            out.insert(p.pid, info);
        }
        out
    }

    fn refresh_history(&mut self) {
        let Ok(batch) = self.history.poll() else {
            return;
        };
        if batch.reset {
            self.conversations.clear();
        }
        for v in batch.values {
            let (Some(id), Some(ws)) =
                (str_field(&v, "conversationId"), str_field(&v, "workspace"))
            else {
                continue;
            };
            let ts = v.get("timestamp").and_then(parse_ts);
            let c = self.conversations.entry(id.to_owned()).or_default();
            c.workspace = PathBuf::from(ws);
            c.first_ts = c.first_ts.or(ts);
            c.last_ts = later(c.last_ts, ts);
            let is_prompt = v.get("type").is_none_or(|t| t == "prompt");
            if is_prompt && let Some(text) = str_field(&v, "display") {
                c.first_prompt.get_or_insert_with(|| text.to_owned());
                c.last_prompt = Some(text.to_owned());
            }
        }
    }

    fn db_path(&self, id: &str) -> PathBuf {
        self.root.join("conversations").join(format!("{id}.db"))
    }

    fn db_mtime(&self, id: &str) -> Option<DateTime<Utc>> {
        let db = self.db_path(id);
        let wal = db.with_extension("db-wal");
        later(util::mtime(&db), util::mtime(&wal))
    }

    fn default_model(&self) -> Option<String> {
        let raw = fs::read(self.root.join("settings.json")).ok()?;
        let v: Value = serde_json::from_slice(&raw).ok()?;
        str_field(&v, "model").map(str::to_owned)
    }

    fn conversation_info(&self, id: &str) -> SessionInfo {
        let c = &self.conversations[id];
        let db = self.db_path(id);
        let activity = later(c.last_ts, self.db_mtime(id));
        let steps = read_steps(&db).unwrap_or_default();
        let kinds: Vec<(i64, i64)> = steps.iter().map(|(_, t, s)| (*t, *s)).collect();
        let (turn, since) = turn_from_steps(&kinds, activity);
        SessionInfo {
            id: Some(id.to_owned()),
            title: c.first_prompt.clone(),
            log_path: Some(db),
            last_activity: activity,
            turn,
            turn_since: since.or(activity),
            last_prompt: c.last_prompt.clone(),
            subagents: subagent_steps(&steps, activity),
            ..Default::default()
        }
    }
}

/// Subagent steps (`INVOKE_SUBAGENT`, `BROWSER_SUBAGENT`) that are still running.
fn subagent_steps(steps: &[(i64, i64, i64)], activity: Option<DateTime<Utc>>) -> Vec<SubAgent> {
    steps
        .iter()
        .filter(|(_, t, s)| {
            matches!(*t, INVOKE_SUBAGENT | BROWSER_SUBAGENT)
                && matches!(*s, PENDING | RUNNING | GENERATING | WAITING | QUEUED)
        })
        .map(|(idx, t, s)| SubAgent {
            id: format!("step-{idx}"),
            name: if *t == BROWSER_SUBAGENT {
                "browser"
            } else {
                "subagent"
            }
            .into(),
            task: None,
            running: true,
            failed: false,
            activity: Some(
                if *s == WAITING {
                    "waiting for approval"
                } else {
                    "working"
                }
                .into(),
            ),
            turn: match *s {
                WAITING => Turn::Input("waiting for approval".into()),
                GENERATING => Turn::Thinking,
                _ => Turn::Unknown,
            },
            started_at: None,
            last_activity: activity,
        })
        .collect()
}

/// `--model X` / `--model=X` from the command line.
fn model_arg(args: &[String]) -> Option<String> {
    args.iter().enumerate().find_map(|(i, a)| {
        if a == "--model" {
            args.get(i + 1).cloned()
        } else {
            a.strip_prefix("--model=").map(str::to_owned)
        }
    })
}

/// The most recent steps, newest first: (idx, step_type, status).
fn read_steps(db: &Path) -> Option<Vec<(i64, i64, i64)>> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(200))
        .ok()?;
    let mut stmt = conn
        .prepare("SELECT idx, step_type, status FROM steps ORDER BY idx DESC LIMIT 8")
        .ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

fn turn_from_steps(
    steps: &[(i64, i64)],
    activity: Option<DateTime<Utc>>,
) -> (Turn, Option<DateTime<Utc>>) {
    if let Some((t, _)) = steps.iter().find(|(_, s)| *s == WAITING) {
        let what = match *t {
            138 => "question".to_owned(),
            82 => "review".to_owned(),
            t => format!("approve: {}", step_name(t)),
        };
        return (Turn::Input(what), None);
    }
    let Some(&(step_type, status)) = steps.first() else {
        return (Turn::Idle, None);
    };
    let age = activity.map(|a| Utc::now() - a);
    let within = |secs: i64| age.is_some_and(|a| a < Duration::seconds(secs));
    let turn = match status {
        PENDING | RUNNING | GENERATING | QUEUED => {
            if step_type == PLANNER_RESPONSE {
                Turn::Thinking
            } else {
                Turn::Tool(step_name(step_type))
            }
        }
        ERROR => Turn::Failed(format!("{} failed", step_name(step_type))),
        CANCELED | INTERRUPTED => Turn::Idle,
        DONE if step_type == ERROR_MESSAGE => Turn::Failed("error".into()),
        DONE if step_type == USER_INPUT => Turn::Thinking,
        // Tool steps are created right after the planner responds; a quiet final answer ends the turn.
        DONE if step_type == PLANNER_RESPONSE && !within(5) => Turn::Idle,
        // After a tool step the planner runs again.
        DONE if within(30) => Turn::Thinking,
        _ => Turn::Idle,
    };
    (turn, None)
}
