//! The overview under the board: what every agent has been doing over the last minutes, a feed
//! of recent changes, and today's usage per provider with totals.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, Phase, Sample, put};
use crate::graph::Pick;
use crate::model::{Agent, AgentKind, Status};
use crate::theme::{self, Rgb};
use crate::usage::{Report, Unit};
use crate::util;
use crate::view::{self, Doing};

/// How far back the activity lanes reach.
const SPAN: Duration = Duration::from_secs(15 * 60);
/// Running a tool, in the lanes.
const TOOL: Rgb = Rgb(45, 212, 191);
const LABEL_W: u16 = 18;
const EIGHTHS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// Something that happened to an agent, for the feed.
pub struct Event {
    pub at: DateTime<Local>,
    pub pid: u32,
    pub kind: AgentKind,
    pub project: String,
    pub glyph: String,
    pub color: Rgb,
    pub text: String,
}

pub struct Lane<'a> {
    pub agent: &'a Agent,
    pub history: Vec<Sample>,
    pub selected: bool,
}

fn tool_line(d: &Doing) -> Option<(String, Rgb, String)> {
    match d {
        Doing::Tool { kind, name, arg } => Some((
            kind.icon().to_owned(),
            TOOL,
            util::one_line(
                &match arg {
                    Some(a) => format!("{name} {a}"),
                    None => name.clone(),
                },
                200,
            ),
        )),
        Doing::Thinking => None,
    }
}

/// The feed line for the status an agent is in now.
fn status_line(a: &Agent, from_working: bool) -> (String, Rgb, String) {
    let detail = a.detail.as_deref().map(|d| util::one_line(d, 200));
    let working = || ("●".into(), theme::status(Status::Working), "working".into());
    match a.status {
        Status::Working => match view::doing(a) {
            Some(Doing::Thinking) => ("∘".into(), theme::WHITE, "thinking".into()),
            Some(d) => tool_line(&d).unwrap_or_else(working),
            None => working(),
        },
        Status::Waiting if from_working => (
            "✓".into(),
            theme::status(Status::Waiting),
            "finished its turn".into(),
        ),
        Status::Waiting => (
            "◔".into(),
            theme::status(Status::Waiting),
            "waiting for you".into(),
        ),
        Status::Input => (
            "◆".into(),
            theme::status(Status::Input),
            format!("needs you: {}", detail.unwrap_or_else(|| "input".into())),
        ),
        Status::Failed => (
            "✕".into(),
            theme::status(Status::Failed),
            format!("failed: {}", detail.unwrap_or_default()),
        ),
        Status::Idle => ("○".into(), theme::DIM, "idle".into()),
        Status::Running => ("◌".into(), theme::DIM, "running".into()),
    }
}

/// What an agent was last seen doing and since when, to start the feed with when the
/// dashboard opens. Idle agents and anything older than half a day are left out.
pub fn seed(a: &Agent) -> Option<(DateTime<Local>, (String, Rgb, String))> {
    if matches!(a.status, Status::Idle | Status::Running) {
        return None;
    }
    let s = a.session.as_ref()?;
    let since = s.turn_since.or(s.last_activity)?;
    if (chrono::Utc::now() - since).num_hours() >= 12 {
        return None;
    }
    Some((since.with_timezone(&Local), status_line(a, true)))
}

/// What changed in an agent between two snapshots, as feed lines: (glyph, color, text).
pub fn changes(old: &Agent, new: &Agent) -> Vec<(String, Rgb, String)> {
    let mut out = Vec::new();
    let line = |s: &str| util::one_line(s, 200);
    let (was, now) = (view::doing(old), view::doing(new));
    if old.status != new.status {
        out.push(status_line(new, old.status == Status::Working));
    } else if new.status == Status::Working
        && let Some(d) = now.filter(|d| was.as_ref() != Some(d))
        && let Some(change) = tool_line(&d)
    {
        out.push(change);
    }

    // Sub-agents starting and finishing.
    let running = |a: &Agent| -> Vec<(String, String, Option<String>)> {
        a.session
            .as_ref()
            .map(|s| {
                s.running_subagents()
                    .map(|sub| (sub.id.clone(), sub.name.clone(), sub.task.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (before, after) = (running(old), running(new));
    let ac = theme::agent(new.kind);
    for (id, name, task) in &after {
        if !before.iter().any(|(b, _, _)| b == id) {
            let what = task
                .as_deref()
                .map(|t| format!(": {}", line(t)))
                .unwrap_or_default();
            out.push(("↳".into(), ac, format!("{name} started{what}")));
        }
    }
    for (id, name, _) in &before {
        if !after.iter().any(|(a, _, _)| a == id) {
            let failed = new
                .session
                .as_ref()
                .and_then(|s| s.subagents.iter().find(|s| &s.id == id))
                .is_some_and(|s| s.failed);
            out.push(if failed {
                (
                    "✕".into(),
                    theme::status(Status::Failed),
                    format!("{name} failed"),
                )
            } else {
                ("✓".into(), theme::DIM, format!("{name} finished"))
            });
        }
    }
    out
}

pub struct Overview<'a> {
    pub lanes: Vec<Lane<'a>>,
    pub events: &'a VecDeque<Event>,
    pub usage: Option<&'a Report>,
    pub reading: bool,
    pub agents: &'a [Agent],
    /// How long the dashboard has been watching: the lanes cover at most this much.
    pub uptime: Duration,
}

/// Draws the panels that fit, widest first, and returns what can be clicked.
pub fn draw(buf: &mut Buffer, area: Rect, o: &Overview, t: f64) -> Vec<(Rect, Pick)> {
    let mut targets = Vec::new();
    if area.height < 5 || area.width < 40 {
        return targets;
    }
    let w = area.width;
    let side_w = if w >= 120 { 44 } else { 0 };
    let recent_w = if w >= 84 {
        (w * 3 / 10).clamp(36, 64)
    } else {
        0
    };
    let activity_w = w - side_w - recent_w;
    let activity = Rect::new(area.x, area.y, activity_w, area.height);
    lanes(buf, activity, o, t, &mut targets);
    if recent_w > 0 {
        let rect = Rect::new(area.x + activity_w, area.y, recent_w, area.height);
        recent(buf, rect, o, &mut targets);
    }
    if side_w > 0 {
        // Usage on top, as tall as its providers need; what waits on you below.
        let providers = o.usage.map_or(1, |r| {
            r.providers
                .values()
                .filter(|u| u.day.total.requests > 0)
                .count()
                .max(1)
        }) as u16;
        let x = area.right() - side_w;
        let usage_h = if area.height >= providers + 3 + 5 {
            providers + 3
        } else {
            area.height
        };
        today(buf, Rect::new(x, area.y, side_w, usage_h), o, t);
        if usage_h < area.height {
            let rest = Rect::new(x, area.y + usage_h, side_w, area.height - usage_h);
            waiting(buf, rest, o, &mut targets);
        }
    }
    targets
}

fn panel(buf: &mut Buffer, area: Rect, title: &str, right: &str) -> Rect {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BORDER.c()))
        .title(Line::styled(
            format!(" {title} "),
            Style::new()
                .fg(theme::TEXT.c())
                .add_modifier(Modifier::BOLD),
        ))
        .title_top(Line::styled(right.to_owned(), Style::new().fg(theme::DIM.c())).right_aligned());
    let inner = block.inner(area);
    block.render(area, buf);
    Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    }
}

/// The color of a moment in an agent's history.
fn shade(s: &Sample) -> Rgb {
    match (s.status, s.phase) {
        (Status::Working, Phase::Tool) => TOOL,
        (Status::Working, _) => theme::status(Status::Working),
        (Status::Waiting, _) => theme::status(Status::Waiting).mix(theme::BG, 0.35),
        (Status::Idle | Status::Running, _) => theme::FAINT,
        (s, _) => theme::status(s),
    }
}

/// Which of several samples in one cell to show: the busiest or most urgent.
fn weight(s: &Sample) -> u8 {
    match (s.status, s.phase) {
        (Status::Input, _) => 7,
        (Status::Failed, _) => 6,
        (Status::Working, Phase::Tool) => 5,
        (Status::Working, _) => 4,
        (Status::Waiting, _) => 3,
        (Status::Idle, _) => 2,
        (Status::Running, _) => 1,
    }
}

/// One lane per agent: a cell per slice of the last minutes, colored by what it was doing.
/// The lanes widen their reach as the dashboard runs longer, up to `SPAN`.
fn lanes(buf: &mut Buffer, area: Rect, o: &Overview, t: f64, targets: &mut Vec<(Rect, Pick)>) {
    let cells = area.width.saturating_sub(4 + LABEL_W).max(1);
    let reach = [1, 2, 5, 10, 15]
        .map(|m| Duration::from_secs(m * 60))
        .into_iter()
        .find(|d| *d >= o.uptime)
        .unwrap_or(SPAN);
    let slice = reach / u32::from(cells);
    let span = util::fmt_duration(chrono::Duration::from_std(reach).unwrap_or_default());
    let inner = panel(buf, area, "activity", &format!(" last {span} "));
    if inner.height < 2 {
        return;
    }
    let lanes_h = usize::from(inner.height - 1);
    // With room to spare, each bar gets a row above it that marks where tool calls started.
    let step = if lanes_h >= 2 * o.lanes.len() { 2 } else { 1 };
    let shown = (lanes_h / step).min(o.lanes.len());
    let now = Instant::now();
    for (row, lane) in o.lanes.iter().take(shown).enumerate() {
        let top = inner.y + (row * step) as u16;
        let y = top + step as u16 - 1;
        let a = lane.agent;
        let bg = if lane.selected {
            theme::CARD_SELECTED
        } else {
            theme::BG
        };
        if lane.selected {
            buf.set_style(
                Rect::new(inner.x, top, inner.width, step as u16),
                Style::new().bg(bg.c()),
            );
        }
        let sc = theme::status(a.status);
        let symbol = if a.status == Status::Working {
            board::spinner(t).to_string()
        } else {
            a.status.symbol().to_owned()
        };
        let x = put(
            buf,
            inner.x,
            y,
            &symbol,
            1,
            Style::new().fg(sc.c()).bg(bg.c()),
        ) + 1;
        let name = util::truncate(&a.project, usize::from(LABEL_W - 3));
        let style = Style::new()
            .fg(theme::agent(a.kind).c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);
        put(buf, x, y, &name, LABEL_W - 2, style);

        // Newest at the right edge.
        let x0 = inner.x + LABEL_W;
        let width = inner.width.saturating_sub(LABEL_W).min(cells);
        let mut cell: Vec<Option<Sample>> = vec![None; usize::from(width)];
        for s in &lane.history {
            let age = now.saturating_duration_since(s.at);
            let back = (age.as_secs_f64() / slice.as_secs_f64().max(0.001)) as usize;
            let Some(i) = usize::from(width).checked_sub(back + 1) else {
                continue;
            };
            if cell[i].is_none_or(|c| weight(s) >= weight(&c)) {
                cell[i] = Some(*s);
            }
        }
        // Slices shorter than the refresh interval fall between samples: carry the last one
        // forward, from the agent's first sample on.
        let mut last = None;
        for c in &mut cell {
            match c {
                Some(s) => last = Some(*s),
                None => *c = last,
            }
        }
        for (i, c) in cell.iter().enumerate() {
            let (glyph, color) = match c {
                Some(s) => ("▆", shade(s)),
                None => ("·", theme::FAINT.mix(theme::BG, 0.5)),
            };
            if c.is_some() || i % 4 == 0 {
                let style = Style::new().fg(color.c()).bg(bg.c());
                put(buf, x0 + i as u16, y, glyph, 1, style);
            }
            // Where a tool call started, its icon above the bar.
            let tool = c.and_then(|s| s.tool);
            let before = i.checked_sub(1).and_then(|j| cell[j]).and_then(|s| s.tool);
            if step == 2
                && let Some(kind) = tool.filter(|k| before != Some(*k))
            {
                let style = Style::new().fg(TOOL.c()).bg(bg.c());
                put(buf, x0 + i as u16, top, kind.icon(), 1, style);
            }
        }
        let rect = Rect::new(area.x, top, area.width, step as u16);
        targets.push((rect, Pick::Agent(a.pid)));
    }
    if o.lanes.len() > shown {
        let more = format!("+{} more", o.lanes.len() - shown);
        let y = inner.y + (shown * step) as u16 - 1;
        let x = inner.right().saturating_sub(more.width() as u16);
        put(
            buf,
            x,
            y,
            &more,
            more.width() as u16,
            Style::new().fg(theme::DIM.c()),
        );
    }

    // Time axis and a key for the colors.
    let y = inner.bottom() - 1;
    let dim = Style::new().fg(theme::DIM.c());
    let x0 = inner.x + LABEL_W;
    let width = inner.width.saturating_sub(LABEL_W).min(cells);
    let ago = format!("-{span}");
    put(buf, x0, y, &ago, ago.width() as u16, dim);
    put(buf, x0 + width.saturating_sub(3), y, "now", 3, dim);
    let key: [(&str, Rgb); 4] = [
        ("thinking", theme::status(Status::Working)),
        ("tool", TOOL),
        ("waiting", theme::status(Status::Waiting)),
        ("input", theme::status(Status::Input)),
    ];
    let key_w: u16 = key.iter().map(|(k, _)| k.width() as u16 + 4).sum();
    let mid = x0 + width / 2;
    let mut x = mid
        .saturating_sub(key_w / 2)
        .max(x0 + ago.width() as u16 + 2);
    if x + key_w <= x0 + width.saturating_sub(4) {
        for (k, color) in key {
            x = put(buf, x, y, "▆", 1, Style::new().fg(color.c())) + 1;
            x = put(buf, x, y, k, k.width() as u16, dim) + 2;
        }
    }
}

fn recent(buf: &mut Buffer, area: Rect, o: &Overview, targets: &mut Vec<(Rect, Pick)>) {
    let inner = panel(buf, area, "recent", "");
    if o.events.is_empty() {
        let msg = "status changes show up here";
        let x = inner.x + inner.width.saturating_sub(msg.width() as u16) / 2;
        let style = Style::new().fg(theme::DIM.c());
        put(buf, x, inner.y + inner.height / 2, msg, inner.width, style);
        return;
    }
    for (row, e) in o
        .events
        .iter()
        .rev()
        .take(usize::from(inner.height))
        .enumerate()
    {
        let y = inner.y + row as u16;
        let end = inner.right();
        let time = e.at.format("%H:%M:%S").to_string();
        let x = put(buf, inner.x, y, &time, 8, Style::new().fg(theme::DIM.c())) + 1;
        let x = put(buf, x, y, &e.glyph, 1, Style::new().fg(e.color.c())) + 1;
        let style = Style::new()
            .fg(theme::agent(e.kind).c())
            .add_modifier(Modifier::BOLD);
        let name = util::truncate(&e.project, 18);
        let x = put(buf, x, y, &name, end.saturating_sub(x), style) + 1;
        let text = util::truncate(&e.text, usize::from(end.saturating_sub(x)));
        put(
            buf,
            x,
            y,
            &text,
            end.saturating_sub(x),
            Style::new().fg(theme::MUTED.c()),
        );
        if o.agents.iter().any(|a| a.pid == e.pid) {
            targets.push((Rect::new(area.x, y, area.width, 1), Pick::Agent(e.pid)));
        }
    }
}

/// Tokens per hour over the last 24 hours, one row per provider.
fn today(buf: &mut Buffer, area: Rect, o: &Overview, t: f64) {
    let right = if o.reading {
        format!(" {} ", board::spinner(t))
    } else {
        String::new()
    };
    let inner = panel(buf, area, "last 24h", &right);
    let dim = Style::new().fg(theme::DIM.c());
    let text = Style::new().fg(theme::TEXT.c());
    let Some(report) = o.usage else {
        let msg = format!("{} reading usage logs…", board::spinner(t));
        put(buf, inner.x, inner.y, &msg, inner.width, dim);
        return;
    };
    let mut kinds: Vec<AgentKind> = report
        .providers
        .iter()
        .filter(|(_, u)| u.day.total.requests > 0)
        .map(|(k, _)| *k)
        .collect();
    kinds.sort();
    if kinds.is_empty() {
        put(
            buf,
            inner.x,
            inner.y,
            "no usage in the last 24h",
            inner.width,
            dim,
        );
        return;
    }
    for (y, kind) in (inner.y..inner.bottom()).zip(kinds) {
        let u = &report.providers[&kind];
        let ac = theme::agent(kind);
        put(buf, inner.x, y, kind.label(), 7, Style::new().fg(ac.c()));
        let values: Vec<f64> = u.day.buckets.iter().map(|b| b.value(u.unit)).collect();
        let max = values.iter().copied().fold(0.0, f64::max);
        let mut cx = inner.x + 8;
        for v in &values {
            let level = if max > 0.0 && *v > 0.0 {
                ((v / max) * 8.0).round().clamp(1.0, 8.0) as usize
            } else {
                0
            };
            let (glyph, color) = if level == 0 {
                ("▁", theme::FAINT)
            } else {
                (EIGHTHS[level], ac)
            };
            cx = put(buf, cx, y, glyph, 1, Style::new().fg(color.c()));
        }
        let total = match u.unit {
            Unit::Tokens => util::fmt_tokens(u.day.total.tokens()),
            Unit::Credits => format!("{:.0} cr", u.day.total.credits),
        };
        let tx = inner.right().saturating_sub(total.width() as u16);
        if tx > cx {
            put(buf, tx, y, &total, total.width() as u16, text);
        }
    }
}

/// Agents waiting on you: the ones that need an answer first, then the longest waiting. Totals
/// for everything that runs sit at the bottom.
fn waiting(buf: &mut Buffer, area: Rect, o: &Overview, targets: &mut Vec<(Rect, Pick)>) {
    let mut list: Vec<&Agent> = o
        .agents
        .iter()
        .filter(|a| matches!(a.status, Status::Input | Status::Waiting))
        .collect();
    let since = |a: &Agent| {
        a.session
            .as_ref()
            .and_then(|s| s.turn_since)
            .or(a.last_activity())
    };
    list.sort_by_key(|a| (a.status != Status::Input, since(a)));
    let title = if list.is_empty() {
        "waiting on you".to_owned()
    } else {
        format!("waiting on you · {}", list.len())
    };
    let inner = panel(buf, area, &title, "");
    let dim = Style::new().fg(theme::DIM.c());
    let text = Style::new().fg(theme::TEXT.c());
    let totals_h = 2u16.min(inner.height);
    let rows = inner.height.saturating_sub(totals_h + 1);
    let now = chrono::Utc::now();
    if list.is_empty() && rows > 0 {
        put(
            buf,
            inner.x,
            inner.y,
            "nobody: all busy or idle",
            inner.width,
            dim,
        );
    }
    for (y, a) in (inner.y..inner.y + rows).zip(&list) {
        let sc = theme::status(a.status);
        let end = inner.right();
        let x = put(
            buf,
            inner.x,
            y,
            a.status.symbol(),
            1,
            Style::new().fg(sc.c()),
        ) + 1;
        let style = Style::new()
            .fg(theme::agent(a.kind).c())
            .add_modifier(Modifier::BOLD);
        let name = util::truncate(&a.project, 16);
        let x = put(buf, x, y, &name, end.saturating_sub(x), style) + 1;
        let ago = since(a)
            .map(|t| util::fmt_duration(now - t))
            .unwrap_or_default();
        let what = match a.status {
            Status::Input => a.detail.as_deref().map(|d| util::one_line(d, 100)),
            _ => a.title().map(|t| util::one_line(t, 100)),
        }
        .unwrap_or_default();
        let room = end.saturating_sub(x + ago.width() as u16 + 1);
        let color = if a.status == Status::Input {
            sc
        } else {
            theme::MUTED
        };
        let what = util::truncate(&what, usize::from(room));
        put(buf, x, y, &what, room, Style::new().fg(color.c()));
        let ax = end.saturating_sub(ago.width() as u16);
        put(buf, ax, y, &ago, ago.width() as u16, dim);
        targets.push((Rect::new(area.x, y, area.width, 1), Pick::Agent(a.pid)));
    }
    if list.len() > usize::from(rows) && rows > 0 {
        let more = format!("+{} more", list.len() - usize::from(rows));
        let y = inner.y + rows - 1;
        let x = inner.right().saturating_sub(more.width() as u16);
        put(buf, x, y, &more, more.width() as u16, dim);
    }

    // Totals for what is running now.
    let subs: usize = o
        .agents
        .iter()
        .filter_map(|a| a.session.as_ref())
        .map(|s| s.running_subagents().count())
        .sum();
    let tools = o
        .agents
        .iter()
        .filter(|a| Phase::of(a) == Phase::Tool)
        .count();
    let cpu: f32 = o.agents.iter().map(|a| a.cpu).sum();
    let mem: u64 = o.agents.iter().map(|a| a.memory).sum();
    let lines = [
        vec![
            (format!("{}", o.agents.len()), text),
            (" agents · ".to_owned(), dim),
            (format!("{tools}"), text),
            (" on tools · ".to_owned(), dim),
            (format!("{subs}"), text),
            (" sub-agents".to_owned(), dim),
        ],
        vec![
            ("cpu ".to_owned(), dim),
            (format!("{cpu:.0}%"), text),
            ("  mem ".to_owned(), dim),
            (util::fmt_bytes(mem), text),
        ],
    ];
    let start = inner.bottom().saturating_sub(totals_h);
    for (y, parts) in (start..inner.bottom()).zip(&lines) {
        let mut x = inner.x;
        for (s, style) in parts {
            x = put(buf, x, y, s, inner.right().saturating_sub(x), *style);
        }
    }
}
