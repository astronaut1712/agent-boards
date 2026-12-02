//! Office: each agent at its desk behind a laptop whose lamp is its status, saying in a speech
//! bubble what it is on.

use chrono::{DateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, Card, Grid, Saying, put};
use crate::guardview;
use crate::model::Status;
use crate::sprites;
use crate::theme::{self, Rgb};
use crate::util;
use crate::view;

/// A desk, top to bottom inside its border: a bubble of two lines and its tail, the agent
/// (four rows, the last behind the laptop), the laptop, the desk top, and a name plate of two
/// lines.
pub const DESKS: Grid = Grid {
    height: 13,
    min_width: 26,
};

/// The back of the laptop's lid, and the desk under it.
const LID: Rgb = Rgb(54, 61, 78);
const DESK: Rgb = Rgb(40, 46, 60);
const LAPTOP_WIDTH: u16 = 12;

pub fn draw_desk(buf: &mut Buffer, area: Rect, card: &Card, t: f64, now: DateTime<Utc>) {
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
    let mut lamp = lamp(a.status, t + phase, exited);
    let mut status = if exited { theme::DIM } else { sc };
    if let Some(p) = card.fx.flash {
        let p = theme::ease_out(p);
        border = theme::WHITE.mix(border, p);
        lamp = theme::WHITE.mix(lamp, p);
        status = theme::WHITE.mix(status, p);
    }

    let kind = Span::styled(
        format!(" {} ", a.kind.label()),
        Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
    );
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border.c()).bg(bg.c()))
        .style(Style::new().bg(bg.c()))
        .title_top(Line::from(kind).right_aligned());
    // A named agent keeps its folder in sight.
    if a.label.is_some() {
        let folder = Span::styled(format!(" {} ", a.project), Style::new().fg(theme::DIM.c()));
        block = block.title_top(Line::from(folder));
    }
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
    if inner.width < LAPTOP_WIDTH + 2 || inner.height < 11 {
        return;
    }
    let style = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
    let mx = inner.x + (inner.width - sprites::WIDTH) / 2;

    // Asleep, or with nothing to tell, it says nothing; the bubble's room stays.
    let quiet =
        exited || a.status == Status::Idle || (a.status == Status::Running && a.detail.is_none());
    if !quiet {
        bubble(buf, inner, mx, &board::saying(a), bg);
    }

    let my = inner.y + 3;
    let sprite = sprites::for_kind(a.kind);
    let (pose, dx) = board::pose(a.status, a.kind, sprite, t, phase, exited);
    let sx = (i32::from(mx) + i32::from(dx)) as u16;
    sprite.draw(buf, sx, my, inner, &pose, bg);
    if !exited {
        board::particles(buf, mx + sprites::WIDTH, my, a, t, phase, bg);
    }
    laptop(buf, inner, my + sprite.height() - 1, lamp, bg);

    // The name plate: who, and how long it has been in what state.
    let width = usize::from(inner.width.saturating_sub(2));
    let name = util::truncate(a.name(), width);
    let bold = style(theme::TEXT).add_modifier(Modifier::BOLD);
    centered(buf, inner, inner.y + 9, &[(name, bold)]);
    let (symbol, label) = match a.status {
        _ if exited => ("⊘".to_owned(), "exited"),
        Status::Working => (board::spinner(t + phase).to_string(), "working"),
        s => (s.symbol().to_owned(), s.label()),
    };
    let mut parts = vec![(format!("{symbol} {label}"), style(status))];
    if let Some(since) = view::since(a).filter(|_| !exited) {
        let since = format!(" · {}", util::fmt_duration(now - since));
        parts.push((since, style(theme::DIM)));
    }
    centered(buf, inner, inner.y + 10, &parts);

    if let Some(p) = card.fx.exited {
        theme::desaturate(buf, area, 1.0);
        theme::fade(buf, area, theme::BG, theme::ease_out(p));
    }
    if card.fx.appear < 1.0 {
        theme::fade(buf, area, theme::BG, 1.0 - theme::ease_out(card.fx.appear));
    }
}

/// The laptop's lamp: the status color, flickering while the agent works and pulsing while it
/// needs you.
fn lamp(status: Status, t: f64, exited: bool) -> Rgb {
    let sc = theme::status(status);
    if exited {
        return theme::DIM.mix(LID, 0.4);
    }
    match status {
        Status::Working => {
            let k = t.rem_euclid(1.6) / 1.6;
            let off = (0.12..0.18).contains(&k) || (0.46..0.52).contains(&k);
            if off { sc.mix(LID, 0.55) } else { sc }
        }
        Status::Input => sc.mix(theme::WHITE, 0.35 * theme::pulse(t, 1.2)),
        Status::Idle => sc.mix(LID, 0.4),
        _ => sc,
    }
}

/// What the agent says, in a bubble that fits the words (two lines at most) with its tail
/// toward the agent's head at `head_x`.
fn bubble(buf: &mut Buffer, inner: Rect, head_x: u16, s: &Saying, bg: Rgb) {
    let raised = bg.mix(theme::WHITE, 0.07);
    let room = usize::from(inner.width.saturating_sub(4));
    let text = match (s.lead.is_empty(), s.text.is_empty()) {
        (true, true) => return,
        (true, false) => s.text.clone(),
        (false, true) => s.lead.clone(),
        (false, false) => format!("{} {}", s.lead, s.text),
    };
    let mut lines = util::wrap(&text, room);
    if lines.len() > 2 {
        let rest = lines[1..].join(" ");
        lines.truncate(1);
        lines.push(util::truncate(&rest, room));
    }
    let widest = lines.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
    if widest == 0 {
        return;
    }
    let (w, h) = (widest + 2, lines.len() as u16);
    let x = inner.x + (inner.width - w) / 2;
    let top = inner.y + 2 - h;
    buf.set_style(Rect::new(x, top, w, h), Style::new().bg(raised.c()));
    let on = |c: Rgb| Style::new().fg(c.c()).bg(raised.c());
    for (i, line) in lines.iter().enumerate() {
        let y = top + i as u16;
        let lx = x + 1 + (widest - line.width() as u16) / 2;
        match line.strip_prefix(s.lead.as_str()) {
            Some(rest) if i == 0 && !s.lead.is_empty() => {
                let lead = on(s.lead_color).add_modifier(Modifier::BOLD);
                let after = put(buf, lx, y, &s.lead, widest, lead);
                put(buf, after, y, rest, widest, on(s.color));
            }
            _ => {
                put(buf, lx, y, line, widest, on(s.color));
            }
        }
    }
    // The tail, under the bubble and over the agent's head.
    let tail = (head_x + 3).clamp(x + 1, x + w.saturating_sub(2));
    let style = Style::new().fg(raised.c()).bg(bg.c());
    put(buf, tail, inner.y + 2, "▀", 1, style);
}

/// The laptop's lid seen from behind, in front of the agent's last row from `y` down, with the
/// lamp in its middle, standing on the desk top.
fn laptop(buf: &mut Buffer, inner: Rect, y: u16, lamp: Rgb, bg: Rgb) {
    let x = inner.x + (inner.width - LAPTOP_WIDTH) / 2;
    for i in 0..LAPTOP_WIDTH {
        // Rounded at the top corners; in between, the agent's last row shows above the lid.
        let corner = match i {
            0 => Some('▗'),
            _ if i == LAPTOP_WIDTH - 1 => Some('▖'),
            _ => None,
        };
        let Some(cell) = buf.cell_mut((x + i, y)) else {
            continue;
        };
        match corner {
            Some(c) => {
                cell.set_char(c).set_fg(LID.c()).set_bg(bg.c());
            }
            None => {
                // What the top half of the cell shows stays: the agent, or nothing.
                let top = (cell.symbol() == "▀").then_some(cell.fg);
                match top {
                    Some(fg) => cell.set_char('▀').set_fg(fg).set_bg(LID.c()),
                    None => cell.set_char('▄').set_fg(LID.c()).set_bg(bg.c()),
                };
            }
        }
    }
    for i in 0..LAPTOP_WIDTH {
        if let Some(cell) = buf.cell_mut((x + i, y + 1)) {
            cell.set_char(' ').set_bg(LID.c());
        }
    }
    let middle = x + LAPTOP_WIDTH / 2 - 1;
    put(
        buf,
        middle,
        y + 1,
        "▝▘",
        2,
        Style::new().fg(lamp.c()).bg(LID.c()),
    );
    let top = Style::new().fg(DESK.c()).bg(bg.c());
    for cx in inner.x + 1..inner.right().saturating_sub(1) {
        put(buf, cx, y + 2, "▀", 1, top);
    }
}

/// Spans centered on row `y` of `area`.
fn centered(buf: &mut Buffer, area: Rect, y: u16, parts: &[(String, Style)]) {
    let width: u16 = parts.iter().map(|(s, _)| s.width() as u16).sum();
    let mut x = area.x + area.width.saturating_sub(width) / 2;
    for (text, style) in parts {
        x = put(buf, x, y, text, area.right().saturating_sub(x), *style);
    }
}
