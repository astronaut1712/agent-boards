//! The logs layout: a column per agent, three or four side by side, with what its session log
//! says it did running down it as it happens: the prompts it was given, the tools it ran and
//! how they went, what it said back and what it asked. Agents at work come first; `←` and `→`
//! go to the agents before and after it, `↑` and `↓` back through the selected one's log and on.

use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Local, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::activity::{Ended, Entry, What};
use crate::board::{self, put};
use crate::graph::{Node, Pick};
use crate::guardview;
use crate::model::{Agent, Status};
use crate::theme::{self, Rgb};
use crate::util;
use crate::view::{self, Doing, ToolKind};

/// A column: its border and five lines of log.
pub const MIN_HEIGHT: u16 = 7;
/// Columns are at least this wide, and at most this many side by side.
const MIN_WIDTH: u16 = 40;
const MAX_COLUMNS: usize = 4;
/// Columns this wide inside say when each step happened.
const CLOCK_WIDTH: u16 = 40;
/// A step just logged shows brighter for this long, so that new ones are seen coming in.
const FRESH_SECS: f64 = 3.0;
/// Running a tool.
const TOOL: Rgb = Rgb(45, 212, 191);

/// What the layout drew, for the mouse and the arrow keys.
pub struct Drawn {
    pub targets: Vec<(Rect, Pick)>,
    /// The agents from left to right (scrolled out of view too): at work first.
    pub order: Vec<u32>,
}

/// The columns' order: agents at work first, then those that need you, are done, failed, idle,
/// and those without a log to read last; within each, the latest to act first.
fn order(nodes: &[Node]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&i| {
        let a = nodes[i].agent;
        let rank = match a.status {
            Status::Working => 0,
            Status::Input => 1,
            Status::Waiting => 2,
            Status::Failed => 3,
            Status::Idle => 4,
            Status::Running => 5,
        };
        let log = a.session.as_ref().map(|s| &s.log[..]).unwrap_or_default();
        let latest = log.last().and_then(|e| e.at).or(a.last_activity());
        (log.is_empty(), rank, Reverse(latest))
    });
    order
}

/// Draws a column per agent, `scroll` columns along (it follows the selected agent). `anchors`
/// holds where an agent's log was scrolled back to: the `seq` of the newest step shown.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    nodes: &[Node],
    anchors: &HashMap<u32, u64>,
    scroll: &mut usize,
    t: f64,
    now: DateTime<Utc>,
) -> Drawn {
    let order = order(nodes);
    let n = order.len();
    let columns = usize::from(area.width / MIN_WIDTH)
        .clamp(1, MAX_COLUMNS)
        .min(n.max(1));
    // When not all fit, the bottom line says how many more there are each way.
    let paged = n > columns && area.height > MIN_HEIGHT;
    let cols = if paged {
        Rect {
            height: area.height - 1,
            ..area
        }
    } else {
        area
    };
    if let Some(at) = order.iter().position(|&i| nodes[i].selected) {
        if at < *scroll {
            *scroll = at;
        } else if at >= *scroll + columns {
            *scroll = at + 1 - columns;
        }
    }
    *scroll = (*scroll).min(n.saturating_sub(columns));

    let mut targets = Vec::new();
    for (k, &i) in order.iter().skip(*scroll).take(columns).enumerate() {
        let rect = cell(cols, columns, k);
        let node = &nodes[i];
        let anchor = anchors.get(&node.agent.pid).copied();
        column(buf, rect, node, anchor, t, now);
        targets.push((rect, Pick::Agent(node.agent.pid)));
    }
    if paged {
        let y = area.bottom() - 1;
        let style = Style::new().fg(theme::MUTED.c()).bg(theme::FAINT.c());
        if *scroll > 0 {
            let text = format!(" ◂ {} more ", *scroll);
            put(buf, area.x + 1, y, &text, area.width, style);
        }
        let after = n - *scroll - columns;
        if after > 0 {
            let text = format!(" {after} more ▸ ");
            let x = area.right().saturating_sub(text.width() as u16 + 1);
            put(buf, x, y, &text, area.width, style);
        }
    }
    Drawn {
        targets,
        order: order.iter().map(|&i| nodes[i].agent.pid).collect(),
    }
}

/// Where column `k` goes: the columns share the width.
fn cell(area: Rect, columns: usize, k: usize) -> Rect {
    let (columns, k) = (columns as u16, k as u16);
    let (w, spare) = (area.width / columns, area.width % columns);
    Rect::new(
        area.x + w * k + k.min(spare),
        area.y,
        w + u16::from(k < spare),
        area.height,
    )
}

fn column(
    buf: &mut Buffer,
    area: Rect,
    node: &Node,
    anchor: Option<u64>,
    t: f64,
    now: DateTime<Utc>,
) {
    let a = node.agent;
    let sc = theme::status(a.status);
    let ac = theme::agent(a.kind);
    let bg = if node.selected {
        theme::CARD_SELECTED
    } else {
        theme::CARD
    };
    let mut border = theme::BORDER.mix(sc, 0.35);
    if node.selected {
        border = ac.mix(theme::WHITE, 0.2);
    }
    if a.status == Status::Input {
        border = sc.mix(theme::BORDER, 0.7 * theme::pulse(t, 1.2));
    }
    if let Some(p) = node.fx.flash {
        border = theme::WHITE.mix(border, theme::ease_out(p));
    }
    let inner = area.inner(Margin::new(2, 1));
    let shown = lines(a, anchor, inner, t, now);

    // Its name on the left of the top edge, the agent on the right; at the bottom, how much of
    // its log is out of view above and below, what the guard flagged, and its status.
    let room = usize::from(area.width.saturating_sub(a.kind.label().width() as u16 + 8));
    let name = vec![
        Span::raw(" "),
        Span::styled(a.status.symbol(), Style::new().fg(sc.c())),
        Span::styled(
            format!(" {} ", util::truncate(a.name(), room)),
            Style::new()
                .fg(theme::TEXT.c())
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let kind = Span::styled(
        format!(" {} ", a.kind.label()),
        Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
    );
    let since = view::since(a).map(|s| format!(" · {}", util::fmt_duration(now - s)));
    let status = Span::styled(
        format!(" {}{} ", status_label(a.status), since.unwrap_or_default()),
        Style::new().fg(sc.mix(theme::DIM, 0.3).c()),
    );
    let mut lower = vec![Span::raw(" ")];
    if shown.earlier > 0 {
        let style = Style::new().fg(theme::MUTED.c());
        lower.push(Span::styled(format!("↑ {} ", shown.earlier), style));
    }
    if shown.newer > 0 {
        let style = Style::new()
            .fg(theme::TEXT.c())
            .add_modifier(Modifier::BOLD);
        lower.push(Span::styled(format!("↓ {} newer ", shown.newer), style));
    }
    if let Some((worst, n)) = guardview::summary(a) {
        let style = Style::new()
            .fg(guardview::color(worst).c())
            .add_modifier(Modifier::BOLD);
        lower.push(Span::styled(format!("▲ {n} "), style));
    }
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border.c()).bg(bg.c()))
        .style(Style::new().bg(bg.c()))
        .title_top(Line::from(name))
        .title_top(Line::from(kind).right_aligned())
        .title_bottom(Line::from(status).right_aligned());
    if lower.len() > 1 {
        block = block.title_bottom(Line::from(lower));
    }
    block.render(area, buf);

    if inner.width < 8 || inner.height == 0 {
        return;
    }
    let on = |style: Style| style.bg(bg.c());
    if shown.rows.is_empty() {
        let note = match a.session {
            None => "agent-boards can't read this agent's log",
            Some(_) => "nothing in its log yet",
        };
        let lines = util::wrap(note, usize::from(inner.width));
        for (k, l) in lines.iter().take(usize::from(inner.height)).enumerate() {
            put(buf, inner.x, inner.y + k as u16, l, inner.width, on(dim()));
        }
        return;
    }
    // Down from the top, as a terminal fills: the newest at the end.
    let clock = inner.width >= CLOCK_WIDTH;
    let mut shown_time: Option<String> = None;
    for (k, row) in shown.rows.iter().enumerate() {
        let y = inner.y + k as u16;
        let mut x = inner.x;
        if clock {
            // The time where it changes, so a burst of steps reads as one.
            let time = row.at.map(|at| clock_of(at, now));
            if let Some(time) = time.filter(|t| shown_time.as_ref() != Some(t)) {
                put(buf, x, y, &time, 5, on(dim()));
                shown_time = Some(time);
            }
            x += 6;
        }
        let right = inner.right();
        let mark_w = row.mark.as_ref().map_or(0, |(m, _)| m.width() as u16 + 1);
        let text_end = right.saturating_sub(mark_w);
        for (s, style) in &row.spans {
            let max = text_end.saturating_sub(x);
            if max == 0 {
                break;
            }
            let s = util::truncate(s, usize::from(max));
            x = put(buf, x, y, &s, max, on(*style));
        }
        if let Some((m, style)) = &row.mark {
            let w = m.width() as u16;
            put(buf, right.saturating_sub(w), y, m, w, on(*style));
        }
        // Just logged: brighter, fading to its own colors.
        let fresh = row
            .at
            .map(|at| 1.0 - (now - at).num_milliseconds() as f64 / 1000.0 / FRESH_SECS)
            .unwrap_or(0.0);
        if fresh > 0.0 {
            brighten(buf, y, inner.x, inner.right(), (fresh * 0.6) as f32);
        }
    }
}

fn brighten(buf: &mut Buffer, y: u16, from: u16, to: u16, amount: f32) {
    for x in from..to {
        if let Some(cell) = buf.cell_mut((x, y))
            && let Color::Rgb(r, g, b) = cell.fg
        {
            cell.set_fg(Rgb(r, g, b).mix(theme::WHITE, amount).c());
        }
    }
}

fn dim() -> Style {
    Style::new().fg(theme::DIM.c())
}

/// The status in words, for the column's lower edge.
fn status_label(s: Status) -> &'static str {
    match s {
        Status::Input => "needs you",
        Status::Working => "working",
        Status::Waiting => "waiting",
        Status::Failed => "failed",
        Status::Idle => "idle",
        Status::Running => "running",
    }
}

/// `14:02` today, the day for older steps.
fn clock_of(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    if (now - at).num_hours() < 20 {
        local.format("%H:%M").to_string()
    } else {
        local.format("%m-%d").to_string()
    }
}

/// A line of a column: when (for the first line of a step), what is on it, and a mark at its
/// right end (how a tool call went, and how long it took).
#[derive(Clone)]
struct Row {
    at: Option<DateTime<Utc>>,
    spans: Vec<(String, Style)>,
    mark: Option<(String, Style)>,
}

/// What a column shows of a log, and how many steps are out of view before and after it.
struct Shown {
    rows: Vec<Row>,
    earlier: usize,
    newer: usize,
}

/// The lines of an agent's column, top to bottom: as many of its steps as `inner` holds, up to
/// the newest (or the one scrolled back to), and after the newest what it is at right now when
/// its log doesn't say: asking, thinking, failed. The turn's prompt stays on top when the steps
/// after it push it out of view.
fn lines(a: &Agent, anchor: Option<u64>, inner: Rect, t: f64, now: DateTime<Utc>) -> Shown {
    let log: &[Entry] = a.session.as_ref().map(|s| &s.log[..]).unwrap_or_default();
    let height = usize::from(inner.height);
    let end = match anchor {
        Some(seq) => log
            .iter()
            .rposition(|e| e.seq <= seq)
            .map_or(log.len().min(1), |i| i + 1),
        None => log.len(),
    };
    let newer = log.len() - end;
    // Prompts and replies wrap onto more lines in taller columns.
    let wrap = if inner.height >= 12 { 3 } else { 2 };
    let clock = if inner.width >= CLOCK_WIDTH { 6 } else { 0 };
    let width = usize::from(inner.width.saturating_sub(clock));
    let live = matches!(a.status, Status::Working | Status::Input);
    let tail = match newer {
        0 => now_rows(a, log, t),
        _ => Vec::new(),
    };
    // The steps up to `end` in `height` lines, and the first of them shown.
    let fill = |height: usize| {
        let mut out = tail.clone();
        let mut first = end;
        for i in (0..end).rev() {
            let room = height.saturating_sub(out.len());
            if room == 0 {
                break;
            }
            let mut lines = entry_rows(&log[i], width, wrap.min(room), live, now, t);
            lines.truncate(room);
            lines.extend(out);
            out = lines;
            first = i;
        }
        out.truncate(height);
        (out, first)
    };
    let (rows, first) = fill(height);
    let prompt = log[..end]
        .iter()
        .rposition(|e| e.what == What::Prompt)
        .filter(|&p| p < first && height >= 4);
    let (rows, first) = match prompt {
        Some(p) => {
            let mut pinned = entry_rows(&log[p], width, 1, live, now, t);
            let (rest, first) = fill(height - pinned.len());
            pinned.extend(rest);
            (pinned, first)
        }
        None => (rows, first),
    };
    Shown {
        rows,
        earlier: first,
        newer,
    }
}

/// What the agent is at right now, when the end of its log doesn't say it.
fn now_rows(a: &Agent, log: &[Entry], t: f64) -> Vec<Row> {
    if log.is_empty() {
        return Vec::new();
    }
    let last = log.last().map(|e| &e.what);
    let running = matches!(last, Some(What::Tool { ended: None, .. }));
    let row = |glyph: String, text: String, color: Rgb| Row {
        at: None,
        spans: vec![
            (format!("{glyph} "), Style::new().fg(color.c())),
            (text, Style::new().fg(color.c())),
        ],
        mark: None,
    };
    let detail = a.detail.as_deref().map(|d| util::one_line(d, 200));
    match a.status {
        Status::Input if last != Some(&What::Asks) => vec![row(
            "◆".into(),
            detail.unwrap_or_else(|| "needs you".into()),
            theme::status(Status::Input),
        )],
        Status::Failed if last != Some(&What::Error) => vec![row(
            "✕".into(),
            detail.unwrap_or_else(|| "failed".into()),
            theme::status(Status::Failed),
        )],
        Status::Working if !running => match view::doing(a) {
            Some(Doing::Tool { kind, name, arg }) => vec![row(
                kind.icon().into(),
                match arg {
                    Some(arg) => format!("{name} {arg}"),
                    None => name,
                },
                TOOL,
            )],
            _ => vec![row(
                board::spinner(t).to_string(),
                "thinking".into(),
                theme::MUTED,
            )],
        },
        _ => Vec::new(),
    }
}

/// The lines of one step: one, or up to `wrap` for a prompt, a reply, a question or an error.
/// `live`: the agent is at work (or asking), so a tool call without an end yet still runs.
fn entry_rows(
    e: &Entry,
    width: usize,
    wrap: usize,
    live: bool,
    now: DateTime<Utc>,
    t: f64,
) -> Vec<Row> {
    let text = Style::new().fg(theme::TEXT.c());
    let muted = Style::new().fg(theme::MUTED.c());
    let (glyph, glyph_style, body_style) = match &e.what {
        What::Prompt => (
            "›",
            text.add_modifier(Modifier::BOLD),
            text.add_modifier(Modifier::BOLD),
        ),
        What::Reply => ("•", muted, text),
        What::Asks => {
            let c = Style::new().fg(theme::status(Status::Input).c());
            ("◆", c, c)
        }
        What::Error => {
            let c = Style::new().fg(theme::status(Status::Failed).c());
            ("✕", c, c)
        }
        What::Sub { .. } => ("↳", muted, muted),
        What::Tool { name, ended, .. } => {
            return vec![tool_row(e, name, *ended, live, now, t)];
        }
    };
    let mark = match &e.what {
        What::Sub { ok: Some(ok) } => Some(ended_mark(*ok, None)),
        _ => None,
    };
    let lines = util::wrap(&e.text, width.saturating_sub(2).max(1));
    let cut = lines.len() > wrap;
    let mut out = Vec::new();
    for (i, line) in lines.into_iter().take(wrap).enumerate() {
        let line = if cut && i + 1 == wrap {
            util::truncate(&format!("{line} …"), width.saturating_sub(2))
        } else {
            line
        };
        out.push(Row {
            at: (i == 0).then_some(e.at).flatten(),
            spans: vec![
                (
                    format!("{} ", if i == 0 { glyph } else { " " }),
                    glyph_style,
                ),
                (line, body_style),
            ],
            mark: if i == 0 { mark.clone() } else { None },
        });
    }
    out
}

/// A tool call: its kind's glyph, its name and argument, and how it went or that it still runs
/// (a call that never ended in an agent no longer at work just stopped).
fn tool_row(
    e: &Entry,
    name: &str,
    ended: Option<Ended>,
    live: bool,
    now: DateTime<Utc>,
    t: f64,
) -> Row {
    let running = ended.is_none() && live;
    let glyph = if running {
        TOOL
    } else {
        TOOL.mix(theme::DIM, 0.55)
    };
    let mark = match ended {
        None if !running => None,
        None => {
            let took =
                e.at.map(|at| format!(" {}", util::fmt_duration(now - at)))
                    .unwrap_or_default();
            Some((
                format!("{}{took}", board::spinner(t)),
                Style::new().fg(TOOL.c()),
            ))
        }
        Some(end) => {
            let took = match (e.at, end.at) {
                (Some(from), Some(to)) if (to - from).num_seconds() >= 1 => Some(to - from),
                _ => None,
            };
            Some(ended_mark(end.ok, took))
        }
    };
    let muted = Style::new().fg(theme::MUTED.c());
    let mut spans = vec![
        (
            format!("{} ", ToolKind::of(name).icon()),
            Style::new().fg(glyph.c()),
        ),
        (name.to_owned(), muted.add_modifier(Modifier::BOLD)),
    ];
    if !e.text.is_empty() {
        spans.push((format!(" {}", e.text), muted));
    }
    Row {
        at: e.at,
        spans,
        mark,
    }
}

/// `✓ 3s` or `✕ 3s`: how a step ended, and how long it took when that is worth saying.
fn ended_mark(ok: bool, took: Option<chrono::Duration>) -> (String, Style) {
    let (glyph, color) = if ok {
        ("✓", theme::status(Status::Working).mix(theme::DIM, 0.4))
    } else {
        ("✕", theme::status(Status::Failed))
    };
    let took = took
        .map(|d| format!(" {}", util::fmt_duration(d)))
        .unwrap_or_default();
    (format!("{glyph}{took}"), Style::new().fg(color.c()))
}
