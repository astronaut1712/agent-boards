//! The usage pane of a provider: tokens (Kiro: credits) per hour over the last day and per day
//! over the last week and month, as bar charts that grow in when the pane opens.

use chrono::{DateTime, Timelike, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, put};
use crate::model::AgentKind;
use crate::theme::{self, Rgb};
use crate::usage::{ProviderUsage, Unit, Window};
use crate::util;

const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
/// Seconds the bars take to grow in.
const GROW: f32 = 0.7;
/// Columns between charts.
const GAP: u16 = 4;

pub struct Pane<'a> {
    pub kind: AgentKind,
    pub usage: Option<&'a ProviderUsage>,
    /// When the numbers were read; `None` until the first read finishes.
    pub updated: Option<DateTime<Utc>>,
    /// Logs are being read right now.
    pub reading: bool,
    /// A session of this provider is working, so the current bar pulses.
    pub busy: bool,
    /// Seconds since the pane opened.
    pub opened: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    Hours,
    Weekdays,
    Dates,
}

impl Scale {
    /// Bar columns per bucket, including the gap after it.
    fn step(self, width: u16, n: u16) -> u16 {
        let gap = u16::from(self == Scale::Weekdays);
        ((width + gap) / n.max(1)).max(1 + gap)
    }
}

struct Chart<'a> {
    title: &'a str,
    window: &'a Window,
    scale: Scale,
    unit: Unit,
    color: Rgb,
    /// 0 to 1 while the bars grow in.
    grow: f32,
    /// Brightness of the current bar while the provider is busy.
    live: f32,
}

pub fn draw(buf: &mut Buffer, area: Rect, p: &Pane, t: f64) {
    let ac = theme::agent(p.kind);
    let name = p.kind.display_name();
    let status = match (p.reading, p.updated) {
        (true, _) => format!(" {} reading logs ", board::spinner(t)),
        (false, Some(at)) => format!(" updated {} ago ", util::fmt_duration(Utc::now() - at)),
        (false, None) => String::new(),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BORDER.mix(ac, 0.4).c()))
        .title(Line::styled(
            format!(" {name} · usage "),
            Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
        ))
        .title_top(Line::styled(status, Style::new().fg(theme::DIM.c())).right_aligned());
    let inner = block.inner(area).inner(Margin::new(1, 0));
    block.render(area, buf);
    if inner.width < 10 || inner.height < 4 {
        return;
    }

    let Some(u) = p.usage else {
        let msg = if Unit::of(p.kind).is_none() {
            format!("{name} doesn't keep a record of its usage")
        } else if p.updated.is_none() {
            format!("{} reading {name} logs…", board::spinner(t))
        } else {
            "no usage in the last 30 days".to_owned()
        };
        let x = inner.x + inner.width.saturating_sub(msg.width() as u16) / 2;
        let style = Style::new().fg(theme::MUTED.c());
        put(buf, x, inner.y + inner.height / 2, &msg, inner.width, style);
        return;
    };

    let charts = [
        ("24h", &u.day, Scale::Hours),
        ("7d", &u.week, Scale::Weekdays),
        ("30d", &u.month, Scale::Dates),
    ];
    let slot = |k: u16| inner.width.saturating_sub(GAP * (k - 1)) / k;
    // As many charts as fit side by side, shortest period first.
    let shown = (1..=charts.len() as u16)
        .rev()
        .find(|&k| {
            charts[..usize::from(k)].iter().all(|(_, w, s)| {
                let n = w.buckets.len() as u16;
                s.step(slot(k), n) * n <= slot(k) + u16::from(*s == Scale::Weekdays)
            })
        })
        .unwrap_or(1);
    let width = slot(shown);
    for (i, (title, window, scale)) in (0..).zip(charts.iter().take(usize::from(shown))) {
        let rect = Rect::new(inner.x + i * (width + GAP), inner.y, width, inner.height);
        let chart = Chart {
            title,
            window,
            scale: *scale,
            unit: u.unit,
            color: ac,
            grow: theme::ease_out(((p.opened - f32::from(i) * 0.12) / GROW).clamp(0.0, 1.0)),
            live: if p.busy { theme::pulse(t, 1.4) } else { 0.0 },
        };
        draw_chart(buf, rect, &chart);
    }
}

fn amount(v: f64, unit: Unit) -> String {
    match unit {
        Unit::Tokens => util::fmt_tokens(v.round() as u64),
        Unit::Credits if v >= 1000.0 => format!("{:.1}k", v / 1000.0),
        Unit::Credits if v >= 100.0 => format!("{v:.0}"),
        Unit::Credits => format!("{v:.1}"),
    }
}

fn count(n: u64, one: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{} {one}{s}", util::fmt_tokens(n))
}

/// Draws styled pieces left to right, dropping whatever doesn't fit.
fn pieces(buf: &mut Buffer, area: Rect, y: u16, parts: &[(String, Style)]) {
    let mut x = area.x;
    for (s, style) in parts {
        let w = s.width() as u16;
        if x + w > area.right() {
            break;
        }
        x = put(buf, x, y, s, w, *style);
    }
}

fn draw_chart(buf: &mut Buffer, area: Rect, c: &Chart) {
    let w = c.window;
    let n = w.buckets.len() as u16;
    if n == 0 || area.height < 4 {
        return;
    }
    let dim = Style::new().fg(theme::DIM.c());
    let text = Style::new().fg(theme::TEXT.c());
    let step = c.scale.step(area.width, n);
    let bar = if step >= 2 { step - 1 } else { 1 };
    let bars_h = area.height.saturating_sub(5).max(2);
    let axis_y = area.y + 1 + bars_h;
    let values: Vec<f64> = w.buckets.iter().map(|b| b.value(c.unit)).collect();
    let max = values.iter().copied().fold(0.0, f64::max);
    let total = w.total.value(c.unit);

    // Header: period, total and the busiest bucket.
    let bold = |color: Rgb| Style::new().fg(color.c()).add_modifier(Modifier::BOLD);
    let x = put(buf, area.x, area.y, c.title, area.width, bold(c.color)) + 2;
    let unit = match c.unit {
        Unit::Tokens => "tokens",
        Unit::Credits => "credits",
    };
    let (sum, style) = if total > 0.0 {
        (
            format!("{} {unit}", amount(total, c.unit)),
            bold(theme::TEXT),
        )
    } else {
        ("no usage".to_owned(), dim)
    };
    let x = put(buf, x, area.y, &sum, area.right().saturating_sub(x), style);
    let peak = format!("peak {}", amount(max, c.unit));
    if max > 0.0 && x + 2 + peak.width() as u16 <= area.right() {
        let px = area.right() - peak.width() as u16;
        put(buf, px, area.y, &peak, peak.width() as u16, dim);
    }

    // Bars, darker toward the bottom; the current period is brighter.
    for (i, v) in (0..n).zip(&values) {
        let x = area.x + i * step;
        if x + bar > area.right() {
            break;
        }
        let eighths = if max > 0.0 && *v > 0.0 {
            let full = f64::from(bars_h * 8) * f64::from(c.grow);
            ((v / max) * full).round().max(1.0) as u16
        } else {
            0
        };
        let mut color = c.color;
        if i == n - 1 {
            color = color.mix(theme::WHITE, 0.2 + 0.35 * c.live);
        }
        for r in 0..bars_h {
            let fill = eighths.saturating_sub(r * 8).min(8);
            let (glyph, fg) = match fill {
                0 if r == 0 => ("▁", theme::FAINT),
                0 => continue,
                _ => {
                    let shade = 0.45 * (1.0 - f32::from(r + 1) / f32::from(bars_h));
                    (BLOCKS[usize::from(fill)], color.mix(theme::BG, shade))
                }
            };
            for dx in 0..bar {
                put(
                    buf,
                    x + dx,
                    axis_y - 1 - r,
                    glyph,
                    1,
                    Style::new().fg(fg.c()),
                );
            }
        }
    }

    // Time axis.
    let last = usize::from(n - 1);
    let mut free = area.x;
    let mut label = |buf: &mut Buffer, x: u16, s: &str, style: Style| {
        let width = s.width() as u16;
        if x >= free && x + width <= area.right() {
            free = put(buf, x, axis_y, s, width, style) + 1;
        }
    };
    for (i, start) in w.starts.iter().enumerate() {
        let x = area.x + i as u16 * step;
        match c.scale {
            Scale::Hours if start.hour() % 6 == 0 => {
                label(buf, x, &format!("{:02}:00", start.hour()), dim);
            }
            Scale::Weekdays => {
                let day: String = start
                    .format("%a")
                    .to_string()
                    .chars()
                    .take(usize::from(bar.max(1)))
                    .collect();
                let style = if i == last { text } else { dim };
                label(
                    buf,
                    x + bar.saturating_sub(day.width() as u16) / 2,
                    &day,
                    style,
                );
            }
            Scale::Dates if i == 0 || i == last / 2 || i == last => {
                let date = start.format("%b %-d").to_string();
                let width = date.width() as u16;
                let at = match i {
                    0 => x,
                    _ if i == last => (x + bar).saturating_sub(width),
                    _ => (x + bar / 2).saturating_sub(width / 2),
                };
                label(buf, at, &date, dim);
            }
            _ => {}
        }
    }

    if total <= 0.0 {
        return;
    }
    let t = w.total;
    let mut lines: Vec<Vec<(String, Style)>> = Vec::new();
    match c.unit {
        Unit::Tokens => {
            lines.push(vec![
                ("in ".into(), dim),
                (util::fmt_tokens(t.input), text),
                ("  cache ".into(), dim),
                (util::fmt_tokens(t.cached), text),
                ("  out ".into(), dim),
                (util::fmt_tokens(t.output), text),
            ]);
            lines.push(vec![
                (count(t.requests, "request"), text),
                (" · ".into(), dim),
                (count(w.sessions as u64, "session"), text),
            ]);
        }
        Unit::Credits => {
            lines.push(vec![
                (count(t.requests, "turn"), text),
                (" · ".into(), dim),
                (count(w.sessions as u64, "session"), text),
            ]);
            if t.requests > 0 {
                lines.push(vec![
                    (amount(t.credits / t.requests as f64, c.unit), text),
                    (" credits per turn".into(), dim),
                ]);
            }
        }
    }
    // Which models did the work, as many as fit.
    let mut models = Vec::new();
    let mut used = 0;
    for (name, share) in w.models.iter().take(3) {
        let name = name.strip_prefix("claude-").unwrap_or(name);
        let pct = if *share < 0.01 {
            "<1%".to_owned()
        } else {
            format!("{:.0}%", share * 100.0)
        };
        let sep = if models.is_empty() { "" } else { " · " };
        let width = sep.width() + name.width() + 1 + pct.width();
        if used + width > usize::from(area.width) {
            break;
        }
        used += width;
        models.push((sep.to_owned(), dim));
        models.push((format!("{name} "), Style::new().fg(theme::MUTED.c())));
        models.push((pct, text));
    }
    if !models.is_empty() {
        lines.push(models);
    }
    for (y, parts) in (axis_y + 1..area.bottom()).zip(&lines) {
        pieces(buf, area, y, parts);
    }
}
