//! The guard's popup (`!`): everything the guard flagged, newest first.

use chrono::Utc;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use crate::board::put;
use crate::guard::{Config, Finding, Level};
use crate::model::{Agent, Status};
use crate::theme::{self, Rgb};
use crate::util;

pub enum Outcome {
    Stay,
    Close,
    /// Select this agent on the board.
    Go(u32),
}

#[derive(Default)]
pub struct Popup {
    selected: usize,
}

/// Every finding with its agent, newest first.
pub fn entries(agents: &[Agent]) -> Vec<(&Agent, &Finding)> {
    let mut all: Vec<(&Agent, &Finding)> = agents
        .iter()
        .flat_map(|a| a.guard.iter().map(move |f| (a, f)))
        .collect();
    all.sort_by_key(|(_, f)| std::cmp::Reverse(f.at));
    all
}

/// Red for an alert, yellow for a warning.
pub fn color(level: Level) -> Rgb {
    match level {
        Level::Alert => theme::status(Status::Failed),
        Level::Warn => theme::status(Status::Waiting),
    }
}

/// The worst level among an agent's findings, and how many it has.
pub fn summary(a: &Agent) -> Option<(Level, usize)> {
    let worst = a.guard.iter().map(|f| f.level).max()?;
    Some((worst, a.guard.len()))
}

impl Popup {
    pub fn key(&mut self, key: KeyEvent, agents: &[Agent]) -> Outcome {
        let n = entries(agents).len();
        let last = n.saturating_sub(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('!') => return Outcome::Close,
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::PageDown => self.selected = (self.selected + 8).min(last),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::Enter => {
                return match entries(agents).get(self.selected.min(last)) {
                    Some((a, _)) => Outcome::Go(a.pid),
                    None => Outcome::Close,
                };
            }
            _ => {}
        }
        Outcome::Stay
    }

    pub fn draw(&self, buf: &mut Buffer, screen: Rect, agents: &[Agent], error: Option<&str>) {
        let width = screen.width.saturating_sub(6).min(112);
        if width < 40 || screen.height < 10 {
            return;
        }
        let room = usize::from(width.saturating_sub(6));
        let bg = theme::CARD_SELECTED;
        let accent = theme::status(Status::Failed);
        let on_bg = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
        let text = on_bg(theme::TEXT);
        let dim = on_bg(theme::DIM);
        let muted = on_bg(theme::MUTED);

        let list = entries(agents);
        let selected = self.selected.min(list.len().saturating_sub(1));
        let now = Utc::now();
        let mut lines: Vec<Vec<(String, Style)>> = vec![Vec::new()];
        let path = Config::path();
        let shown = util::short_path(&path);
        let settings = if path.exists() {
            format!("settings: {shown}")
        } else {
            format!("built-in settings · `agent-boards guard init` writes {shown} to edit")
        };
        lines.push(vec![(util::truncate(&settings, room), dim)]);
        if let Some(e) = error {
            let line = util::truncate(&format!("✕ {}", util::one_line(e, 300)), room);
            lines.push(vec![(line, on_bg(accent))]);
        }
        lines.push(Vec::new());
        if list.is_empty() {
            let about = "Nothing flagged. The guard watches for sessions that skip approvals or \
                         run without a sandbox, files written outside an agent's folder, secrets, \
                         risky commands, and MCP tools that change things.";
            for l in util::wrap(about, room) {
                lines.push(vec![(l, muted)]);
            }
        }
        let mut focus = (lines.len(), lines.len());
        for (i, (a, f)) in list.iter().enumerate() {
            let on = i == selected;
            if on {
                focus.0 = lines.len();
            }
            let c = color(f.level);
            let bold = |s: Style| s.add_modifier(Modifier::BOLD);
            let mut head = vec![
                (if on { "› " } else { "  " }.to_owned(), bold(on_bg(accent))),
                (
                    format!(" ▲ {:<5} ", f.level.label()),
                    bold(Style::new().fg(theme::INK.c()).bg(c.c())),
                ),
                (
                    format!("  {} ", a.kind.label()),
                    bold(on_bg(theme::agent(a.kind))),
                ),
                (a.name().to_owned(), if on { bold(text) } else { text }),
                (
                    format!("  {}", f.why),
                    bold(on_bg(if on { theme::TEXT } else { c })),
                ),
            ];
            if f.count > 1 {
                head.push((format!(" ×{}", f.count), dim));
            }
            if let Some(by) = &f.by {
                head.push((format!("  ↳ {by}"), dim));
            }
            head.push((format!("  {} ago", util::fmt_duration(now - f.at)), dim));
            lines.push(head);
            let what = util::truncate(&f.what, room.saturating_sub(5));
            lines.push(vec![
                ("     ".into(), dim),
                (what, if on { text } else { muted }),
            ]);
            if on {
                focus.1 = lines.len();
            }
        }
        lines.push(Vec::new());

        let alerts = list.iter().filter(|(_, f)| f.level == Level::Alert).count();
        let warnings = list.len() - alerts;
        let count = |n: usize, one: &str, many: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {many}")),
        };
        let counts: Vec<String> = [
            count(alerts, "alert", "alerts"),
            count(warnings, "warning", "warnings"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let title = match counts.is_empty() {
            true => " ▲ guard ".to_owned(),
            false => format!(" ▲ guard · {} ", counts.join(", ")),
        };
        let hint = match list.is_empty() {
            true => " esc close ",
            false => " ↑↓ choose · enter go to the agent · esc close ",
        };

        // Floats above the middle of the screen, as tall as it needs.
        let height = (lines.len() as u16 + 2).min(screen.height.saturating_sub(2));
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height.saturating_sub(height)) / 3,
            width,
            height,
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(on_bg(accent))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                title,
                on_bg(accent).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(
                Line::from(Span::styled(hint, Style::new().fg(theme::DIM.c()))).right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        // Scroll so the chosen finding shows in full.
        let rows = usize::from(inner.height);
        let first = focus.1.saturating_sub(rows).min(focus.0);
        let x0 = inner.x + 1;
        let right = inner.right().saturating_sub(1);
        for (row, parts) in lines.iter().skip(first).take(rows).enumerate() {
            let y = inner.y + row as u16;
            let mut x = x0;
            for (s, style) in parts {
                x = put(buf, x, y, s, right.saturating_sub(x), *style);
            }
        }
    }
}
