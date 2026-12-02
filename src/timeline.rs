//! Timeline: how long each agent has run, and how long it has been in its status, back from
//! now on a log scale, so an agent started a minute ago and one started days ago both read.

use chrono::{DateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, put};
use crate::graph::{self, Node, Pick};
use crate::guard::Level;
use crate::guardview;
use crate::model::Status;
use crate::theme::{self, Rgb};
use crate::util;
use crate::view;

/// Ticks on the axis: seconds back from now, and their labels.
const TICKS: [(f64, &str); 8] = [
    (60.0, "1m"),
    (600.0, "10m"),
    (3600.0, "1h"),
    (21600.0, "6h"),
    (86400.0, "1d"),
    (259200.0, "3d"),
    (604800.0, "7d"),
    (2592000.0, "30d"),
];
/// The scale reaches back this far at most.
const MONTH: f64 = 2592000.0;
/// Rows of an agent: its bar on the first, the rest of its label on the second.
const ROWS: u16 = 2;
/// The axis, an agent, and the key.
pub const MIN_HEIGHT: u16 = ROWS + 2;

/// What the timeline drew, for the mouse and the arrow keys.
pub struct Drawn {
    pub targets: Vec<(Rect, Pick)>,
    /// The agents from top to bottom: oldest first.
    pub order: Vec<u32>,
    /// How many agents show at once.
    pub page: usize,
}

/// Where moments go on screen.
struct Chart {
    /// The columns of the bars; now is the last one.
    track: Rect,
    now: DateTime<Utc>,
    /// The left edge, as `ln(1 + minutes back)`.
    reach: f64,
}

impl Chart {
    /// The column of a moment `secs` back from now.
    fn ago(&self, secs: f64) -> u16 {
        let p = (1.0 - (secs.max(0.0) / 60.0).ln_1p() / self.reach).clamp(0.0, 1.0);
        self.track.x + (p * f64::from(self.track.width.saturating_sub(1))).round() as u16
    }

    fn at(&self, t: DateTime<Utc>) -> u16 {
        self.ago((self.now - t).num_milliseconds() as f64 / 1000.0)
    }

    fn now_x(&self) -> u16 {
        self.ago(0.0)
    }

    /// The ticks that sit clear of the left edge.
    fn ticks(&self) -> impl Iterator<Item = (u16, &'static str)> + '_ {
        let edge = self.track.x + self.track.width / 50;
        TICKS
            .iter()
            .map(|(secs, name)| (self.ago(*secs), *name))
            .filter(move |(x, _)| *x > edge)
    }
}

/// Draws a row per agent, oldest at the top. `scroll` is the first row shown; it follows the
/// selected agent.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    nodes: &[Node],
    scroll: &mut usize,
    t: f64,
    now: DateTime<Utc>,
) -> Drawn {
    let mut rows: Vec<&Node> = nodes.iter().collect();
    rows.sort_by_key(|n| (n.agent.started_at, n.agent.pid));
    let per = usize::from(area.height.saturating_sub(2) / ROWS).max(1);
    let mut drawn = Drawn {
        targets: Vec::new(),
        order: rows.iter().map(|n| n.agent.pid).collect(),
        page: per,
    };
    if area.height < MIN_HEIGHT || area.width < 40 {
        return drawn;
    }
    if let Some(sel) = rows.iter().position(|n| n.selected) {
        if sel < *scroll {
            *scroll = sel;
        } else if sel >= *scroll + per {
            *scroll = sel + 1 - per;
        }
    }
    *scroll = (*scroll).min(rows.len().saturating_sub(per));
    let (above, below) = (*scroll, rows.len().saturating_sub(*scroll + per));

    let label = match area.width {
        120.. => 34,
        80.. => 28,
        _ => 22,
    };
    // The oldest agent sets how far back the scale goes, an hour at least.
    let oldest = rows
        .iter()
        .map(|n| (now - n.agent.started_at).num_seconds() as f64)
        .fold(3600.0, f64::max);
    let chart = Chart {
        track: Rect::new(area.x + label, area.y, area.width - label - 2, area.height),
        now,
        reach: ((oldest * 1.1).min(MONTH) / 60.0).ln_1p(),
    };

    axis(buf, Rect { height: 1, ..area }, &chart, above);
    for (k, n) in rows.iter().enumerate().skip(*scroll).take(per) {
        let y = area.y + 1 + (k - *scroll) as u16 * ROWS;
        let rect = Rect::new(area.x, y, area.width, ROWS);
        row(buf, rect, n, &chart, t);
        drawn.targets.push((rect, Pick::Agent(n.agent.pid)));
    }
    let bottom = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    key(buf, bottom, below);
    drawn
}

/// The labels of the ticks, from now back; one that would touch the label after it is left
/// out. On the left: what is above, scrolled out of view.
fn axis(buf: &mut Buffer, area: Rect, chart: &Chart, above: usize) {
    let dim = Style::new().fg(theme::DIM.c());
    let left = match above {
        0 => "oldest first".to_owned(),
        n => format!("▲ {n} more"),
    };
    let color = if above > 0 { theme::MUTED } else { theme::DIM };
    let room = chart.track.x.saturating_sub(area.x + 4);
    put(
        buf,
        area.x + 2,
        area.y,
        &left,
        room,
        Style::new().fg(color.c()),
    );

    let now = chart.now_x();
    let mut limit = now.saturating_sub(2);
    put(buf, limit, area.y, "now", 3, dim);
    for (x, name) in chart.ticks() {
        let w = name.width() as u16;
        let start = x.saturating_sub(w / 2);
        if start + w + 1 > limit || start < chart.track.x {
            continue;
        }
        put(buf, start, area.y, name, w, dim);
        limit = start;
    }
}

/// An agent: its status, name and which agent it is on the left; on the right a bar from when
/// it started to now, the part since it has been in its status in the status color, and a
/// mark under it for each thing the guard flagged.
fn row(buf: &mut Buffer, area: Rect, n: &Node, chart: &Chart, t: f64) {
    let a = n.agent;
    let sc = theme::status(a.status);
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
    let lead = match n.fx.flash {
        Some(p) => theme::WHITE.mix(sc, theme::ease_out(p)),
        None => sc,
    };
    let since = view::since(a);

    // The label: status and name, then which agent and since when.
    let x = area.x + 2;
    let end = chart.track.x.saturating_sub(2);
    let room = |from: u16| end.saturating_sub(from);
    let glyph = match a.status {
        Status::Working => board::spinner(t + ph).to_string(),
        s => s.symbol().to_owned(),
    };
    put(
        buf,
        x,
        area.y,
        &glyph,
        1,
        style(lead).add_modifier(Modifier::BOLD),
    );
    let mut name_end = end;
    if let Some((worst, count)) = guardview::summary(a) {
        let flag = format!("▲{count}");
        let w = flag.width() as u16;
        if room(x + 2) > w + 4 {
            let flagged = style(guardview::color(worst)).add_modifier(Modifier::BOLD);
            put(buf, end - w, area.y, &flag, w, flagged);
            name_end = end - w - 1;
        }
    }
    let width = name_end.saturating_sub(x + 2);
    let name = util::truncate(a.name(), usize::from(width));
    let bold = style(theme::TEXT).add_modifier(Modifier::BOLD);
    put(buf, x + 2, area.y, &name, width, bold);
    let y = area.y + 1;
    let after = put(buf, x + 2, y, a.kind.label(), room(x + 2), style(ac));
    let mut rest = format!(" · {}", a.status.label());
    if let Some(since) = since {
        rest.push_str(&format!(" · {}", util::fmt_duration(chart.now - since)));
    }
    let rest = util::truncate(&rest, usize::from(room(after)));
    put(buf, after, y, &rest, room(after), style(theme::DIM));

    // The track: ticks behind, a thin bar since it started, a thick one since it has been in
    // its status.
    let tick = style(theme::FAINT.mix(bg, 0.35));
    for (tx, _) in chart.ticks() {
        for ty in area.y..area.bottom() {
            put(buf, tx, ty, "┊", 1, tick);
        }
    }
    let now = chart.now_x();
    let start = chart.at(a.started_at).min(now);
    let run = theme::FAINT.mix(ac, 0.3);
    for bx in start..=now {
        put(buf, bx, area.y, "▂", 1, style(run));
    }
    if let Some(since) = since {
        let from = chart.at(since).clamp(start, now);
        let len = f64::from(now - from + 1);
        // A light runs along the bar of an agent at work, toward now.
        let band = (t * 12.0 + ph) % (len + 16.0) - 4.0;
        for bx in from..=now {
            let color = match a.status {
                Status::Working => {
                    let d = (f64::from(bx - from) - band).abs();
                    sc.mix(theme::WHITE, (1.0 - d / 4.0).max(0.0) as f32 * 0.55)
                }
                Status::Input => sc.mix(theme::WHITE, 0.35 * theme::pulse(t, 1.2)),
                _ => sc,
            };
            put(buf, bx, area.y, "▄", 1, style(color));
        }
    }
    for f in &a.guard {
        let fx = chart.at(f.at).clamp(start, now);
        let flagged = style(guardview::color(f.level)).add_modifier(Modifier::BOLD);
        put(buf, fx, area.y + 1, "▲", 1, flagged);
    }

    if n.fx.appear < 1.0 {
        theme::fade(buf, area, theme::BG, 1.0 - theme::ease_out(n.fx.appear));
    }
}

/// What the bars and marks mean, and how many agents are below, scrolled out of view.
fn key(buf: &mut Buffer, area: Rect, below: usize) {
    let dim = Style::new().fg(theme::DIM.c());
    if below > 0 {
        let more = format!("▼ {below} more");
        let style = Style::new().fg(theme::MUTED.c());
        put(
            buf,
            area.x + 2,
            area.y,
            &more,
            area.width.saturating_sub(4),
            style,
        );
    }
    let parts: [(&str, Rgb, &str); 3] = [
        ("▂▂", theme::FAINT.mix(theme::MUTED, 0.3), " running   "),
        (
            "▄▄",
            theme::status(Status::Working),
            " in its status now   ",
        ),
        ("▲", guardview::color(Level::Warn), " flagged by the guard"),
    ];
    let width: u16 = parts
        .iter()
        .map(|(m, _, text)| (m.width() + text.width()) as u16)
        .sum();
    let left = if below > 0 { 16 } else { 2 };
    if area.width < width + left + 2 {
        return;
    }
    let mut x = area.right() - width - 2;
    for (mark, color, text) in parts {
        x = put(buf, x, area.y, mark, 2, Style::new().fg(color.c()));
        x = put(buf, x, area.y, text, text.width() as u16, dim);
    }
}
