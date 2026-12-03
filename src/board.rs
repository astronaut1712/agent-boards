//! Board view: one animated card per agent, a mascot for each agent kind.

use chrono::{DateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::guard::Level;
use crate::guardview;
use crate::model::{Agent, AgentKind, Status, SubAgent, Turn};
use crate::sprites::{self, Pose, Sprite};
use crate::theme::{self, Rgb};
use crate::util;
use crate::view::{self, Doing, ToolKind};

pub const CARD_HEIGHT: u16 = 7;
const CARD_MIN_WIDTH: u16 = 40;
/// Columns before the text: padding, sprite, particle strip, gap.
const TEXT_OFFSET: u16 = 12;

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SPARK: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// One refresh worth of history for an agent.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub cpu: f32,
    pub status: Status,
    /// For a working agent: thinking or running a tool.
    pub phase: Phase,
    pub tool: Option<ToolKind>,
    pub at: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Unknown,
    Thinking,
    Tool,
}

impl Phase {
    pub fn of(a: &Agent) -> Self {
        match view::doing(a) {
            Some(Doing::Thinking) => Phase::Thinking,
            Some(Doing::Tool { .. }) => Phase::Tool,
            None => Phase::Unknown,
        }
    }
}

impl Sample {
    pub fn of(a: &Agent, at: std::time::Instant) -> Self {
        let doing = view::doing(a);
        Sample {
            cpu: a.cpu,
            status: a.status,
            phase: Phase::of(a),
            tool: match doing {
                Some(Doing::Tool { kind, .. }) => Some(kind),
                _ => None,
            },
            at,
        }
    }
}

/// Per-card effect state, all progress values in 0..=1.
#[derive(Debug, Clone, Copy)]
pub struct Fx {
    /// Fade-in after the agent appeared (1 = fully visible).
    pub appear: f32,
    /// Flash after a status change, while it runs.
    pub flash: Option<f32>,
    /// Fade-out after the process exited.
    pub exited: Option<f32>,
}

pub struct Card<'a> {
    pub agent: &'a Agent,
    pub history: &'a [Sample],
    pub selected: bool,
    pub fx: Fx,
}

/// Tiles of one size in reading order, as many to a row as fit: the board's cards, the
/// office's desks.
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    pub height: u16,
    pub min_width: u16,
}

pub const CARDS: Grid = Grid {
    height: CARD_HEIGHT,
    min_width: CARD_MIN_WIDTH,
};

impl Grid {
    pub fn columns(self, width: u16) -> usize {
        usize::from((width / self.min_width).max(1))
    }

    pub fn visible_rows(self, area: Rect) -> usize {
        usize::from((area.height / self.height).max(1))
    }

    /// Where tile `index` goes, or `None` when it is scrolled out of view.
    pub fn rect(self, area: Rect, cols: usize, index: usize, scroll: usize) -> Option<Rect> {
        let (row, col) = (index / cols, index % cols);
        let row = row.checked_sub(scroll)?;
        let y = area.y + u16::try_from(row).ok()?.checked_mul(self.height)?;
        if y + self.height > area.bottom() {
            return None;
        }
        let cols = cols as u16;
        let col = col as u16;
        let (base, extra) = (area.width / cols, area.width % cols);
        let x = area.x + base * col + col.min(extra);
        Some(Rect::new(x, y, base + u16::from(col < extra), self.height))
    }
}

pub fn hash(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

pub fn spinner(t: f64) -> char {
    SPINNER[(t * 12.0) as usize % SPINNER.len()]
}

/// Thought bubbles rising beside a thinking agent: the glyph and how many rows up it is.
pub fn bubble(t: f64) -> (&'static str, u16) {
    match (t / 0.45) as i64 % 4 {
        0 => ("·", 0),
        1 => ("∘", 1),
        2 => ("○", 2),
        _ => (" ", 2),
    }
}

/// A turning wheel for a tool that is running.
pub fn wheel(t: f64) -> &'static str {
    ["◐", "◓", "◑", "◒"][(t * 6.0) as usize % 4]
}

/// The state of a sub-agent as one animated glyph and its color.
pub fn sub_icon(sub: &SubAgent, ac: Rgb, t: f64) -> (&'static str, Rgb) {
    if sub.failed {
        return ("✕", theme::status(Status::Failed));
    }
    if !sub.running {
        return ("✓", theme::DIM);
    }
    match (view::sub_doing(sub), &sub.turn) {
        (Some(Doing::Thinking), _) => {
            let glyph = ["·", "∘", "○", "∘"][(t * 3.0) as usize % 4];
            (glyph, theme::WHITE.mix(ac, 0.45))
        }
        (Some(Doing::Tool { .. }), _) => (wheel(t), ac.mix(theme::WHITE, 0.35)),
        (_, Turn::Input(_)) => {
            let blink = (t * 2.5) as i64 % 2 == 0;
            (if blink { "!" } else { " " }, theme::status(Status::Input))
        }
        _ => {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let glyph = FRAMES[(t * 12.0) as usize % FRAMES.len()];
            (glyph, theme::status(Status::Working))
        }
    }
}

pub fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 || !buf.area.contains((x, y).into()) {
        return x;
    }
    buf.set_stringn(x, y, s, usize::from(max), style).0
}

/// Writes `text` at `(x, y)` one character at a time with a bright band sweeping across it.
fn shimmer(buf: &mut Buffer, (x, y): (u16, u16), text: &str, max: u16, base: Rgb, bg: Rgb, t: f64) {
    let len = text.chars().count() as f64;
    let band = (t * 16.0) % (len + 24.0) - 6.0;
    let mut cx = x;
    for (i, ch) in text.chars().enumerate() {
        let s = ch.to_string();
        let w = s.width() as u16;
        if cx + w > x + max {
            break;
        }
        let boost = (1.0 - ((i as f64) - band).abs() / 3.5).max(0.0) as f32;
        let color = base.mix(theme::WHITE, boost * 0.75);
        put(buf, cx, y, &s, w, Style::new().fg(color.c()).bg(bg.c()));
        cx += w;
    }
}

/// How a mascot moves for a status: bobbing while working, shaking when it needs you,
/// sleeping when idle. Returns the pose and a horizontal shake offset.
pub fn pose(
    status: Status,
    kind: AgentKind,
    sprite: &Sprite,
    t: f64,
    phase: f64,
    exited: bool,
) -> (Pose, i16) {
    let mut pose = Pose {
        frame: sprite.rest(),
        lift: false,
        eyes_closed: (t + phase).rem_euclid(4.3) < 0.14,
        tint: None,
        gray: 0.0,
        accent: theme::agent(kind),
    };
    if exited {
        pose.gray = 1.0;
        pose.eyes_closed = true;
        return (pose, 0);
    }
    let mut dx = 0;
    let animated = if sprite.rest() > 0 {
        sprite.rest()
    } else {
        sprite.frames()
    };
    match status {
        Status::Working => {
            pose.frame = (t * 5.0 + phase) as usize % animated;
            pose.lift = (t * 2.5 + phase) as i64 % 2 == 0;
        }
        Status::Input => {
            pose.lift = true;
            pose.eyes_closed = false;
            if (t + phase).rem_euclid(1.6) < 0.35 {
                dx = if (t * 18.0) as i64 % 2 == 0 { 1 } else { -1 };
            }
        }
        Status::Waiting => pose.lift = (t * 0.9 + phase) as i64 % 2 == 0,
        Status::Failed => pose.tint = Some((Rgb(239, 68, 68), 0.55)),
        Status::Idle => {
            pose.eyes_closed = true;
            pose.gray = 0.6;
        }
        Status::Running => pose.gray = 0.3,
    }
    (pose, dx)
}

/// What an agent says, in a speech bubble or under its name: a short lead (the tool it runs,
/// `thinking…`, `!`, `✓`) and the rest, each in its color. Either may be empty.
pub struct Saying {
    pub lead: String,
    pub lead_color: Rgb,
    pub text: String,
    pub color: Rgb,
}

pub fn saying(a: &Agent) -> Saying {
    let sc = theme::status(a.status);
    let line = |s: &str| util::one_line(s, 300);
    let detail = a.detail.as_deref().map(line);
    let say = |lead: String, text: String, color: Rgb| Saying {
        lead,
        lead_color: sc,
        text,
        color,
    };
    // Sub-agents at work say more than their session's own step, as on the cards.
    if let Some(subs) = view::subagent_summary(a)
        && matches!(a.status, Status::Working | Status::Waiting | Status::Idle)
    {
        return say(
            String::new(),
            line(&subs),
            theme::agent(a.kind).mix(theme::TEXT, 0.45),
        );
    }
    let working = theme::TEXT.mix(sc, 0.3);
    match a.status {
        Status::Working => match view::doing(a) {
            Some(Doing::Thinking) => say(
                "thinking…".into(),
                a.title().map(line).unwrap_or_default(),
                working,
            ),
            // The icon tells a command from a read or an edit; other tools keep their name.
            Some(Doing::Tool { kind, name, arg }) => {
                let arg = arg.as_deref().map(line).filter(|a| !a.is_empty());
                let text = match (kind, arg) {
                    (ToolKind::Other, Some(arg)) => format!("{name} {arg}"),
                    (_, Some(arg)) => arg,
                    (_, None) => name,
                };
                say(kind.icon().to_owned(), text, working)
            }
            None => say(
                String::new(),
                detail.unwrap_or_else(|| "busy".into()),
                working,
            ),
        },
        Status::Input => say(
            "!".into(),
            detail.unwrap_or_else(|| "needs your input".into()),
            sc,
        ),
        Status::Waiting => {
            let reply = a.session.as_ref().and_then(|s| s.last_reply.as_deref());
            say(
                "✓".into(),
                reply
                    .map(line)
                    .unwrap_or_else(|| "turn finished, waiting for you".into()),
                theme::TEXT.mix(sc, 0.25),
            )
        }
        Status::Failed => say("✕".into(), detail.unwrap_or_else(|| "failed".into()), sc),
        Status::Idle => say(
            String::new(),
            a.title().map(line).unwrap_or_else(|| "idle".into()),
            theme::DIM,
        ),
        Status::Running => say(
            String::new(),
            detail.unwrap_or_else(|| "no session data".into()),
            theme::DIM,
        ),
    }
}

/// Little symbols next to the mascot: thought bubbles, a turning wheel for a tool, sparkles,
/// `!`, `✓`, rising `z`s.
pub fn particles(buf: &mut Buffer, x: u16, y: u16, a: &Agent, t: f64, phase: f64, bg: Rgb) {
    let bold = Modifier::BOLD;
    let sc = theme::status(a.status);
    let ac = theme::agent(a.kind);
    let at = |buf: &mut Buffer, x: u16, y: u16, glyph: &str, color: Rgb| {
        put(buf, x, y, glyph, 1, Style::new().fg(color.c()).bg(bg.c()));
    };
    let doing = view::doing(a);
    match (a.status, &doing) {
        // Thinking: bubbles drift up from the head, one column after the other.
        (Status::Working, Some(Doing::Thinking)) => {
            for (dx, offset) in [(0, 0.0), (1, 0.9)] {
                let (glyph, up) = bubble(t + phase + offset);
                at(buf, x + dx, y + 2 - up, glyph, theme::WHITE.mix(ac, 0.4));
            }
        }
        // Running a tool: a turning wheel next to the tool's icon.
        (Status::Working, Some(Doing::Tool { kind, .. })) => {
            at(buf, x, y + 1, wheel(t + phase), ac.mix(theme::WHITE, 0.4));
            let pulse = theme::pulse(t + phase, 0.8);
            at(
                buf,
                x + 1,
                y + 2,
                kind.icon(),
                sc.mix(theme::WHITE, 0.4 * pulse),
            );
        }
        (Status::Working, None) => {
            let step = (t * 3.0 + phase) as u64;
            for k in 0..2u64 {
                let h = hash(step * 7 + k * 131 + u64::from(a.pid));
                let (px, py) = (x + (h % 2) as u16, y + ((h >> 3) % 4) as u16);
                let glyph = ["✶", "⋆", "·", "∘"][((h >> 7) % 4) as usize];
                let color = theme::agent(a.kind)
                    .mix(theme::WHITE, 0.35 + 0.4 * theme::pulse(t + k as f64, 0.6));
                put(buf, px, py, glyph, 1, Style::new().fg(color.c()).bg(bg.c()));
            }
        }
        (Status::Input, _) => {
            if (t * 2.5) as i64 % 2 == 0 {
                put(
                    buf,
                    x + 1,
                    y,
                    "!",
                    1,
                    Style::new().fg(sc.c()).bg(bg.c()).add_modifier(bold),
                );
            }
        }
        (Status::Waiting, _) => {
            let color = sc.mix(bg, 0.5 * theme::pulse(t + phase, 2.0));
            put(
                buf,
                x + 1,
                y,
                "✓",
                1,
                Style::new().fg(color.c()).bg(bg.c()).add_modifier(bold),
            );
        }
        (Status::Idle, _) => {
            let style = Style::new().fg(theme::DIM.c()).bg(bg.c());
            match ((t + phase) / 0.9) as i64 % 4 {
                0 => put(buf, x, y + 2, "z", 1, style),
                1 => put(buf, x + 1, y + 1, "z", 1, style),
                2 => put(buf, x, y, "Z", 1, style),
                _ => x,
            };
        }
        (Status::Failed, _) => {
            put(
                buf,
                x + 1,
                y,
                "✕",
                1,
                Style::new().fg(sc.c()).bg(bg.c()).add_modifier(bold),
            );
        }
        (Status::Running, _) => {}
    }
}

/// `ctx ━━━━──── 45%` (or token count) followed by a CPU sparkline.
fn gauges(buf: &mut Buffer, x: u16, y: u16, width: u16, card: &Card, bg: Rgb) {
    let a = card.agent;
    let label = Style::new().fg(theme::DIM.c()).bg(bg.c());
    let mut cx = put(buf, x, y, "ctx ", width, label);
    let end = x + width;
    let session = a.session.as_ref();
    match (
        session.and_then(|s| s.context_percent()),
        session.and_then(|s| s.context_tokens),
    ) {
        (Some(pct), _) => {
            let filled = ((pct / 10.0).round() as usize).min(10);
            for i in 0..10 {
                let (glyph, color) = if i < filled {
                    let heat = Rgb(74, 222, 128).mix(Rgb(250, 204, 21), (i as f32 / 6.0).min(1.0));
                    (
                        "━",
                        heat.mix(Rgb(248, 113, 113), ((i as f32 - 6.0) / 3.0).clamp(0.0, 1.0)),
                    )
                } else {
                    ("─", theme::FAINT)
                };
                cx = put(
                    buf,
                    cx,
                    y,
                    glyph,
                    end.saturating_sub(cx),
                    Style::new().fg(color.c()).bg(bg.c()),
                );
            }
            cx = put(
                buf,
                cx,
                y,
                &format!(" {pct:.0}%"),
                end.saturating_sub(cx),
                Style::new().fg(theme::MUTED.c()).bg(bg.c()),
            );
        }
        (None, Some(tokens)) => {
            cx = put(
                buf,
                cx,
                y,
                &util::fmt_tokens(tokens),
                end.saturating_sub(cx),
                Style::new().fg(theme::MUTED.c()).bg(bg.c()),
            );
        }
        (None, None) => cx = put(buf, cx, y, "—", end.saturating_sub(cx), label),
    }

    let value = view::cpu_cell(a.cpu);
    let room = end.saturating_sub(cx + 2);
    let spark_w = room.saturating_sub(4 + value.width() as u16 + 1);
    if spark_w < 4 {
        return;
    }
    cx = put(buf, cx + 2, y, "cpu ", room, label);
    let samples: Vec<f32> = card
        .history
        .iter()
        .rev()
        .take(usize::from(spark_w))
        .map(|s| s.cpu)
        .collect();
    let max = samples.iter().copied().fold(10.0_f32, f32::max);
    let sc = theme::status(a.status);
    cx += spark_w - samples.len() as u16;
    for v in samples.iter().rev() {
        let level = (v / max).clamp(0.0, 1.0);
        let glyph = SPARK[((level * 7.0).round() as usize).min(7)];
        let color = theme::FAINT.mix(sc, 0.35 + level * 0.65);
        cx = put(buf, cx, y, glyph, 1, Style::new().fg(color.c()).bg(bg.c()));
    }
    put(
        buf,
        cx + 1,
        y,
        &value,
        end.saturating_sub(cx + 1),
        Style::new().fg(theme::MUTED.c()).bg(bg.c()),
    );
}

/// Running sub-agents circle the mascot like moons: down its right side, across the front of
/// its feet, up its left side, then out of sight behind it. Up to four are drawn.
fn satellites(buf: &mut Buffer, origin: (u16, u16), count: usize, color: Rgb, t: f64) {
    const PATH: usize = 24;
    let shown = count.min(4);
    for i in 0..shown {
        let step = ((t * 6.0) as usize + i * PATH / shown) % PATH;
        let (dx, dy, glyph): (i32, u16, &str) = match step {
            0..=3 => (8, step as u16, "•"),
            4..=11 => (7 - (step as i32 - 4), 3, "●"),
            12..=15 => (-1, 3 - (step as u16 - 12), "•"),
            _ => continue,
        };
        let x = (i32::from(origin.0) + dx) as u16;
        if let Some(cell) = buf.cell_mut((x, origin.1 + dy)) {
            cell.set_symbol(glyph).set_fg(color.c());
        }
    }
}

/// A bright segment with a fading tail running around the card border.
fn comet(buf: &mut Buffer, area: Rect, color: Rgb, t: f64) {
    const TAIL: usize = 10;
    let (w, h) = (usize::from(area.width), usize::from(area.height));
    if w < 3 || h < 3 {
        return;
    }
    let perimeter = 2 * (w - 1) + 2 * (h - 1);
    let at = |i: usize| -> (u16, u16) {
        let i = i % perimeter;
        let (x0, y0) = (area.x, area.y);
        let (x1, y1) = (area.right() - 1, area.bottom() - 1);
        if i < w - 1 {
            (x0 + i as u16, y0)
        } else if i < w - 1 + h - 1 {
            (x1, y0 + (i - (w - 1)) as u16)
        } else if i < 2 * (w - 1) + h - 1 {
            (x1 - (i - (w - 1 + h - 1)) as u16, y1)
        } else {
            (x0, y1 - (i - (2 * (w - 1) + h - 1)) as u16)
        }
    };
    let head = (t * 28.0) as usize % perimeter;
    for k in 0..TAIL {
        let (x, y) = at(head + perimeter - k);
        let Some(cell) = buf.cell_mut((x, y)) else {
            continue;
        };
        // Only recolor the line itself; titles on the border stay readable.
        if !matches!(cell.symbol(), "─" | "│" | "╭" | "╮" | "╰" | "╯") {
            continue;
        }
        if let ratatui::style::Color::Rgb(r, g, b) = cell.fg {
            let strength = 1.0 - k as f32 / TAIL as f32;
            cell.fg = Rgb(r, g, b).mix(color, strength).c();
        }
    }
}

pub fn draw_card(buf: &mut Buffer, area: Rect, card: &Card, t: f64, now: DateTime<Utc>) {
    let a = card.agent;
    let exited = card.fx.exited.is_some();
    let sc = theme::status(a.status);
    let ac = theme::agent(a.kind);
    let bg = if card.selected {
        theme::CARD_SELECTED
    } else {
        theme::CARD
    };
    let phase = f64::from(a.pid % 97) * 0.731;
    let input = a.status == Status::Input && !exited;

    let mut border = theme::BORDER.mix(sc, 0.35);
    if card.selected {
        border = ac.mix(theme::WHITE, 0.2);
    }
    if input {
        border = sc.mix(theme::BORDER, 0.7 * theme::pulse(t, 1.2));
    }
    let mut badge_bg = if exited { theme::DIM } else { sc };
    if input {
        badge_bg = sc.mix(theme::WHITE, 0.35 * theme::pulse(t, 1.2));
    }
    if let Some(p) = card.fx.flash {
        let p = theme::ease_out(p);
        border = theme::WHITE.mix(border, p);
        badge_bg = theme::WHITE.mix(badge_bg, p);
    }

    let (symbol, label) = if exited {
        ("⊘".to_owned(), "EXITED".to_owned())
    } else {
        match (a.status, view::doing(a)) {
            (Status::Working, Some(Doing::Thinking)) => {
                (spinner(t).to_string(), "THINKING".to_owned())
            }
            (Status::Working, Some(Doing::Tool { kind, name, .. })) => (
                kind.icon().to_owned(),
                util::truncate(&name.to_uppercase(), 16),
            ),
            (Status::Working, None) => (spinner(t).to_string(), "WORKING".to_owned()),
            (s, _) => (s.symbol().to_owned(), s.label().to_uppercase()),
        }
    };
    let badge = Span::styled(
        format!(" {symbol} {label} "),
        Style::new()
            .fg(theme::INK.c())
            .bg(badge_bg.c())
            .add_modifier(Modifier::BOLD),
    );
    let name = Span::styled(
        format!(" {} ", a.kind.label()),
        Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
    );
    let host = a
        .editor
        .as_ref()
        .map(|e| format!("{} · ", e.name))
        .unwrap_or_default();
    let footer = Span::styled(
        format!(
            " {host}pid {} · up {} ",
            a.pid,
            util::fmt_duration(now - a.started_at)
        ),
        Style::new().fg(theme::DIM.c()),
    );
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border.c()).bg(bg.c()))
        .style(Style::new().bg(bg.c()))
        .title_top(Line::from(vec![Span::raw(" "), badge, Span::raw(" ")]))
        .title_top(Line::from(name).right_aligned())
        .title_bottom(Line::from(footer).right_aligned());
    // What the guard flagged: how many, in the color of the worst.
    if let Some((worst, n)) = guardview::summary(a) {
        let mark = Span::styled(
            format!(" ▲ {n} "),
            Style::new()
                .fg(guardview::color(worst).c())
                .add_modifier(Modifier::BOLD),
        );
        block = block.title_bottom(Line::from(vec![Span::raw(" "), mark]));
    }
    block.render(area, buf);

    let inner = area.inner(Margin::new(1, 1));
    if inner.width < 20 || inner.height < 5 {
        return;
    }

    let sprite = sprites::for_kind(a.kind);
    let (pose, dx) = pose(a.status, a.kind, sprite, t, phase, exited);
    let sx = (i32::from(inner.x) + 1 + i32::from(dx)) as u16;
    sprite.draw(buf, sx, inner.y, inner, &pose, bg);
    if !exited {
        let moons = a
            .session
            .as_ref()
            .map_or(0, |s| s.running_subagents().count());
        // Sub-agents orbit as moons; they replace the working sparkles so the two don't mix.
        if moons > 0 {
            satellites(
                buf,
                (inner.x + 1, inner.y),
                moons,
                ac.mix(theme::WHITE, 0.55),
                t + phase,
            );
        } else {
            particles(buf, inner.x + 1 + sprites::WIDTH, inner.y, a, t, phase, bg);
        }
    }

    let tx = inner.x + TEXT_OFFSET;
    let tw = inner.width.saturating_sub(TEXT_OFFSET + 1);
    let style = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
    let end = put(
        buf,
        tx,
        inner.y,
        a.name(),
        tw,
        style(theme::TEXT).add_modifier(Modifier::BOLD),
    );
    // A named agent keeps its folder in sight, when there is room.
    let used = end.saturating_sub(tx);
    if a.label.is_some() && used + 6 < tw {
        let folder = format!("  {}", a.project);
        put(buf, end, inner.y, &folder, tw - used, style(theme::DIM));
    }
    let title = a
        .title()
        .map(|t| util::one_line(t, 200))
        .unwrap_or_default();
    put(buf, tx, inner.y + 1, &title, tw, style(theme::MUTED));

    let detail = a.detail.as_deref().map(|d| util::one_line(d, 200));
    let subs = view::subagent_summary(a).map(|s| util::one_line(&s, 200));
    let row = inner.y + 2;
    if exited {
        put(buf, tx, row, "process exited", tw, style(theme::DIM));
    } else {
        match a.status {
            Status::Working => {
                // How long the current step has been going, once it is more than a moment.
                let elapsed = a
                    .session
                    .as_ref()
                    .and_then(|s| s.turn_since)
                    .map(|since| now - since)
                    .filter(|d| d.num_seconds() >= 3)
                    .map(|d| format!(" · {}", util::fmt_duration(d)))
                    .unwrap_or_default();
                let text = subs.unwrap_or_else(|| match view::doing(a) {
                    Some(Doing::Thinking) => format!("{} thinking…{elapsed}", spinner(t + 0.3)),
                    Some(Doing::Tool { name, arg, .. }) => {
                        let what = arg.map(|a| util::one_line(&a, 200)).unwrap_or(name);
                        format!("{} {what}{elapsed}", wheel(t + phase))
                    }
                    None => format!(
                        "{} {}",
                        spinner(t + 0.3),
                        detail.unwrap_or_else(|| "busy".into())
                    ),
                });
                shimmer(
                    buf,
                    (tx, row),
                    &text,
                    tw,
                    theme::TEXT.mix(sc, 0.35),
                    bg,
                    t + phase,
                );
            }
            // The main turn is over but background sub-agents are still at it.
            Status::Waiting | Status::Idle if subs.is_some() => {
                let text = subs.unwrap_or_default();
                put(buf, tx, row, &text, tw, style(ac.mix(theme::TEXT, 0.45)));
            }
            Status::Input => {
                let text = format!("! {}", detail.unwrap_or_else(|| "needs your input".into()));
                put(
                    buf,
                    tx,
                    row,
                    &text,
                    tw,
                    style(sc).add_modifier(Modifier::BOLD),
                );
            }
            Status::Failed => {
                put(
                    buf,
                    tx,
                    row,
                    &format!("✕ {}", detail.unwrap_or_else(|| "failed".into())),
                    tw,
                    style(sc),
                );
            }
            Status::Waiting => {
                let x = put(
                    buf,
                    tx,
                    row,
                    "✓ ",
                    tw,
                    style(sc).add_modifier(Modifier::BOLD),
                );
                let reply = a
                    .session
                    .as_ref()
                    .and_then(|s| s.last_reply.as_deref())
                    .map(|r| util::one_line(r, 200));
                let text = reply.unwrap_or_else(|| "turn finished, waiting for you".into());
                put(
                    buf,
                    x,
                    row,
                    &text,
                    tw.saturating_sub(x - tx),
                    style(theme::TEXT.mix(sc, 0.25)),
                );
            }
            Status::Idle => {
                let since = util::fmt_ago(a.last_activity(), now);
                put(
                    buf,
                    tx,
                    row,
                    &format!("idle for {since}"),
                    tw,
                    style(theme::DIM),
                );
            }
            Status::Running => {
                put(buf, tx, row, "no session data", tw, style(theme::DIM));
            }
        }
    }

    let session = a.session.as_ref();
    let mut spans: Vec<(String, Rgb)> = Vec::new();
    if let Some(m) = session.and_then(|s| s.model.as_deref()) {
        spans.push((m.to_owned(), theme::MUTED));
    }
    if a.last_activity().is_some() {
        spans.push((
            format!("{} ago", util::fmt_ago(a.last_activity(), now)),
            theme::DIM,
        ));
    }
    if let Some(b) = session.and_then(|s| s.git_branch.as_deref()) {
        spans.push((format!("⌥ {b}"), theme::BRANCH.mix(bg, 0.25)));
    }
    let mut x = tx;
    for (i, (text, color)) in spans.iter().enumerate() {
        if i > 0 {
            x = put(
                buf,
                x,
                inner.y + 3,
                " · ",
                (tx + tw).saturating_sub(x),
                style(theme::FAINT),
            );
        }
        x = put(
            buf,
            x,
            inner.y + 3,
            text,
            (tx + tw).saturating_sub(x),
            style(*color),
        );
    }

    gauges(
        buf,
        inner.x + 1,
        inner.y + 4,
        inner.width.saturating_sub(2),
        card,
        bg,
    );

    if a.status == Status::Working && !exited {
        comet(buf, area, sc.mix(theme::WHITE, 0.45), t + phase * 3.0);
    }
    if let Some(p) = card.fx.exited {
        theme::desaturate(buf, area, 1.0);
        theme::fade(buf, area, theme::BG, theme::ease_out(p));
    }
    if card.fx.appear < 1.0 {
        theme::fade(buf, area, theme::BG, 1.0 - theme::ease_out(card.fx.appear));
    }
}

/// Top bar: animated logo, status pills, and a right-aligned note.
pub fn draw_header(buf: &mut Buffer, area: Rect, agents: Option<&[Agent]>, right: &str, t: f64) {
    let y = area.y;
    let bg = theme::BG;
    let spark = theme::gradient(theme::pulse(t, 4.0));
    let mut x = put(
        buf,
        area.x + 1,
        y,
        "✶ ",
        area.width,
        Style::new().fg(spark.c()).bg(bg.c()),
    );
    let title = "agent-boards";
    let len = title.len() as f64;
    let band = (t * 9.0) % (len + 30.0) - 4.0;
    for (i, ch) in title.chars().enumerate() {
        let base = theme::gradient(i as f32 / (len as f32 - 1.0));
        let boost = (1.0 - ((i as f64) - band).abs() / 2.5).max(0.0) as f32;
        let style = Style::new()
            .fg(base.mix(theme::WHITE, boost * 0.8).c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);
        x = put(buf, x, y, &ch.to_string(), 1, style);
    }
    x += 3;
    let end = area.right().saturating_sub(right.width() as u16 + 2);
    match agents {
        None => {
            put(
                buf,
                x,
                y,
                &format!("{} scanning", spinner(t)),
                end.saturating_sub(x),
                Style::new().fg(theme::MUTED.c()),
            );
        }
        Some(agents) => {
            let n = agents.len();
            let count = format!("{n} agent{}", if n == 1 { "" } else { "s" });
            x = put(
                buf,
                x,
                y,
                &count,
                end.saturating_sub(x),
                Style::new()
                    .fg(theme::TEXT.c())
                    .add_modifier(Modifier::BOLD),
            );
            for (status, count) in view::status_counts(agents) {
                let mut color = theme::status(status);
                if status == Status::Input {
                    color = color.mix(theme::WHITE, 0.35 * theme::pulse(t, 1.2));
                }
                let pill = format!(" {} {count} {} ", status.symbol(), status.label());
                if x + 2 + pill.width() as u16 > end {
                    break;
                }
                x = put(
                    buf,
                    x + 2,
                    y,
                    &pill,
                    end.saturating_sub(x + 2),
                    Style::new()
                        .fg(theme::INK.c())
                        .bg(color.c())
                        .add_modifier(Modifier::BOLD),
                );
            }
            // What the guard flagged, across agents.
            let levels: Vec<Level> = agents
                .iter()
                .flat_map(|a| a.guard.iter().map(|f| f.level))
                .collect();
            if let Some(worst) = levels.iter().max() {
                let pill = format!(" ▲ {} guard ", levels.len());
                if x + 2 + pill.width() as u16 <= end {
                    x = put(
                        buf,
                        x + 2,
                        y,
                        &pill,
                        end.saturating_sub(x + 2),
                        Style::new()
                            .fg(theme::INK.c())
                            .bg(guardview::color(*worst).c())
                            .add_modifier(Modifier::BOLD),
                    );
                }
            }
        }
    }
    let rx = area.right().saturating_sub(right.width() as u16 + 1);
    if rx > x + 1 {
        put(
            buf,
            rx,
            y,
            right,
            right.width() as u16,
            Style::new().fg(theme::DIM.c()),
        );
    }
}

/// Nothing to show: the mascots sleep.
pub fn draw_empty(buf: &mut Buffer, area: Rect, t: f64) {
    let kinds = [
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Kiro,
        AgentKind::Gemini,
        AgentKind::Antigravity,
    ];
    let step = sprites::WIDTH + 5;
    let total = step * kinds.len() as u16 - 5;
    let top = area.y + area.height.saturating_sub(9) / 2;
    if area.width >= total + 2 && area.height >= 9 {
        let left = area.x + (area.width - total) / 2;
        for (i, kind) in kinds.iter().enumerate() {
            let sprite = sprites::for_kind(*kind);
            let pose = Pose {
                frame: sprite.rest(),
                lift: false,
                eyes_closed: true,
                tint: None,
                gray: 0.35,
                accent: theme::agent(*kind),
            };
            let x = left + step * i as u16;
            sprite.draw(buf, x, top, area, &pose, theme::BG);
            let style = Style::new().fg(theme::DIM.c()).bg(theme::BG.c());
            match ((t + i as f64 * 0.45) / 0.9) as i64 % 4 {
                0 => put(buf, x + 8, top + 2, "z", 1, style),
                1 => put(buf, x + 9, top + 1, "z", 1, style),
                2 => put(buf, x + 8, top, "Z", 1, style),
                _ => 0,
            };
        }
    }
    let centered = |buf: &mut Buffer, y: u16, text: &str, style: Style| {
        let w = (text.width() as u16).min(area.width);
        put(buf, area.x + (area.width - w) / 2, y, text, w, style);
    };
    centered(
        buf,
        top + 6,
        "No running agents found.",
        Style::new()
            .fg(theme::TEXT.c())
            .add_modifier(Modifier::BOLD),
    );
    centered(
        buf,
        top + 7,
        "watching for claude · codex · kiro-cli · gemini · agy · opencode · copilot · cursor-agent · aider · amp · qwen · crush · droid",
        Style::new().fg(theme::DIM.c()),
    );
}
