//! A live, enlarged view of an agent's terminal pane: what its tab shows right now, colors
//! included, refreshed a few times a second.

use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget};

use crate::ansi;
use crate::board;
use crate::model::Agent;
use crate::send::{self, Pane};
use crate::theme;
use crate::util;

/// How often the pane is read again.
const EVERY: Duration = Duration::from_millis(400);

type Capture = Result<(Pane, String), String>;

pub struct Preview {
    pub pid: u32,
    pane: Option<Pane>,
    lines: Vec<Line<'static>>,
    /// The web links in `lines`.
    links: Vec<ansi::Link>,
    error: Option<String>,
    pending: Option<Receiver<Capture>>,
    last: Option<Instant>,
    updated: Option<Instant>,
}

impl Preview {
    pub fn open(pid: u32) -> Self {
        let mut p = Preview {
            pid,
            pane: None,
            lines: Vec::new(),
            links: Vec::new(),
            error: None,
            pending: None,
            last: None,
            updated: None,
        };
        p.tick();
        p
    }

    pub fn pane(&self) -> Option<&Pane> {
        self.pane.as_ref()
    }

    /// Takes a finished capture and starts the next one when it is due.
    pub fn tick(&mut self) {
        if let Some(rx) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            self.pending = None;
            match result {
                Ok((pane, text)) => {
                    self.pane = Some(pane);
                    let ansi::Text { mut lines, links } = ansi::parse(&text);
                    // Blank rows under the last output would push it out of view.
                    while lines
                        .last()
                        .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
                    {
                        lines.pop();
                    }
                    self.links = links.into_iter().filter(|l| l.line < lines.len()).collect();
                    self.lines = lines;
                    self.error = None;
                    self.updated = Some(Instant::now());
                }
                Err(e) => self.error = Some(e),
            }
        }
        let due = self.last.is_none_or(|t| t.elapsed() >= EVERY);
        if self.pending.is_none() && due {
            let (tx, rx) = mpsc::channel();
            let (pid, known) = (self.pid, self.pane.clone());
            thread::spawn(move || {
                let result = known
                    .map_or_else(|| send::locate(pid), Ok)
                    .and_then(|pane| send::capture(&pane).map(|text| (pane, text)))
                    .map_err(|e| e.to_string());
                let _ = tx.send(result);
            });
            self.pending = Some(rx);
            self.last = Some(Instant::now());
        }
    }

    /// Draws the pane, and gives where its web links are on screen, to open on a click.
    pub fn draw(
        &self,
        buf: &mut Buffer,
        area: Rect,
        agent: Option<&Agent>,
        t: f64,
    ) -> Vec<(Rect, String)> {
        if area.width < 20 || area.height < 5 {
            return Vec::new();
        }
        let ac = agent.map_or(theme::MUTED, |a| theme::agent(a.kind));
        let title = match agent {
            Some(a) => {
                let sc = theme::status(a.status);
                Line::from(vec![
                    Span::styled(
                        format!(" ▣ {} · {} ", a.kind.label(), a.project),
                        Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {} {} ", a.status.symbol(), a.status.label()),
                        Style::new()
                            .fg(theme::INK.c())
                            .bg(sc.c())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                ])
            }
            None => Line::styled(
                format!(" ▣ pid {} (exited) ", self.pid),
                Style::new().fg(theme::DIM.c()),
            ),
        };
        let live = match (&self.pane, self.updated) {
            (Some(p), Some(_)) => {
                let dot = if (t * 2.0) as i64 % 2 == 0 {
                    "●"
                } else {
                    "○"
                };
                format!(" {dot} live · {} ", p.describe())
            }
            _ => format!(" {} reading the pane ", board::spinner(t)),
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ac.c()))
            .title(title)
            .title_top(Line::styled(live, Style::new().fg(theme::DIM.c())).right_aligned())
            .title_bottom(
                Line::styled(
                    " click a link to open it · enter go to the tab · p prompt · ←→ other agents · esc close ",
                    Style::new().fg(theme::DIM.c()),
                )
                .right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);

        if let Some(e) = &self.error {
            let msg = format!("can't show this tab: {}", util::one_line(e, 200));
            let y = inner.y + inner.height / 2;
            board::put(
                buf,
                inner.x + 2,
                y,
                &msg,
                inner.width.saturating_sub(4),
                Style::new().fg(theme::MUTED.c()),
            );
            return Vec::new();
        }
        // The bottom of the screen is where the agent writes; keep it in view.
        let rows = usize::from(inner.height);
        let first = self.lines.len().saturating_sub(rows);
        Paragraph::new(self.lines[first..].to_vec()).render(inner, buf);
        let mut links = Vec::new();
        for l in self.links.iter().filter(|l| l.line >= first) {
            let y = inner.y + (l.line - first) as u16;
            let x = inner.x.saturating_add(l.col as u16);
            if y >= inner.bottom() || x >= inner.right() {
                continue;
            }
            let width = (l.width as u16).min(inner.right() - x);
            let rect = Rect::new(x, y, width, 1);
            underline(buf, rect);
            links.push((rect, l.url.clone()));
        }
        links
    }
}

/// Marks a link as one.
pub fn underline(buf: &mut Buffer, rect: Rect) {
    for x in rect.left()..rect.right() {
        if let Some(cell) = buf.cell_mut((x, rect.y)) {
            cell.modifier.insert(Modifier::UNDERLINED);
        }
    }
}
