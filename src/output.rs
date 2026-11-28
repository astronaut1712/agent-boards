//! One-shot output for `agent-boards list`, and the line format of `agent-boards stream`.

use std::io::{self, IsTerminal, Write};

use anyhow::Result;
use serde::Serialize;
use unicode_width::UnicodeWidthStr;

use crate::collector::Snapshot;
use crate::model::{Agent, AgentKind, Status};
use crate::util;
use crate::view::{self, Doing, Sort};

/// One line of `agent-boards stream`: the agents in attention order, in a small, stable shape
/// for other programs (the notch app reads it).
#[derive(Serialize)]
struct StreamLine<'a> {
    /// When the snapshot was taken, in Unix seconds.
    at: i64,
    agents: Vec<StreamAgent<'a>>,
}

#[derive(Serialize)]
struct StreamAgent<'a> {
    pid: u32,
    kind: AgentKind,
    name: &'static str,
    project: &'a str,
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
}

fn stream_agent(a: &Agent) -> StreamAgent<'_> {
    let line = |s: &str| util::one_line(s, 160);
    let doing = view::doing(a);
    let (kind, tool, tool_kind, what) = match &doing {
        Some(Doing::Tool { kind, name, arg }) => (
            Some("tool"),
            Some(name.clone()),
            Some(kind.name()),
            arg.as_deref().map(line),
        ),
        Some(Doing::Thinking) => (Some("thinking"), None, None, a.title().map(line)),
        None => {
            let text = view::activity_cell(a);
            (None, None, None, Some(util::truncate(&text, 160)))
        }
    };
    let s = a.session.as_ref();
    let since = match a.status {
        Status::Working | Status::Input => s.and_then(|s| s.turn_since).or(a.last_activity()),
        _ => a.last_activity().or(s.and_then(|s| s.turn_since)),
    };
    StreamAgent {
        pid: a.pid,
        kind: a.kind,
        name: a.kind.display_name(),
        project: &a.project,
        status: a.status,
        doing: kind,
        tool,
        tool_kind,
        what: what.filter(|w| !w.is_empty()),
        since: since.map(|t| t.timestamp()),
        subagents: s.map_or(0, |s| s.running_subagents().count()),
    }
}

/// Writes one snapshot as a JSON line and flushes it.
pub fn write_stream(out: &mut impl Write, snapshot: &Snapshot) -> io::Result<()> {
    let mut agents: Vec<&Agent> = snapshot.agents.iter().collect();
    view::sort(&mut agents, Sort::Attention);
    let line = StreamLine {
        at: snapshot.taken_at.timestamp(),
        agents: agents.into_iter().map(stream_agent).collect(),
    };
    serde_json::to_writer(&mut *out, &line).map_err(io::Error::other)?;
    writeln!(out)?;
    out.flush()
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
        "STATUS", "AGENT", "PROJECT", "LAST", "MODEL", "CTX", "UP", "CPU", "MEM", "PID", "ACTIVITY",
    ];
    let rows: Vec<(Status, [String; 11])> = agents
        .iter()
        .map(|a| {
            (
                a.status,
                [
                    format!("{} {}", a.status.symbol(), a.status.label()),
                    a.kind.label().to_owned(),
                    util::truncate(&a.project, 28),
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
