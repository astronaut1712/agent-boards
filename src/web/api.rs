//! What the web page reads, as JSON: the agents, one agent in full, what its terminal shows,
//! the mascots to draw them with, and what the page may do.
//!
//! Everything is masked the way the dashboard masks it: credential-looking values are hidden
//! (`util::redact`), and long texts are cut short.

use std::collections::BTreeMap;

use clap::ValueEnum;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use serde::Serialize;
use unicode_width::UnicodeWidthChar;

use crate::ansi;
use crate::answer;
use crate::collector::Snapshot;
use crate::guard::{Check, Level};
use crate::master::{Chat, Plan, Target};
use crate::model::{Agent, AgentKind, Status, SubAgent};
use crate::output::{self, StreamAgent};
use crate::sprites;
use crate::theme::{self, Rgb};
use crate::themes::Theme;
use crate::util;
use crate::view::{self, Sort};

/// A prompt or a reply is cut to this many characters.
const TEXT_MAX: usize = 6000;
/// A terminal is shown with at most this many lines: its screen and the scrollback asked for.
const SCREEN_LINES: usize = 4000;
/// Sub-agents listed per agent on the cards and the graph; its page lists up to `SUBS_ALL`.
const SUBS: usize = 6;
const SUBS_ALL: usize = 40;
/// The terminal's own colors on the page (`.term` in page.html), for reverse video.
const TERM_FG: Rgb = Rgb(238, 240, 245);
const TERM_BG: Rgb = Rgb(7, 8, 13);

#[derive(Serialize)]
struct State<'a> {
    /// The server's agent-boards version: a page from another one offers to reload.
    version: &'static str,
    /// When the snapshot was taken, in Unix seconds; 0 before the first one.
    at: i64,
    #[serde(flatten)]
    caps: Caps,
    /// The dashboard's theme (`c` there), which the page takes unless its own is chosen.
    theme: Theme,
    agents: Vec<WebAgent<'a>>,
}

/// What the page may do.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Caps {
    /// Show the agents' terminals (`serve --screen`).
    pub screen: bool,
    /// Send prompts (`serve --send`).
    pub send: bool,
    /// Signed in with the password: the page offers to sign out.
    pub login: bool,
    /// The page may ask the master (`--send`, with Claude Code or Codex installed).
    pub master: bool,
    /// How often the page asks again, in seconds: less often through the tunnel, where the
    /// phone is likely on mobile data.
    pub poll: u32,
    /// Whether this device may turn pushes on from here: `ok`, else what is missing
    /// (`password`, or `address`: one that stays the same).
    pub push: &'static str,
}

/// An agent on the page: the stream's shape, and what the cards and the graph show besides.
#[derive(Serialize)]
struct WebAgent<'a> {
    #[serde(flatten)]
    base: StreamAgent<'a>,
    model: Option<&'a str>,
    /// How full the context window is, 0-100.
    ctx: Option<f64>,
    branch: Option<&'a str>,
    /// The working folder, with `~` for home.
    cwd: Option<String>,
    /// The agent that started this one.
    parent: Option<u32>,
    /// When the process started, in Unix seconds.
    started: i64,
    /// Sub-agents: those at work first, then those that just finished.
    subs: Vec<Sub<'a>>,
    /// How many findings the guard has for it; `guard` lists the newest few.
    flags: usize,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    modes: &'a [String],
}

#[derive(Serialize)]
struct Sub<'a> {
    name: &'a str,
    running: bool,
    failed: bool,
    task: Option<String>,
    /// What it is doing now, or what it did last.
    activity: Option<String>,
    /// When it last did something, in Unix seconds.
    last: Option<i64>,
}

fn web_agent(a: &Agent, subs: usize) -> WebAgent<'_> {
    let s = a.session.as_ref();
    WebAgent {
        base: output::stream_agent(a),
        model: s.and_then(|s| s.model.as_deref()),
        ctx: s
            .and_then(|s| s.context_percent())
            .map(|p| (p * 10.0).round() / 10.0),
        branch: s.and_then(|s| s.git_branch.as_deref()),
        cwd: a.cwd.as_deref().map(util::short_path),
        parent: a.parent_agent,
        started: a.started_at.timestamp(),
        subs: s
            .map(|s| s.subagents.iter().take(subs).map(sub).collect())
            .unwrap_or_default(),
        flags: a.guard.len(),
        modes: &a.modes,
    }
}

fn sub(s: &SubAgent) -> Sub<'_> {
    Sub {
        name: &s.name,
        running: s.running,
        failed: s.failed,
        task: s.task.as_deref().map(|t| util::one_line(t, 200)),
        activity: s.activity.as_deref().map(|t| util::one_line(t, 200)),
        last: s.last_activity.map(|t| t.timestamp()),
    }
}

/// `/api/state`: the agents, in attention order, and what the page may do.
pub fn state(snapshot: Option<&Snapshot>, caps: Caps, theme: Theme) -> String {
    let Some(snapshot) = snapshot else {
        return json(&State {
            version: env!("CARGO_PKG_VERSION"),
            at: 0,
            caps,
            theme,
            agents: Vec::new(),
        });
    };
    let mut agents: Vec<&Agent> = snapshot.agents.iter().collect();
    view::sort(&mut agents, Sort::Attention);
    json(&State {
        version: env!("CARGO_PKG_VERSION"),
        at: snapshot.taken_at.timestamp(),
        caps,
        theme,
        agents: agents.into_iter().map(|a| web_agent(a, SUBS)).collect(),
    })
}

/// A prompt was typed into `pane`.
pub fn sent(pane: &str) -> String {
    json(&serde_json::json!({ "ok": true, "pane": pane }))
}

/// `/api/agents/<pid>/prompt`: the prompt the agent shows, its question and choices masked, or
/// `null`.
pub fn prompt(prompt: Option<&answer::Prompt>, pane: Option<&str>) -> String {
    let prompt = prompt.map(|p| answer::Prompt {
        question: p.question.as_deref().map(util::redact),
        choices: p
            .choices
            .iter()
            .map(|c| answer::Choice {
                key: c.key.clone(),
                label: util::redact(&c.label),
                selected: c.selected,
            })
            .collect(),
        style: p.style,
    });
    json(&serde_json::json!({ "prompt": prompt, "pane": pane }))
}

/// No prompt could be read, and why.
pub fn prompt_error(msg: &str) -> String {
    json(&serde_json::json!({ "prompt": null, "error": util::one_line(msg, 300) }))
}

/// The prompt was answered with the choice labeled `label`.
pub fn answered(label: &str, pane: &str) -> String {
    json(&serde_json::json!({ "ok": true, "label": util::redact(label), "pane": pane }))
}

/// The agent has this name now, or none.
pub fn named(name: Option<&str>) -> String {
    json(&serde_json::json!({ "ok": true, "name": name }))
}

/// A request to the master is on its way.
pub fn job_started(id: u64) -> String {
    json(&serde_json::json!({ "id": id }))
}

/// What became of one of the master's prompts.
#[derive(Debug, Clone, Serialize)]
pub struct Sent {
    /// Its place in the answer.
    pub step: usize,
    pub ok: bool,
    /// What was done, or what went wrong.
    pub text: String,
}

/// `/api/master/<id>`: thinking, or the master's answer and the prompts it proposes, or why it
/// couldn't answer; and what became of the prompts once they were sent.
pub fn job(
    id: u64,
    request: &str,
    took: std::time::Duration,
    result: Option<(Result<&Plan, &String>, Option<u64>)>,
    sent: Option<&[Sent]>,
) -> String {
    #[derive(Serialize)]
    struct Step {
        to: String,
        /// A new agent, started for it.
        new: bool,
        prompt: String,
        blocked: Option<String>,
    }
    let turn = result.as_ref().and_then(|(_, turn)| *turn);
    let (state, answer, steps, error) = match result.map(|(r, _)| r) {
        None => ("thinking", None, Vec::new(), None),
        Some(Ok(plan)) => (
            "done",
            Some(masked(&plan.answer)),
            plan.steps
                .iter()
                .map(|s| Step {
                    to: s.to.describe(),
                    new: matches!(s.to, Target::New { .. }),
                    prompt: masked(&s.prompt),
                    blocked: s.blocked.as_deref().map(|b| util::one_line(b, 300)),
                })
                .collect(),
            None,
        ),
        Some(Err(e)) => ("failed", None, Vec::new(), Some(util::one_line(e, 400))),
    };
    json(&serde_json::json!({
        "id": id,
        "state": state,
        "secs": took.as_secs(),
        "request": masked(request),
        "answer": answer,
        "steps": steps,
        "error": error,
        "sent": sent,
        // Its turn in the chat, once it is there.
        "turn": turn.map(|t| t.to_string()),
    }))
}

/// `/api/master`: the chat with the master, masked, and the request it is on, if any.
pub fn chat(chat: &Chat, thinking: Option<u64>) -> String {
    let now = chrono::Utc::now();
    let turns: Vec<serde_json::Value> = chat
        .turns
        .iter()
        .map(|t| {
            let proposed: Vec<serde_json::Value> = t
                .proposed
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "to": p.to,
                        "prompt": masked(&p.prompt),
                        "sent": p.sent.as_ref().map(|d| serde_json::json!({
                            "ok": d.ok,
                            "text": util::one_line(&masked(&d.text), 300),
                        })),
                    })
                })
                .collect();
            serde_json::json!({
                // In a string: a JavaScript number can't hold every id.
                "id": t.id.to_string(),
                "secs": (now - t.at).num_seconds().max(0),
                "request": masked(&t.request),
                "answer": masked(&t.answer),
                "proposed": proposed,
            })
        })
        .collect();
    json(&serde_json::json!({ "turns": turns, "thinking": thinking }))
}

/// What became of the master's prompts that were sent.
pub fn sent_steps(results: &[Sent]) -> String {
    json(&serde_json::json!({ "results": results }))
}

#[derive(Serialize)]
struct Detail<'a> {
    #[serde(flatten)]
    agent: WebAgent<'a>,
    /// Why it has its status: the pending tool, what it asks, the error.
    detail: Option<String>,
    session: Option<Session<'a>>,
    /// Everything the guard flagged, newest first.
    findings: Vec<Flag<'a>>,
    cpu: f32,
    memory: u64,
    procs: usize,
    /// The processes it started, newest first.
    children: Vec<Child<'a>>,
    /// The agents it started.
    spawned: Vec<u32>,
    command: &'a str,
}

#[derive(Serialize)]
struct Session<'a> {
    id: Option<&'a str>,
    title: Option<String>,
    version: Option<&'a str>,
    prompt: Option<String>,
    reply: Option<String>,
    ctx_tokens: Option<u64>,
    ctx_window: Option<u64>,
    total_tokens: Option<u64>,
    credits: Option<f64>,
}

#[derive(Serialize)]
struct Flag<'a> {
    id: &'a str,
    level: Level,
    check: Check,
    why: &'a str,
    what: String,
    by: Option<&'a str>,
    /// When, in Unix seconds.
    at: i64,
    count: u32,
}

#[derive(Serialize)]
struct Child<'a> {
    pid: u32,
    name: &'a str,
    command: &'a str,
    started: i64,
    cpu: f32,
}

/// `/api/agents/<pid>`: one agent with its session, all it was flagged for and its processes.
pub fn detail(snapshot: &Snapshot, a: &Agent) -> String {
    let session = a.session.as_ref().map(|s| Session {
        id: s.id.as_deref(),
        title: s
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| util::one_line(t, 300)),
        version: s.version.as_deref(),
        prompt: s
            .last_prompt
            .as_deref()
            .map(masked)
            .filter(|t| !t.is_empty()),
        reply: s
            .last_reply
            .as_deref()
            .map(masked)
            .filter(|t| !t.is_empty()),
        ctx_tokens: s.context_tokens,
        ctx_window: s.context_window,
        total_tokens: s.total_tokens,
        credits: s.credits,
    });
    json(&Detail {
        agent: web_agent(a, SUBS_ALL),
        detail: a.detail.as_deref().map(|d| util::one_line(d, 300)),
        session,
        findings: a
            .guard
            .iter()
            .rev()
            .map(|f| Flag {
                id: &f.id,
                level: f.level,
                check: f.check,
                why: &f.why,
                what: util::truncate(&f.what, 400),
                by: f.by.as_deref(),
                at: f.at.timestamp(),
                count: f.count,
            })
            .collect(),
        cpu: a.cpu,
        memory: a.memory,
        procs: a.process_count,
        children: a
            .children
            .iter()
            .take(5)
            .map(|c| Child {
                pid: c.pid,
                name: &c.name,
                command: &c.command,
                started: c.started_at.timestamp(),
                cpu: c.cpu,
            })
            .collect(),
        spawned: snapshot
            .agents
            .iter()
            .filter(|b| b.parent_agent == Some(a.pid))
            .map(|b| b.pid)
            .collect(),
        command: &a.command,
    })
}

/// A prompt or a reply as the page shows it: each line masked, cut to `TEXT_MAX` characters.
fn masked(text: &str) -> String {
    // Masked before it is cut, so a cut can't leave the start of a credential showing.
    let head: String = text.chars().take(TEXT_MAX * 2).collect();
    let lines: Vec<String> = head.lines().map(util::redact).collect();
    let all = lines.join("\n");
    let all = all.trim();
    if all.chars().count() <= TEXT_MAX {
        return all.to_owned();
    }
    let mut cut: String = all.chars().take(TEXT_MAX).collect();
    cut.push('…');
    cut
}

/// An error for the page, as `{"error": "…"}`.
pub fn error(msg: &str) -> String {
    json(&serde_json::json!({ "error": util::one_line(msg, 300) }))
}

#[derive(Serialize)]
struct Kind {
    name: &'static str,
    color: String,
    /// Where the dashboard puts this agent among the others.
    order: usize,
    full: sprites::Art,
    mini: sprites::Art,
}

/// `/api/sprites`: each agent's name, color and mascots, and the colors of the statuses.
pub fn sprites() -> String {
    let kinds: BTreeMap<&str, Kind> = AgentKind::value_variants()
        .iter()
        .enumerate()
        .map(|(order, &k)| {
            let color = theme::agent(k);
            let kind = Kind {
                name: k.display_name(),
                color: color.hex(),
                order,
                full: sprites::full(sprites::Set::Classic, k).art(color),
                mini: sprites::mini(sprites::Set::Classic, k).art(color),
            };
            (k.label(), kind)
        })
        .collect();
    let status: BTreeMap<&str, String> = Status::ALL
        .iter()
        .map(|&s| (s.label(), theme::status(s).hex()))
        .collect();
    json(&serde_json::json!({ "kinds": kinds, "status": status }))
}

/// A piece of a terminal line in one style. Only what differs from plain text is written.
#[derive(Serialize)]
struct Seg {
    t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bg: Option<String>,
    #[serde(skip_serializing_if = "no")]
    b: bool,
    /// Dim.
    #[serde(skip_serializing_if = "no")]
    d: bool,
    #[serde(skip_serializing_if = "no")]
    i: bool,
    #[serde(skip_serializing_if = "no")]
    u: bool,
    /// Crossed out.
    #[serde(skip_serializing_if = "no")]
    s: bool,
    /// The web link it is part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    l: Option<String>,
}

fn no(b: &bool) -> bool {
    !*b
}

/// `/api/agents/<pid>/screen`: what the agent's terminal pane shows, as lines of styled text.
pub fn screen(pane: &str, text: &str) -> String {
    #[derive(Serialize)]
    struct Screen<'a> {
        pane: &'a str,
        lines: Vec<Vec<Seg>>,
    }
    let ansi::Text { mut lines, links } = ansi::parse(text);
    // Blank rows under the last output.
    while lines
        .last()
        .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    {
        lines.pop();
    }
    let first = lines.len().saturating_sub(SCREEN_LINES);
    let lines = lines
        .iter()
        .enumerate()
        .skip(first)
        .map(|(i, line)| {
            let here: Vec<&ansi::Link> = links.iter().filter(|l| l.line == i).collect();
            segments(line, &here)
        })
        .collect();
    json(&Screen { pane, lines })
}

/// A line's styled pieces, split where web links begin and end.
fn segments(line: &Line<'_>, links: &[&ansi::Link]) -> Vec<Seg> {
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let masked = util::redact(&plain);
    if masked != plain {
        // Something on it looks like a credential. Masking moves the text, so the styles no
        // longer line up: the line keeps its first style, and its links are found again.
        let style = line.spans.first().map(|s| s.style).unwrap_or_default();
        return linked(&masked, style);
    }
    let link_at = |col: usize| {
        links
            .iter()
            .find(|l| (l.col..l.col + l.width).contains(&col))
            .map(|l| l.url.as_str())
    };
    let mut out = Vec::new();
    let mut col = 0;
    for span in &line.spans {
        let mut run = String::new();
        let mut url = None;
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            // A zero-width character stays with the one before it.
            let here = if w == 0 && !run.is_empty() {
                url
            } else {
                link_at(col)
            };
            if here != url && !run.is_empty() {
                out.push(seg(std::mem::take(&mut run), span.style, url));
            }
            url = here;
            run.push(c);
            col += w;
        }
        if !run.is_empty() {
            out.push(seg(run, span.style, url));
        }
    }
    out
}

/// Text in one style, with its web links marked.
fn linked(text: &str, style: Style) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut at = 0;
    for r in util::find_urls(text) {
        if r.start > at {
            out.push(seg(text[at..r.start].to_owned(), style, None));
        }
        out.push(seg(
            text[r.clone()].to_owned(),
            style,
            Some(&text[r.clone()]),
        ));
        at = r.end;
    }
    if at < text.len() {
        out.push(seg(text[at..].to_owned(), style, None));
    }
    out
}

fn seg(t: String, style: Style, url: Option<&str>) -> Seg {
    let m = style.add_modifier;
    let (mut fg, mut bg) = (style.fg.and_then(rgb), style.bg.and_then(rgb));
    if m.contains(Modifier::REVERSED) {
        (fg, bg) = (Some(bg.unwrap_or(TERM_BG)), Some(fg.unwrap_or(TERM_FG)));
    }
    Seg {
        t,
        fg: fg.map(Rgb::hex),
        bg: bg.map(Rgb::hex),
        b: m.contains(Modifier::BOLD),
        d: m.contains(Modifier::DIM),
        i: m.contains(Modifier::ITALIC),
        u: m.contains(Modifier::UNDERLINED),
        s: m.contains(Modifier::CROSSED_OUT),
        // A hyperlink's address isn't on screen: it gets masked on its own.
        l: url.map(util::redact),
    }
}

/// The 16 basic terminal colors, in tones that read well on the page's dark background.
const BASIC: [Rgb; 16] = [
    Rgb(44, 51, 67),
    Rgb(248, 113, 113),
    Rgb(74, 222, 128),
    Rgb(250, 204, 21),
    Rgb(96, 165, 250),
    Rgb(192, 132, 252),
    Rgb(34, 211, 238),
    Rgb(212, 212, 216),
    Rgb(100, 116, 139),
    Rgb(252, 165, 165),
    Rgb(134, 239, 172),
    Rgb(253, 224, 71),
    Rgb(147, 197, 253),
    Rgb(216, 180, 254),
    Rgb(103, 232, 249),
    Rgb(248, 250, 252),
];

fn rgb(c: Color) -> Option<Rgb> {
    let index = match c {
        Color::Reset => return None,
        Color::Rgb(r, g, b) => return Some(Rgb(r, g, b)),
        Color::Indexed(i) => i,
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
    };
    Some(xterm(index))
}

/// The xterm 256-color palette: the basic 16, a 6×6×6 color cube, then 24 grays.
fn xterm(i: u8) -> Rgb {
    match i {
        0..=15 => BASIC[usize::from(i)],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            Rgb(v, v, v)
        }
    }
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".into())
}
