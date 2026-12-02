//! Lanes: a column for each status with its agents as tiles, the ones that need you on the
//! left, like a kanban board.

use chrono::{DateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, put};
use crate::graph::{self, Node, Pick};
use crate::guardview;
use crate::model::Status;
use crate::sprites;
use crate::theme::{self, Rgb};
use crate::util;
use crate::view;

/// The lanes from left to right, and whether each is there with nobody in it: needs you, at
/// work, done and waiting for you, and asleep always are; failed and running only when an
/// agent is in them.
const LANES: [(Status, bool); 6] = [
    (Status::Input, true),
    (Status::Working, true),
    (Status::Waiting, true),
    (Status::Failed, false),
    (Status::Idle, true),
    (Status::Running, false),
];
const COUNT: usize = LANES.len();
/// Rows of a tile; a blank row follows each.
const TILE: u16 = 3;
/// Lanes narrower than this make room by leaving out the ones nobody is in, then by scrolling
/// sideways.
const MIN_WIDTH: u16 = 22;
/// Tiles in lanes this wide show the agent's mascot.
const MASCOT_WIDTH: u16 = 28;
/// A lane with one tile.
pub const MIN_HEIGHT: u16 = TILE + 2;

fn name(s: Status) -> &'static str {
    match s {
        Status::Input => "Needs you",
        Status::Working => "Working",
        Status::Waiting => "Waiting",
        Status::Failed => "Failed",
        Status::Idle => "Idle",
        Status::Running => "Running",
    }
}

/// What the lanes drew, for the mouse and the arrow keys.
#[derive(Default)]
pub struct Drawn {
    pub targets: Vec<(Rect, Pick)>,
    /// The agents in each lane, left to right (scrolled out of view too), each top to bottom.
    pub lanes: Vec<Vec<u32>>,
    /// How many tiles a lane shows at once.
    pub page: usize,
}

/// How far the lanes are scrolled: each one down (in `LANES` order), and all of them sideways.
#[derive(Debug, Default, Clone, Copy)]
pub struct Scroll {
    pub down: [usize; COUNT],
    /// Lanes out of view on the left.
    pub across: usize,
}

/// Draws a lane per status, its agents in the order given. The lanes scroll to keep the
/// selected agent in view.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    nodes: &[Node],
    scroll: &mut Scroll,
    t: f64,
    now: DateTime<Utc>,
) -> Drawn {
    let mut by: [Vec<&Node>; COUNT] = Default::default();
    for n in nodes {
        let i = LANES
            .iter()
            .position(|(s, _)| *s == n.agent.status)
            .unwrap_or(COUNT - 1);
        by[i].push(n);
    }
    let mut shown: Vec<usize> = (0..COUNT)
        .filter(|&i| LANES[i].1 || !by[i].is_empty())
        .collect();
    if area.width / (shown.len() as u16) < MIN_WIDTH {
        shown.retain(|&i| !by[i].is_empty());
    }
    let mut drawn = Drawn {
        page: per_lane(area.height),
        lanes: shown
            .iter()
            .map(|&i| by[i].iter().map(|n| n.agent.pid).collect())
            .collect(),
        ..Drawn::default()
    };
    if shown.is_empty() || area.height < MIN_HEIGHT {
        return drawn;
    }

    // As many lanes as fit; the others are a step to the side.
    let fit = usize::from(area.width / MIN_WIDTH).clamp(1, shown.len());
    let selected = shown.iter().position(|&i| by[i].iter().any(|n| n.selected));
    if let Some(sel) = selected {
        if sel < scroll.across {
            scroll.across = sel;
        } else if sel >= scroll.across + fit {
            scroll.across = sel + 1 - fit;
        }
    }
    scroll.across = scroll.across.min(shown.len() - fit);
    let visible = &shown[scroll.across..scroll.across + fit];

    let n = visible.len() as u16;
    let (base, extra) = (area.width / n, area.width % n);
    let mut x = area.x;
    for (k, &i) in visible.iter().enumerate() {
        let w = base + u16::from((k as u16) < extra);
        let rect = Rect::new(x, area.y, w, area.height);
        let targets = lane(buf, rect, LANES[i].0, &by[i], &mut scroll.down[i], t, now);
        drawn.targets.extend(targets);
        x += w;
    }
    // Arrows on the outer borders point at the lanes out of view.
    let style = Style::new()
        .fg(theme::TEXT.c())
        .add_modifier(Modifier::BOLD);
    let y = area.y + area.height / 2;
    if scroll.across > 0 {
        put(buf, area.x, y, "◀", 1, style);
    }
    if scroll.across + fit < shown.len() {
        put(buf, area.right() - 1, y, "▶", 1, style);
    }
    drawn
}

/// Tiles a lane this tall shows at once.
fn per_lane(height: u16) -> usize {
    usize::from((height.saturating_sub(2) + 1) / (TILE + 1)).max(1)
}

fn lane(
    buf: &mut Buffer,
    area: Rect,
    status: Status,
    tiles: &[&Node],
    scroll: &mut usize,
    t: f64,
    now: DateTime<Utc>,
) -> Vec<(Rect, Pick)> {
    let sc = theme::status(status);
    let any = !tiles.is_empty();
    let per = per_lane(area.height);
    if let Some(sel) = tiles.iter().position(|n| n.selected) {
        if sel < *scroll {
            *scroll = sel;
        } else if sel >= *scroll + per {
            *scroll = sel + 1 - per;
        }
    }
    *scroll = (*scroll).min(tiles.len().saturating_sub(per));
    let (above, below) = (*scroll, tiles.len().saturating_sub(*scroll + per));

    // Someone needs you: the lane pulses, like their cards.
    let border = if status == Status::Input && any {
        sc.mix(theme::BORDER, 0.7 * theme::pulse(t, 1.2))
    } else {
        theme::BORDER
    };
    let title = Span::styled(
        format!(" {} {} ", status.symbol(), name(status)),
        Style::new()
            .fg(if any { sc } else { theme::DIM }.c())
            .add_modifier(Modifier::BOLD),
    );
    let count = Span::styled(
        format!(" {} ", tiles.len()),
        Style::new().fg(theme::DIM.c()),
    );
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border.c()))
        .title_top(Line::from(title))
        .title_top(Line::from(count).right_aligned());
    let more = match (above, below) {
        (0, 0) => None,
        (0, b) => Some(format!(" ▼ {b} more ")),
        (a, 0) => Some(format!(" ▲ {a} more ")),
        (a, b) => Some(format!(" ▲ {a} · ▼ {b} ")),
    };
    if let Some(more) = more {
        let more = Span::styled(more, Style::new().fg(theme::MUTED.c()));
        block = block.title_bottom(Line::from(more).right_aligned());
    }
    let inner = block.inner(area);
    block.render(area, buf);

    if !any {
        let none = if status == Status::Input {
            "nothing needs you"
        } else {
            "none"
        };
        let style = Style::new().fg(theme::DIM.c());
        put(
            buf,
            inner.x + 2,
            inner.y,
            none,
            inner.width.saturating_sub(3),
            style,
        );
        return Vec::new();
    }
    let mut targets = Vec::new();
    for (k, n) in tiles.iter().enumerate().skip(*scroll).take(per) {
        let y = inner.y + (k - *scroll) as u16 * (TILE + 1);
        let rect = Rect::new(inner.x, y, inner.width, TILE);
        if rect.bottom() > inner.bottom() {
            break;
        }
        tile(buf, rect, n, t, now);
        targets.push((rect, Pick::Agent(n.agent.pid)));
    }
    targets
}

/// An agent in its lane: its mini mascot (or, in a narrow lane, a status mark), its name, which
/// agent it is and how long it has been so, and what it says.
fn tile(buf: &mut Buffer, area: Rect, n: &Node, t: f64, now: DateTime<Utc>) {
    let a = n.agent;
    let ac = theme::agent(a.kind);
    let ph = graph::phase_of(a.pid);
    let bg = if n.selected {
        theme::CARD_SELECTED
    } else {
        theme::BG
    };
    let style = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
    buf.set_style(area, Style::new().bg(bg.c()));
    if n.selected {
        for y in area.y..area.bottom() {
            put(buf, area.x, y, "▌", 1, style(ac));
        }
    }
    let flash = |c: Rgb| match n.fx.flash {
        Some(p) => theme::WHITE.mix(c, theme::ease_out(p)),
        None => c,
    };

    let text_x = if area.width + 2 >= MASCOT_WIDTH {
        let sprite = sprites::mini_for_kind(a.kind);
        let (pose, dx) = board::pose(a.status, a.kind, sprite, t, ph, false);
        let x = (i32::from(area.x) + 2 + i32::from(dx)) as u16;
        sprite.draw(buf, x, area.y, area, &pose, bg);
        graph::mark(buf, area.x + 2 + sprite.width(), area.y, a, t, ph);
        area.x + 10
    } else {
        let glyph = match a.status {
            Status::Working => board::spinner(t + ph).to_string(),
            s => s.symbol().to_owned(),
        };
        let color = flash(theme::status(a.status));
        put(buf, area.x + 2, area.y, &glyph, 1, style(color));
        area.x + 4
    };
    let end = area.right().saturating_sub(1);
    let room = |x: u16| end.saturating_sub(x);

    // Its name, and what the guard flagged.
    let mut name_end = end;
    if let Some((worst, count)) = guardview::summary(a) {
        let flag = format!("▲{count}");
        let w = flag.width() as u16;
        if room(text_x) > w + 4 {
            let color = guardview::color(worst);
            put(
                buf,
                end - w,
                area.y,
                &flag,
                w,
                style(color).add_modifier(Modifier::BOLD),
            );
            name_end = end - w - 1;
        }
    }
    let width = name_end.saturating_sub(text_x);
    let name = util::truncate(a.name(), usize::from(width));
    let bold = style(theme::TEXT).add_modifier(Modifier::BOLD);
    put(buf, text_x, area.y, &name, width, bold);

    // Which agent, and how long it has been in its lane.
    let y = area.y + 1;
    let mut x = text_x;
    if a.label.is_some() {
        x = put(
            buf,
            x,
            y,
            &format!("{} · ", a.project),
            room(x),
            style(theme::DIM),
        );
    }
    x = put(buf, x, y, a.kind.label(), room(x), style(ac));
    if let Some(since) = view::since(a) {
        let since = format!(" · {}", util::fmt_duration(now - since));
        put(buf, x, y, &since, room(x), style(theme::DIM));
    }

    // What it says.
    let y = area.y + 2;
    let s = board::saying(a);
    let mut x = text_x;
    if !s.lead.is_empty() {
        let lead = style(flash(s.lead_color)).add_modifier(Modifier::BOLD);
        x = put(buf, x, y, &s.lead, room(x), lead);
        x = put(buf, x, y, " ", room(x), lead);
    }
    let text = util::truncate(&s.text, usize::from(room(x)));
    put(buf, x, y, &text, room(x), style(s.color));

    if n.fx.appear < 1.0 {
        theme::fade(buf, area, theme::BG, 1.0 - theme::ease_out(n.fx.appear));
    }
}
