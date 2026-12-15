//! One-shot output for `agent-boards list`, and the line format of `agent-boards stream`.

use std::io::{self, IsTerminal, Write};

use anyhow::Result;
use serde::Serialize;
use unicode_width::UnicodeWidthStr;

use crate::collector::Snapshot;
use crate::guard::{Check, Finding, Level};
use crate::model::{Agent, AgentKind, Status};
use crate::themes::Theme;
use crate::update::Update;
use crate::util;
use crate::view::{self, Doing, Sort};

/// One line of `agent-boards stream`: the agents in attention order, in a small, stable shape
/// for other programs (the notch app reads it).
#[derive(Serialize)]
struct StreamLine<'a> {
    /// When the snapshot was taken, in Unix seconds.
    at: i64,
    agents: Vec<StreamAgent<'a>>,
    /// A newer agent-boards, when one is out.
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<&'a Update>,
    /// The dashboard's theme, which the notch app follows.
    theme: Theme,
}

/// One agent in the stream's shape. The web view adds to it.
#[derive(Serialize)]
pub(crate) struct StreamAgent<'a> {
    pid: u32,
    kind: AgentKind,
    name: &'static str,
    project: &'a str,
    /// The name it was given, when it was given one: shown instead of `project`.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
    status: Status,
    /// `thinking` or `tool` while working, when the logs tell.
    doing: Option<&'static str>,
    tool: Option<String>,
    tool_kind: Option<&'static str>,
    /// What it is doing or waiting on: one line, secrets masked.
    what: Option<String>,
    /// When the current state began, in Unix seconds.
    since: Option<i64>,
    /// Sub-agents at work.
    subagents: usize,
    /// The editor whose extension runs it (`VS Code`), instead of a terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    editor: Option<&'a str>,
    /// What the guard flagged, newest first (the last few).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    guard: Vec<StreamFinding<'a>>,
}

#[derive(Serialize)]
struct StreamFinding<'a> {
    /// The same for the same occurrence, so a reader can tell new ones.
    id: &'a str,
    level: Level,
    check: Check,
    why: &'a str,
    what: String,
    /// When, in Unix seconds.
    at: i64,
    count: u32,
}

/// What an agent is doing or waiting on, in one line with secrets masked: the stream's
/// `what`, and the body of a push about it.
pub(crate) fn what(a: &Agent) -> Option<String> {
    what_of(a, view::doing(a).as_ref())
}

fn what_of(a: &Agent, doing: Option<&Doing>) -> Option<String> {
    let line = |s: &str| util::one_line(s, 160);
    match doing {
        Some(Doing::Tool { arg, .. }) => arg.as_deref().map(line),
        Some(Doing::Thinking) => a.title().map(line),
        None => Some(util::truncate(&view::activity_cell(a), 160)),
    }
    .filter(|w| !w.is_empty())
}

pub(crate) fn stream_agent(a: &Agent) -> StreamAgent<'_> {
    let doing = view::doing(a);
    let (kind, tool, tool_kind) = match &doing {
        Some(Doing::Tool { kind, name, .. }) => {
            (Some("tool"), Some(name.clone()), Some(kind.name()))
        }
        Some(Doing::Thinking) => (Some("thinking"), None, None),
        None => (None, None, None),
    };
    let what = what_of(a, doing.as_ref());
    let s = a.session.as_ref();
    let since = view::since(a);
    StreamAgent {
        pid: a.pid,
        kind: a.kind,
        name: a.kind.display_name(),
        project: &a.project,
        label: a.label.as_deref(),
        status: a.status,
        doing: kind,
        tool,
        tool_kind,
        what,
        since: since.map(|t| t.timestamp()),
        subagents: s.map_or(0, |s| s.running_subagents().count()),
        editor: a.editor.as_ref().map(|e| e.name.as_str()),
        guard: a
            .guard
            .iter()
            .rev()
            .take(8)
            .map(|f| StreamFinding {
                id: &f.id,
                level: f.level,
                check: f.check,
                why: &f.why,
                what: util::truncate(&f.what, 160),
                at: f.at.timestamp(),
                count: f.count,
            })
            .collect(),
    }
}

/// Writes one snapshot as a JSON line, with the newer version if one is out and the
/// dashboard's theme, and flushes it.
pub fn write_stream(
    out: &mut impl Write,
    snapshot: &Snapshot,
    update: Option<&Update>,
    theme: Theme,
) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &stream_line(snapshot, update, theme))
        .map_err(io::Error::other)?;
    writeln!(out)?;
    out.flush()
}

/// One snapshot in the stream's shape: the agents in attention order, in the small, stable
/// form other programs read (the notch app and the web view).
pub fn stream_json(snapshot: &Snapshot, theme: Theme) -> String {
    serde_json::to_string(&stream_line(snapshot, None, theme)).unwrap_or_else(|_| "{}".into())
}

fn stream_line<'a>(
    snapshot: &'a Snapshot,
    update: Option<&'a Update>,
    theme: Theme,
) -> StreamLine<'a> {
    let mut agents: Vec<&Agent> = snapshot.agents.iter().collect();
    view::sort(&mut agents, Sort::Attention);
    StreamLine {
        at: snapshot.taken_at.timestamp(),
        agents: agents.into_iter().map(stream_agent).collect(),
        update,
        theme,
    }
}

pub fn print_json(snapshot: &Snapshot, sort: Sort) -> Result<()> {
    let mut agents: Vec<&Agent> = snapshot.agents.iter().collect();
    view::sort(&mut agents, sort);
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, &agents)?;
    writeln!(out)?;
    Ok(())
}

pub fn print_table(snapshot: &Snapshot, sort: Sort) -> Result<()> {
    let stdout = io::stdout();
    let tty = stdout.is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let mut out = stdout.lock();

    if snapshot.agents.is_empty() {
        writeln!(out, "No running agents found.")?;
        return Ok(());
    }

    let now = snapshot.taken_at;
    let mut agents: Vec<&Agent> = snapshot.agents.iter().collect();
    view::sort(&mut agents, sort);

    const HEADERS: [&str; 11] = [
        "STATUS", "AGENT", "NAME", "LAST", "MODEL", "CTX", "UP", "CPU", "MEM", "PID", "ACTIVITY",
    ];
    let rows: Vec<(Status, [String; 11])> = agents
        .iter()
        .map(|a| {
            (
                a.status,
                [
                    format!("{} {}", a.status.symbol(), a.status.label()),
                    a.kind.label().to_owned(),
                    util::truncate(a.name(), 28),
                    view::last_cell(a, now),
                    util::truncate(&view::model_cell(a), 22),
                    view::ctx_cell(a),
                    view::uptime_cell(a, now),
                    view::cpu_cell(a.cpu),
                    util::fmt_bytes(a.memory),
                    a.pid.to_string(),
                    view::activity_cell(a),
                ],
            )
        })
        .collect();

    let mut widths: Vec<usize> = HEADERS.iter().map(|h| h.width()).collect();
    for (_, row) in &rows {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.width());
        }
    }
    // Fit the last column to the terminal when printing interactively.
    let used: usize = widths[..10].iter().map(|w| w + 2).sum();
    let term_width = if tty {
        ratatui::crossterm::terminal::size()
            .map(|(w, _)| w as usize)
            .unwrap_or(160)
    } else {
        usize::MAX
    };
    let activity_width = term_width.saturating_sub(used).max(20);

    let line = |cells: &[String], status: Option<Status>| -> String {
        let mut s = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i == 10 {
                s.push_str(&util::truncate(cell, activity_width));
                break;
            }
            let padded = format!(
                "{cell}{}",
                " ".repeat(widths[i].saturating_sub(cell.width()))
            );
            match (i, status) {
                (0, Some(st)) if color => s.push_str(&format!("{}{padded}\x1b[0m", ansi(st))),
                _ => s.push_str(&padded),
            }
            s.push_str("  ");
        }
        s.trim_end().to_owned()
    };

    let header: Vec<String> = HEADERS.iter().map(|h| h.to_string()).collect();
    let header = line(&header, None);
    if color {
        writeln!(out, "\x1b[1m{header}\x1b[0m")?;
    } else {
        writeln!(out, "{header}")?;
    }
    for (status, row) in &rows {
        writeln!(out, "{}", line(row, Some(*status)))?;
    }
    Ok(())
}

fn ansi(s: Status) -> &'static str {
    match s {
        Status::Input => "\x1b[1;95m",
        Status::Waiting => "\x1b[1;33m",
        Status::Failed => "\x1b[1;91m",
        Status::Working => "\x1b[92m",
        Status::Idle => "\x1b[90m",
        Status::Running => "\x1b[37m",
    }
}

/// `agent-boards guard`: what the guard flagged, newest first.
pub fn print_guard(snapshot: &Snapshot) -> Result<()> {
    let stdout = io::stdout();
    let tty = stdout.is_terminal();
    let color = tty && std::env::var_os("NO_COLOR").is_none();
    let mut out = stdout.lock();
    let mut found: Vec<(&Agent, &Finding)> = snapshot
        .agents
        .iter()
        .flat_map(|a| a.guard.iter().map(move |f| (a, f)))
        .collect();
    found.sort_by_key(|(_, f)| std::cmp::Reverse(f.at));
    if found.is_empty() {
        writeln!(
            out,
            "Nothing flagged in what the running agents' logs and processes show."
        )?;
        return Ok(());
    }
    const HEADERS: [&str; 6] = ["LEVEL", "AGENT", "CHECK", "WHEN", "WHY", "WHAT"];
    let now = snapshot.taken_at;
    let rows: Vec<(Level, [String; 6])> = found
        .iter()
        .map(|(a, f)| {
            let mut why = f.why.clone();
            if f.count > 1 {
                why.push_str(&format!(" ×{}", f.count));
            }
            if let Some(by) = &f.by {
                why.push_str(&format!(" (↳ {by})"));
            }
            (
                f.level,
                [
                    f.level.label().to_owned(),
                    format!(
                        "{} · {} · {}",
                        a.kind.label(),
                        util::truncate(a.name(), 24),
                        a.pid
                    ),
                    f.check.label().to_owned(),
                    format!("{} ago", util::fmt_duration(now - f.at)),
                    util::truncate(&why, 52),
                    f.what.clone(),
                ],
            )
        })
        .collect();
    let mut widths: Vec<usize> = HEADERS.iter().map(|h| h.width()).collect();
    for (_, row) in &rows {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.width());
        }
    }
    let used: usize = widths[..5].iter().map(|w| w + 2).sum();
    let term_width = if tty {
        ratatui::crossterm::terminal::size()
            .map(|(w, _)| w as usize)
            .unwrap_or(160)
    } else {
        usize::MAX
    };
    let what_width = term_width.saturating_sub(used).max(20);
    let line = |cells: &[String], level: Option<Level>| -> String {
        let mut s = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i == 5 {
                s.push_str(&util::truncate(cell, what_width));
                break;
            }
            let padded = format!(
                "{cell}{}",
                " ".repeat(widths[i].saturating_sub(cell.width()))
            );
            match (i, level) {
                (0, Some(l)) if color => {
                    let code = match l {
                        Level::Alert => "\x1b[1;91m",
                        Level::Warn => "\x1b[1;33m",
                    };
                    s.push_str(&format!("{code}{padded}\x1b[0m"));
                }
                _ => s.push_str(&padded),
            }
            s.push_str("  ");
        }
        s.trim_end().to_owned()
    };
    let header: Vec<String> = HEADERS.iter().map(|h| h.to_string()).collect();
    let header = line(&header, None);
    if color {
        writeln!(out, "\x1b[1m{header}\x1b[0m")?;
    } else {
        writeln!(out, "{header}")?;
    }
    for (level, row) in &rows {
        writeln!(out, "{}", line(row, Some(*level)))?;
    }
    Ok(())
}

/// `agent-boards guard --json`: each agent, its permission modes and what was flagged.
pub fn print_guard_json(snapshot: &Snapshot) -> Result<()> {
    #[derive(Serialize)]
    struct Entry<'a> {
        pid: u32,
        kind: AgentKind,
        project: &'a str,
        modes: &'a [String],
        findings: &'a [Finding],
    }
    let entries: Vec<Entry> = snapshot
        .agents
        .iter()
        .map(|a| Entry {
            pid: a.pid,
            kind: a.kind,
            project: &a.project,
            modes: &a.modes,
            findings: &a.guard,
        })
        .collect();
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, &entries)?;
    writeln!(out)?;
    Ok(())
}
