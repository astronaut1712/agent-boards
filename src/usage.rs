//! Token usage per provider over the last 30 days, read from each agent's own logs in a
//! background thread.
//!
//! * Claude Code: `usage` of assistant messages in `projects/*/<session>.jsonl` and in sub-agent
//!   transcripts, counted once per API response (`message.id` + `requestId`).
//! * Codex: growth of `total_token_usage` between `token_count` events of each rollout.
//! * Kiro: credits of `usage_summary` records in `sessions/*/sess_*/messages.jsonl`.
//! * Gemini CLI: `tokens` of model messages in chat files.
//! * Antigravity: token counts in the protobuf step metadata of `conversations/<id>.db`.
//!
//! Append-only logs are read incrementally; a file that shrank is read again from the start.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Timelike, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;

use crate::model::AgentKind;
use crate::util::{self, str_field};

/// How far back usage is read, in days.
const DAYS: i64 = 30;
/// A report older than this is refreshed while it is on screen.
const MAX_AGE_SECS: i64 = 60;
const NO_MODEL: u16 = u16::MAX;

/// What a provider's usage is measured in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Tokens,
    /// Kiro bills credits and doesn't log tokens.
    Credits,
}

impl Unit {
    /// `None` for agents whose usage isn't recorded locally.
    pub fn of(kind: AgentKind) -> Option<Unit> {
        match kind {
            AgentKind::Claude | AgentKind::Codex | AgentKind::Gemini | AgentKind::Antigravity => {
                Some(Unit::Tokens)
            }
            AgentKind::Kiro => Some(Unit::Credits),
            _ => None,
        }
    }
}

/// Usage added up over a period.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tally {
    /// Input tokens not served from a cache, cache writes included.
    pub input: u64,
    /// Input tokens read from a cache.
    pub cached: u64,
    pub output: u64,
    pub credits: f64,
    /// Model responses (Kiro: prompt turns).
    pub requests: u64,
}

impl Tally {
    pub fn tokens(&self) -> u64 {
        self.input + self.cached + self.output
    }

    pub fn value(&self, unit: Unit) -> f64 {
        match unit {
            Unit::Tokens => self.tokens() as f64,
            Unit::Credits => self.credits,
        }
    }

    fn add(&mut self, e: &Event) {
        self.input += e.input;
        self.cached += e.cached;
        self.output += e.output;
        self.credits += f64::from(e.credits);
        self.requests += 1;
    }
}

/// Consecutive periods (hours or local days), oldest first.
pub struct Window {
    /// When each bucket starts.
    pub starts: Vec<DateTime<Local>>,
    pub buckets: Vec<Tally>,
    pub total: Tally,
    pub sessions: usize,
    /// Models by their share of the window's usage, largest first.
    pub models: Vec<(String, f64)>,
}

pub struct ProviderUsage {
    pub unit: Unit,
    /// Last 24 hours, per hour.
    pub day: Window,
    /// Last 7 days, per day.
    pub week: Window,
    /// Last 30 days, per day.
    pub month: Window,
}

pub struct Report {
    pub at: DateTime<Utc>,
    pub providers: HashMap<AgentKind, ProviderUsage>,
}

/// Reports from a background thread that starts on first use.
#[derive(Default)]
pub struct Usage {
    worker: Option<Worker>,
    report: Option<Report>,
    stale: bool,
}

struct Worker {
    ask: Sender<()>,
    done: Receiver<Report>,
    busy: bool,
}

impl Usage {
    /// Picks up a finished report and asks for a new one when the current one is old.
    pub fn poll(&mut self) {
        let w = self.worker.get_or_insert_with(spawn);
        while let Ok(r) = w.done.try_recv() {
            self.report = Some(r);
            w.busy = false;
        }
        let old = self
            .report
            .as_ref()
            .is_none_or(|r| Utc::now() - r.at > Duration::seconds(MAX_AGE_SECS));
        if (old || self.stale) && !w.busy && w.ask.send(()).is_ok() {
            w.busy = true;
            self.stale = false;
        }
    }

    /// Reads the logs again on the next poll.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    pub fn report(&self) -> Option<&Report> {
        self.report.as_ref()
    }

    pub fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.busy)
    }
}

fn spawn() -> Worker {
    let (ask_tx, ask_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Report>();
    thread::spawn(move || {
        let mut scanner = Scanner::new();
        while ask_rx.recv().is_ok() {
            scanner.refresh();
            if done_tx.send(scanner.report(Local::now())).is_err() {
                return;
            }
        }
    });
    Worker {
        ask: ask_tx,
        done: done_rx,
        busy: false,
    }
}

/// One model response (or Kiro prompt turn).
#[derive(Debug, Clone, Copy)]
struct Event {
    /// Unix seconds.
    at: i64,
    input: u64,
    cached: u64,
    output: u64,
    credits: f32,
    model: u16,
}

#[derive(Default)]
struct FileState {
    /// Bytes of whole lines read so far.
    offset: u64,
    /// Modification time and size when last read.
    stamp: Option<(SystemTime, u64)>,
    session: u64,
    events: Vec<Event>,
    /// Claude: responses counted from this file, released if it has to be read again.
    keys: Vec<u64>,
    /// Codex: token totals so far (input, cached, output) and the model of the current turn.
    totals: Option<[u64; 3]>,
    model: u16,
}

impl FileState {
    fn restart(&mut self, seen: &mut HashSet<u64>) {
        for k in self.keys.drain(..) {
            seen.remove(&k);
        }
        self.offset = 0;
        self.events.clear();
        self.totals = None;
        self.model = NO_MODEL;
    }
}

#[derive(Default)]
struct Models {
    names: Vec<String>,
    ids: HashMap<String, u16>,
}

impl Models {
    fn id(&mut self, name: Option<&str>) -> u16 {
        // Claude logs canned replies as model "<synthetic>".
        let Some(name) = name.filter(|n| !n.is_empty() && !n.starts_with('<')) else {
            return NO_MODEL;
        };
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        if self.names.len() >= usize::from(NO_MODEL) {
            return NO_MODEL;
        }
        let id = self.names.len() as u16;
        self.names.push(name.to_owned());
        self.ids.insert(name.to_owned(), id);
        id
    }
}

struct Scanner {
    claude: PathBuf,
    codex: PathBuf,
    kiro: PathBuf,
    gemini: PathBuf,
    agy: PathBuf,
    files: HashMap<(AgentKind, PathBuf), FileState>,
    /// Claude responses already counted: a response is logged once per content block, and
    /// forked sessions copy their history.
    seen: HashSet<u64>,
    models: Models,
}

const KINDS: [AgentKind; 5] = [
    AgentKind::Claude,
    AgentKind::Codex,
    AgentKind::Kiro,
    AgentKind::Gemini,
    AgentKind::Antigravity,
];

impl Scanner {
    fn new() -> Self {
        let gemini = util::home().join(".gemini");
        Self {
            claude: util::env_dir("CLAUDE_CONFIG_DIR", ".claude").join("projects"),
            codex: util::env_dir("CODEX_HOME", ".codex").join("sessions"),
            kiro: util::home().join(".kiro").join("sessions"),
            agy: gemini.join("antigravity-cli").join("conversations"),
            gemini: gemini.join("tmp"),
            files: HashMap::new(),
            seen: HashSet::new(),
            models: Models::default(),
        }
    }

    /// Reads whatever changed since the last call.
    fn refresh(&mut self) {
        let since = SystemTime::now() - std::time::Duration::from_secs((DAYS as u64 + 1) * 86_400);
        let mut live = HashSet::new();
        for (kind, path, session) in self.list() {
            let Some(stamp) = file_stamp(kind, &path).filter(|(m, _)| *m >= since) else {
                continue;
            };
            let key = (kind, path);
            let mut st = self.files.remove(&key).unwrap_or_else(|| FileState {
                session,
                model: NO_MODEL,
                ..FileState::default()
            });
            if st.stamp != Some(stamp) {
                self.read(kind, &key.1, &mut st, stamp.1);
                st.stamp = Some(stamp);
            }
            self.files.insert(key.clone(), st);
            live.insert(key);
        }
        let seen = &mut self.seen;
        self.files.retain(|key, st| {
            let keep = live.contains(key);
            if !keep {
                st.restart(seen);
            }
            keep
        });
        let cutoff = Utc::now().timestamp() - (DAYS + 1) * 86_400;
        for st in self.files.values_mut() {
            st.events.retain(|e| e.at >= cutoff);
        }
    }

    fn read(&mut self, kind: AgentKind, path: &Path, st: &mut FileState, len: u64) {
        match kind {
            AgentKind::Claude => {
                if len < st.offset {
                    st.restart(&mut self.seen);
                }
                let (seen, models) = (&mut self.seen, &mut self.models);
                follow(path, st, |st, line| claude_line(line, st, seen, models));
            }
            AgentKind::Codex => {
                if len < st.offset {
                    st.restart(&mut self.seen);
                }
                let models = &mut self.models;
                follow(path, st, |st, line| codex_line(line, st, models));
            }
            AgentKind::Kiro => {
                if len < st.offset {
                    st.restart(&mut self.seen);
                }
                follow(path, st, kiro_line);
            }
            // Chats rewrite messages in place, and databases change anywhere: read them whole.
            AgentKind::Gemini => {
                st.restart(&mut self.seen);
                gemini_file(path, st, &mut self.models);
            }
            AgentKind::Antigravity => {
                st.restart(&mut self.seen);
                agy_db(path, st, &mut self.models);
            }
            _ => {}
        }
    }

    /// Every log file that may hold usage, with a session key from its path.
    fn list(&self) -> Vec<(AgentKind, PathBuf, u64)> {
        let mut out = Vec::new();
        let is = |p: &Path, ext: &str| p.extension().is_some_and(|e| e == ext);
        // Claude: <project>/<session>.jsonl and <project>/<session>/subagents/agent-*.jsonl.
        for project in util::read_dir(&self.claude) {
            for entry in util::read_dir(&project) {
                if is(&entry, "jsonl") {
                    let session = key(&stem(&entry));
                    out.push((AgentKind::Claude, entry, session));
                } else if entry.is_dir() {
                    let session = key(&util::file_name(&entry));
                    for f in util::read_dir(&entry.join("subagents")) {
                        if is(&f, "jsonl") {
                            out.push((AgentKind::Claude, f, session));
                        }
                    }
                }
            }
        }
        // Codex: YYYY/MM/DD/rollout-*.jsonl; the session comes from the file's metadata.
        for year in util::read_dir(&self.codex) {
            for month in util::read_dir(&year) {
                for day in util::read_dir(&month) {
                    for f in util::read_dir(&day) {
                        if is(&f, "jsonl") {
                            let session = key(&stem(&f));
                            out.push((AgentKind::Codex, f, session));
                        }
                    }
                }
            }
        }
        // Kiro: <workspace>/sess_*/messages.jsonl.
        for ws in util::read_dir(&self.kiro) {
            for dir in util::read_dir(&ws) {
                let f = dir.join("messages.jsonl");
                if f.is_file() {
                    out.push((AgentKind::Kiro, f, key(&util::file_name(&dir))));
                }
            }
        }
        // Gemini: <project>/chats/session-*.json[l] and subagent chats in chats/<session id>/.
        for project in util::read_dir(&self.gemini) {
            for entry in util::read_dir(&project.join("chats")) {
                if is(&entry, "jsonl") || is(&entry, "json") {
                    let session = key(&stem(&entry));
                    out.push((AgentKind::Gemini, entry, session));
                } else if entry.is_dir() {
                    let session = key(&util::file_name(&entry));
                    for f in util::read_dir(&entry) {
                        if is(&f, "jsonl") {
                            out.push((AgentKind::Gemini, f, session));
                        }
                    }
                }
            }
        }
        for f in util::read_dir(&self.agy) {
            if is(&f, "db") {
                let session = key(&stem(&f));
                out.push((AgentKind::Antigravity, f, session));
            }
        }
        out
    }

    fn report(&self, now: DateTime<Local>) -> Report {
        let hour = now
            .with_minute(0)
            .and_then(|t| t.with_second(0))
            .and_then(|t| t.with_nanosecond(0))
            .unwrap_or(now);
        let hours: Vec<DateTime<Local>> =
            (0..24).rev().map(|h| hour - Duration::hours(h)).collect();
        let today = now.date_naive();
        let days = |n: i64| -> Vec<DateTime<Local>> {
            (0..n)
                .rev()
                .filter_map(|d| midnight(today - Duration::days(d)))
                .collect()
        };
        let mut providers = HashMap::new();
        for kind in KINDS {
            let Some(unit) = Unit::of(kind) else { continue };
            let events: Vec<(u64, &Event)> = self
                .files
                .iter()
                .filter(|((k, _), _)| *k == kind)
                .flat_map(|(_, st)| st.events.iter().map(move |e| (st.session, e)))
                .collect();
            if events.is_empty() {
                continue;
            }
            let window = |starts: Vec<DateTime<Local>>| self.window(starts, &events, unit);
            providers.insert(
                kind,
                ProviderUsage {
                    unit,
                    day: window(hours.clone()),
                    week: window(days(7)),
                    month: window(days(DAYS)),
                },
            );
        }
        Report {
            at: Utc::now(),
            providers,
        }
    }

    fn window(&self, starts: Vec<DateTime<Local>>, events: &[(u64, &Event)], unit: Unit) -> Window {
        let bounds: Vec<i64> = starts.iter().map(DateTime::timestamp).collect();
        let mut buckets = vec![Tally::default(); bounds.len()];
        let mut sessions = HashSet::new();
        let mut by_model: HashMap<u16, f64> = HashMap::new();
        let mut total = Tally::default();
        for &(session, e) in events {
            if bounds.first().is_none_or(|b| e.at < *b) {
                continue;
            }
            let i = bounds.partition_point(|b| *b <= e.at) - 1;
            buckets[i].add(e);
            total.add(e);
            sessions.insert(session);
            if e.model != NO_MODEL {
                let value = match unit {
                    Unit::Tokens => (e.input + e.cached + e.output) as f64,
                    Unit::Credits => f64::from(e.credits),
                };
                *by_model.entry(e.model).or_default() += value;
            }
        }
        let named: f64 = by_model.values().sum();
        let mut models: Vec<(String, f64)> = by_model
            .into_iter()
            .filter(|(_, v)| *v > 0.0)
            .map(|(m, v)| (self.models.names[usize::from(m)].clone(), v / named))
            .collect();
        models.sort_by(|a, b| b.1.total_cmp(&a.1));
        Window {
            starts,
            buckets,
            total,
            sessions: sessions.len(),
            models,
        }
    }
}

fn midnight(day: NaiveDate) -> Option<DateTime<Local>> {
    // Where a DST change skips midnight, the day starts at the first hour that exists.
    (0..3).find_map(|h| {
        Local
            .from_local_datetime(&day.and_hms_opt(h, 0, 0)?)
            .earliest()
    })
}

/// Modification time and size; a database counts its write-ahead log too.
fn file_stamp(kind: AgentKind, path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    let (mut modified, mut len) = (meta.modified().ok()?, meta.len());
    if kind == AgentKind::Antigravity {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        if let Ok(m) = fs::metadata(PathBuf::from(wal)) {
            len += m.len();
            if let Ok(t) = m.modified() {
                modified = modified.max(t);
            }
        }
    }
    Some((modified, len))
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn key(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn seconds(ts: Option<&str>) -> Option<i64> {
    DateTime::parse_from_rfc3339(ts?)
        .ok()
        .map(|t| t.timestamp())
}

/// Calls `each` with every complete line added since `st.offset`, and moves the offset past
/// them. A line still being written is left for the next call.
fn follow(path: &Path, st: &mut FileState, mut each: impl FnMut(&mut FileState, &str)) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    if file.seek(SeekFrom::Start(st.offset)).is_err() {
        return;
    }
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.last() == Some(&b'\n') => {
                st.offset += n as u64;
                if let Ok(s) = std::str::from_utf8(&line) {
                    each(st, s);
                }
            }
            _ => break,
        }
    }
}

#[derive(Deserialize)]
struct ClaudeLine {
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

fn claude_line(line: &str, st: &mut FileState, seen: &mut HashSet<u64>, models: &mut Models) {
    if !line.contains("\"output_tokens\"") {
        return;
    }
    let Ok(rec) = serde_json::from_str::<ClaudeLine>(line) else {
        return;
    };
    let Some(msg) = rec.message else { return };
    let (Some(u), Some(at)) = (msg.usage, seconds(rec.timestamp.as_deref())) else {
        return;
    };
    if let Some(id) = &msg.id {
        let k = key(&format!("{id}:{}", rec.request_id.as_deref().unwrap_or("")));
        if !seen.insert(k) {
            return;
        }
        st.keys.push(k);
    }
    let e = Event {
        at,
        input: u.input_tokens.unwrap_or(0) + u.cache_creation_input_tokens.unwrap_or(0),
        cached: u.cache_read_input_tokens.unwrap_or(0),
        output: u.output_tokens.unwrap_or(0),
        credits: 0.0,
        model: models.id(msg.model.as_deref()),
    };
    if e.input + e.cached + e.output > 0 {
        st.events.push(e);
    }
}

fn codex_line(line: &str, st: &mut FileState, models: &mut Models) {
    let wanted = ["\"token_count\"", "\"turn_context\"", "\"session_meta\""];
    if !wanted.iter().any(|w| line.contains(w)) {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let Some(payload) = v.get("payload") else {
        return;
    };
    match str_field(&v, "type") {
        Some("session_meta") => {
            // Sub-agent threads count toward the session that spawned them.
            let parent = str_field(payload, "parent_thread_id").or_else(|| {
                payload
                    .pointer("/source/subagent/thread_spawn")
                    .and_then(|t| str_field(t, "parent_thread_id"))
            });
            if let Some(id) = parent.or_else(|| str_field(payload, "id")) {
                st.session = key(id);
            }
        }
        Some("turn_context") => st.model = models.id(str_field(payload, "model")),
        Some("event_msg") if str_field(payload, "type") == Some("token_count") => {
            let counts = |u: Option<&Value>| -> Option<[u64; 3]> {
                let u = u?;
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                Some([
                    n("input_tokens"),
                    n("cached_input_tokens"),
                    n("output_tokens"),
                ])
            };
            let info = payload.get("info");
            let Some(total) = counts(info.and_then(|i| i.get("total_token_usage"))) else {
                return;
            };
            let last = counts(info.and_then(|i| i.get("last_token_usage")));
            let delta = match st.totals {
                Some(prev) if total.iter().zip(prev).all(|(t, p)| *t >= p) => {
                    [total[0] - prev[0], total[1] - prev[1], total[2] - prev[2]]
                }
                // The first event of a resumed session, or totals that started over: only the
                // latest response is new.
                _ => last.unwrap_or(total),
            };
            st.totals = Some(total);
            let Some(at) = seconds(str_field(&v, "timestamp")) else {
                return;
            };
            if delta.iter().all(|d| *d == 0) {
                return;
            }
            // Codex counts cached tokens inside `input_tokens`.
            st.events.push(Event {
                at,
                input: delta[0].saturating_sub(delta[1]),
                cached: delta[1].min(delta[0]),
                output: delta[2],
                credits: 0.0,
                model: st.model,
            });
        }
        _ => {}
    }
}

fn kiro_line(st: &mut FileState, line: &str) {
    if !line.contains("\"usage_summary\"") {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let Some(payload) = v.get("payload") else {
        return;
    };
    if str_field(payload, "type") != Some("usage_summary") {
        return;
    }
    let Some(at) = seconds(str_field(&v, "timestamp")) else {
        return;
    };
    let credits: f64 = payload
        .get("promptTurnSummaries")
        .and_then(Value::as_array)
        .map(|s| {
            s.iter()
                .filter_map(|t| t.get("usage").and_then(Value::as_f64))
                .sum()
        })
        .unwrap_or(0.0);
    st.events.push(Event {
        at,
        input: 0,
        cached: 0,
        output: 0,
        credits: credits as f32,
        model: NO_MODEL,
    });
}

/// A Gemini chat: JSONL records keyed by message `id` (later ones replace earlier ones), or
/// one JSON document with a `messages` array in older versions. Rewound messages still count.
fn gemini_file(path: &Path, st: &mut FileState, models: &mut Models) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let mut messages: HashMap<String, Event> = HashMap::new();
    let mut take = |m: &Value, models: &mut Models| {
        let (Some(id), Some(tokens)) = (str_field(m, "id"), m.get("tokens")) else {
            return;
        };
        if str_field(m, "type") != Some("gemini") {
            return;
        }
        let Some(at) = seconds(str_field(m, "timestamp")) else {
            return;
        };
        let n = |k: &str| tokens.get(k).and_then(Value::as_u64).unwrap_or(0);
        // `input` includes cached tokens; thoughts are billed as output.
        let e = Event {
            at,
            input: n("input").saturating_sub(n("cached")) + n("tool"),
            cached: n("cached").min(n("input")),
            output: n("output") + n("thoughts"),
            credits: 0.0,
            model: models.id(str_field(m, "model")),
        };
        if e.input + e.cached + e.output > 0 {
            messages.insert(id.to_owned(), e);
        }
    };
    let mut records: Vec<Value> = Vec::new();
    if path.extension().is_some_and(|e| e == "json") {
        records.extend(serde_json::from_str::<Value>(&text).ok());
    } else {
        records.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok()),
        );
    }
    for (i, v) in records.iter().enumerate() {
        if i == 0
            && str_field(v, "kind") != Some("subagent")
            && let Some(id) = str_field(v, "sessionId")
        {
            st.session = key(id);
        }
        let set = v.get("$set");
        let lists = [v.get("messages"), set.and_then(|s| s.get("messages"))];
        for list in lists.into_iter().flatten().filter_map(Value::as_array) {
            list.iter().for_each(|m| take(m, models));
        }
        if set.is_none() {
            take(v, models);
        }
    }
    st.events.extend(messages.into_values());
}

/// Antigravity steps keep protobuf metadata: field 8 is when the step finished (field 1 when it
/// was created), field 9 the model usage of its generation (1 model, 2 input, 3 output, 4 cache
/// writes, 5 cache reads), and field 28 the usage of retried generations.
fn agy_db(path: &Path, st: &mut FileState, models: &mut Models) {
    let Ok(conn) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    // Model names: generation metadata pairs a usage record (field 4) with the name (field 19).
    let mut names: HashMap<u64, u16> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT data FROM gen_metadata")
        && let Ok(rows) = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))
    {
        for data in rows.flatten() {
            let top = fields(&data);
            let Some(generation) = bytes(&top, 1).map(fields) else {
                continue;
            };
            let model = bytes(&generation, 4).and_then(|u| int(&fields(u), 1));
            let name = bytes(&generation, 19).and_then(|n| std::str::from_utf8(n).ok());
            if let (Some(model), Some(name)) = (model, name) {
                names.insert(model, models.id(Some(name)));
            }
        }
    }
    let Ok(mut stmt) = conn.prepare("SELECT metadata FROM steps WHERE metadata IS NOT NULL") else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)) else {
        return;
    };
    for data in rows.flatten() {
        let top = fields(&data);
        // When the step finished, or else when it was created.
        let Some(at) = bytes(&top, 8)
            .or_else(|| bytes(&top, 1))
            .and_then(|t| int(&fields(t), 1))
        else {
            continue;
        };
        // Retried generations are listed in field 28, one of them mirroring the final usage.
        let primary = bytes(&top, 9).map(fields);
        let mut retries: Vec<_> = top
            .iter()
            .filter_map(|(f, v)| match v {
                Field::Bytes(b) if *f == 28 => bytes(&fields(b), 2).map(fields),
                _ => None,
            })
            .collect();
        let counts = |u: &[(u64, Field)]| [2, 3, 4, 5].map(|f| int(u, f).unwrap_or(0));
        if let Some(p) = &primary
            && let Some(i) = retries.iter().position(|r| counts(r) == counts(p))
        {
            retries.remove(i);
        }
        for u in primary.iter().chain(&retries) {
            let [input, output, written, read] = counts(u);
            let e = Event {
                at: at as i64,
                input: input + written,
                cached: read,
                output,
                credits: 0.0,
                model: int(u, 1)
                    .and_then(|m| names.get(&m).copied())
                    .unwrap_or(NO_MODEL),
            };
            if e.input + e.cached + e.output > 0 {
                st.events.push(e);
            }
        }
    }
}

enum Field<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The top-level fields of a protobuf message, stopping at anything malformed.
fn fields(buf: &[u8]) -> Vec<(u64, Field<'_>)> {
    fn varint(buf: &[u8], i: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *buf.get(*i)?;
            *i += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let Some(tag) = varint(buf, &mut i) else {
            break;
        };
        let value = match tag & 7 {
            0 => match varint(buf, &mut i) {
                Some(v) => Field::Int(v),
                None => break,
            },
            1 => {
                i += 8;
                Field::Fixed
            }
            2 => {
                let Some(n) = varint(buf, &mut i).and_then(|n| usize::try_from(n).ok()) else {
                    break;
                };
                let Some(b) = i.checked_add(n).and_then(|end| buf.get(i..end)) else {
                    break;
                };
                i += n;
                Field::Bytes(b)
            }
            5 => {
                i += 4;
                Field::Fixed
            }
            _ => break,
        };
        out.push((tag >> 3, value));
    }
    out
}

fn int(fields: &[(u64, Field)], n: u64) -> Option<u64> {
    fields.iter().find_map(|(f, v)| match v {
        Field::Int(x) if *f == n => Some(*x),
        _ => None,
    })
}

fn bytes<'a>(fields: &[(u64, Field<'a>)], n: u64) -> Option<&'a [u8]> {
    fields.iter().find_map(|(f, v)| match v {
        Field::Bytes(b) if *f == n => Some(*b),
        _ => None,
    })
}
