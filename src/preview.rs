//! A live, enlarged view of an agent's terminal pane: what its tab shows right now, colors
//! included, refreshed a few times a second.
//!
//! Scrolled up, it holds still and reads the scrollback above the screen, a few hundred lines
//! at a time. Dragging the mouse across it selects text, which is copied when the button is
//! let go.

use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ansi;
use crate::board;
use crate::model::Agent;
use crate::send::{self, Pane};
use crate::theme;
use crate::util;

/// How often the pane is read again.
const EVERY: Duration = Duration::from_millis(400);
/// Scrollback is read this many lines at a time, up to `HISTORY_MAX`.
const HISTORY_STEP: usize = 500;
const HISTORY_MAX: usize = 3000;
/// Lines the wheel scrolls by.
const WHEEL: isize = 3;

/// What a read of the pane gave: the pane, its text, and the scrollback it was asked for.
struct Capture {
    pane: Pane,
    text: ansi::Text,
    history: usize,
}

/// A place in the text: a line, counted back from the last one (so that scrollback read in
/// above doesn't move it), and a column, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pos {
    back: usize,
    col: usize,
}

impl Pos {
    /// Earlier in the text: further back, or further left on the same line.
    fn before(self, other: Pos) -> bool {
        (std::cmp::Reverse(self.back), self.col) < (std::cmp::Reverse(other.back), other.col)
    }
}

/// What a mouse event asks of the dashboard.
pub enum Mouse {
    Nothing,
    /// A click on a web link.
    Open(String),
    /// Text was selected: put it on the clipboard.
    Copy(String),
}

pub struct Preview {
    pub pid: u32,
    pane: Option<Pane>,
    lines: Vec<Line<'static>>,
    /// The web links in `lines`.
    links: Vec<ansi::Link>,
    error: Option<String>,
    /// A read under way, and whether it was asked for (more scrollback) rather than due.
    pending: Option<(Receiver<Result<Capture, String>>, bool)>,
    last: Option<Instant>,
    updated: Option<Instant>,
    /// Lines of scrollback read above the screen.
    history: usize,
    /// More scrollback asked for, to read next.
    want: Option<usize>,
    /// Whether the terminal may keep more scrollback than was read.
    more: bool,
    /// How far up from the end of the output the view is, in lines; 0 follows the output.
    offset: usize,
    /// Selected text: where the drag started, and where it is now.
    select: Option<(Pos, Pos)>,
    /// Where the button went down, until it comes up.
    press: Option<Pos>,
    /// Where the text was drawn last, and its first line there.
    shown: Option<(Rect, usize)>,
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
            history: 0,
            want: None,
            more: true,
            offset: 0,
            select: None,
            press: None,
            shown: None,
        };
        p.tick();
        p
    }

    pub fn pane(&self) -> Option<&Pane> {
        self.pane.as_ref()
    }

    /// Held still: scrolled up to be read, or text being selected.
    pub fn paused(&self) -> bool {
        self.offset > 0 || self.select.is_some() || self.press.is_some()
    }

    /// Takes a finished read, and starts the next one when it is due or more scrollback was
    /// asked for.
    pub fn tick(&mut self) {
        if let Some((rx, asked)) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            let asked = *asked;
            self.pending = None;
            match result {
                // A refresh that was under way when the view stopped to be read is dropped,
                // so the text doesn't move under the reader.
                Ok(_) if self.paused() && !asked => {}
                Ok(capture) => self.take(capture),
                Err(e) => self.error = Some(e),
            }
        }
        if self.pending.is_some() {
            return;
        }
        let due = self.last.is_none_or(|t| t.elapsed() >= EVERY);
        let history = match self.want.take() {
            Some(n) => n,
            None if due && !self.paused() => self.history,
            None => return,
        };
        let asked = history != self.history;
        let (tx, rx) = mpsc::channel();
        let (pid, known) = (self.pid, self.pane.clone());
        thread::spawn(move || {
            let result = known
                .map_or_else(|| send::locate(pid), Ok)
                .and_then(|pane| {
                    let text = send::capture_back(&pane, history)?;
                    Ok(Capture {
                        pane,
                        text: ansi::parse(&text),
                        history,
                    })
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        self.pending = Some((rx, asked));
        self.last = Some(Instant::now());
    }

    fn take(&mut self, c: Capture) {
        let ansi::Text { mut lines, links } = c.text;
        // Blank rows under the last output would push it out of view.
        while lines
            .last()
            .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
        {
            lines.pop();
        }
        if c.history > self.history {
            // Far fewer lines than asked for: the terminal keeps no more.
            self.more = lines.len().saturating_sub(self.lines.len()) >= HISTORY_STEP / 2;
        }
        self.history = c.history;
        self.pane = Some(c.pane);
        self.links = links.into_iter().filter(|l| l.line < lines.len()).collect();
        self.lines = lines;
        self.error = None;
        self.updated = Some(Instant::now());
    }

    /// The text's rows on screen, as last drawn.
    fn rows(&self) -> usize {
        self.shown
            .map_or(1, |(area, _)| usize::from(area.height))
            .max(1)
    }

    /// Scrolls the view up (`up` > 0) or down, reading more scrollback near its top.
    pub fn scroll(&mut self, up: isize) {
        let rows = self.rows();
        let top = self.lines.len().saturating_sub(rows);
        // While more scrollback is on its way, the view may go up as far as it will reach.
        let reach = if self.loading() {
            top + HISTORY_STEP
        } else {
            top
        };
        self.offset = (self.offset as isize + up).clamp(0, reach as isize) as usize;
        let near_top = top.saturating_sub(self.offset) < rows;
        if up > 0 && near_top && self.more && self.history < HISTORY_MAX && !self.loading() {
            self.want = Some((self.history + HISTORY_STEP).min(HISTORY_MAX));
        }
        if up < 0 && self.offset == 0 && self.select.is_none() {
            self.live();
        }
    }

    /// More scrollback was asked for, or is being read.
    fn loading(&self) -> bool {
        self.want.is_some() || self.reading_back()
    }

    /// A page up or down.
    pub fn page(&mut self, up: bool) {
        let n = self.rows().saturating_sub(2).max(1) as isize;
        self.scroll(if up { n } else { -n });
    }

    /// To the top of what was read (and reads further back).
    pub fn top(&mut self) {
        self.scroll(self.lines.len() as isize);
    }

    /// Back to the end of the output, following it again with the screen alone.
    pub fn live(&mut self) {
        self.offset = 0;
        self.select = None;
        self.press = None;
        self.want = None;
        self.history = 0;
        self.more = true;
    }

    /// Clears the selection; says whether there was one.
    pub fn unselect(&mut self) -> bool {
        self.press = None;
        self.select.take().is_some()
    }

    /// More scrollback is being read.
    fn reading_back(&self) -> bool {
        self.pending.as_ref().is_some_and(|(_, asked)| *asked)
    }

    /// The text at a point on screen: `None` outside it, unless `clamp` brings the point in.
    fn at(&self, x: u16, y: u16, clamp: bool) -> Option<Pos> {
        let (area, first) = self.shown?;
        if self.lines.is_empty() || area.width == 0 || area.height == 0 {
            return None;
        }
        let inside = area.contains((x, y).into());
        if !inside && !clamp {
            return None;
        }
        let x = x.clamp(area.x, area.right() - 1);
        let y = y.clamp(area.y, area.bottom() - 1);
        let line = (first + usize::from(y - area.y)).min(self.lines.len() - 1);
        Some(Pos {
            back: self.lines.len() - 1 - line,
            col: usize::from(x - area.x),
        })
    }

    /// The selection, earlier end first.
    fn range(&self) -> Option<(Pos, Pos)> {
        let (a, b) = self.select?;
        Some(if b.before(a) { (b, a) } else { (a, b) })
    }

    /// The columns of a line the selection covers, if it covers any.
    fn covered(&self, back: usize) -> Option<(usize, usize)> {
        let (start, end) = self.range()?;
        if back > start.back || back < end.back {
            return None;
        }
        let from = if back == start.back { start.col } else { 0 };
        let to = if back == end.back {
            end.col
        } else {
            usize::MAX
        };
        Some((from, to))
    }

    /// A line as plain text.
    fn plain(&self, back: usize) -> String {
        let i = self.lines.len() - 1 - back;
        self.lines[i]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    /// The selected text, a line per line, without trailing spaces.
    fn selected_text(&self) -> String {
        let Some((start, end)) = self.range() else {
            return String::new();
        };
        let mut out = Vec::new();
        for back in (end.back..=start.back).rev() {
            let Some((from, to)) = self.covered(back) else {
                continue;
            };
            out.push(cells(&self.plain(back), from, to).trim_end().to_owned());
        }
        out.join("\n")
    }

    /// What `y` copies: the selection, or else what is in view.
    pub fn copy_text(&self) -> String {
        if self.select.is_some() {
            return self.selected_text();
        }
        let Some((_, first)) = self.shown else {
            return String::new();
        };
        let end = (first + self.rows()).min(self.lines.len());
        let lines: Vec<String> = (first..end)
            .map(|i| self.plain(self.lines.len() - 1 - i).trim_end().to_owned())
            .collect();
        lines.join("\n").trim_matches('\n').to_owned()
    }

    /// The web link at a place in the text.
    fn link_at(&self, p: Pos) -> Option<String> {
        let line = self.lines.len().checked_sub(1 + p.back)?;
        self.links
            .iter()
            .find(|l| l.line == line && (l.col..l.col + l.width).contains(&p.col))
            .map(|l| l.url.clone())
    }

    /// The wheel scrolls; a drag selects, and the selection is copied when the button comes
    /// up; a click without a drag opens the link under it.
    pub fn mouse(&mut self, m: MouseEvent) -> Mouse {
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll(WHEEL),
            MouseEventKind::ScrollDown => self.scroll(-WHEEL),
            MouseEventKind::Down(MouseButton::Left) => {
                self.select = None;
                self.press = self.at(m.column, m.row, false);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(start) = self.press else {
                    return Mouse::Nothing;
                };
                // Past the top or the bottom: the view scrolls along.
                if let Some((area, _)) = self.shown {
                    if m.row < area.y {
                        self.scroll(1);
                    } else if m.row >= area.bottom() {
                        self.scroll(-1);
                    }
                }
                if let Some(end) = self.at(m.column, m.row, true) {
                    self.select = Some((start, end));
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let press = self.press.take();
                match self.select {
                    Some((a, b)) if a != b => {
                        let text = self.selected_text();
                        if !text.trim().is_empty() {
                            return Mouse::Copy(text);
                        }
                    }
                    _ => {
                        self.select = None;
                        if let Some(url) = press.and_then(|p| self.link_at(p)) {
                            return Mouse::Open(url);
                        }
                    }
                }
            }
            _ => {}
        }
        Mouse::Nothing
    }

    /// Draws the pane, with the selection and its web links marked, and its keys along the
    /// bottom unless `keys` is false: a prompt box docked under it has keys of its own.
    pub fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        agent: Option<&Agent>,
        keys: bool,
        t: f64,
    ) {
        if area.width < 20 || area.height < 5 {
            self.shown = None;
            return;
        }
        let ac = agent.map_or(theme::MUTED, |a| theme::agent(a.kind));
        let title = match agent {
            Some(a) => {
                let sc = theme::status(a.status);
                Line::from(vec![
                    Span::styled(
                        format!(" ▣ {} · {} ", a.kind.label(), a.name()),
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
        let place = self.pane.as_ref().map(Pane::describe).unwrap_or_default();
        let state = if self.reading_back() {
            format!(" {} reading earlier output · {place} ", board::spinner(t))
        } else if self.paused() {
            let mut what = Vec::new();
            if self.offset > 0 {
                what.push(format!("↑ {} lines", self.offset));
            }
            if self.select.is_some() {
                what.push("selecting".to_owned());
            }
            let top = self.lines.len().saturating_sub(self.rows());
            if self.offset > 0 && self.offset >= top && (!self.more || self.history >= HISTORY_MAX)
            {
                what.push("the start of what it keeps".to_owned());
            }
            format!(" ‖ paused · {} · {place} ", what.join(" · "))
        } else if self.updated.is_some() {
            let dot = if (t * 2.0) as i64 % 2 == 0 {
                "●"
            } else {
                "○"
            };
            format!(" {dot} live · {place} ")
        } else {
            format!(" {} reading the pane ", board::spinner(t))
        };
        // The full hints, or the short ones when they don't fit along the border.
        let hints: [&str; 2] = if self.select.is_some() {
            [
                " ctrl-y copy again · esc clear · end back to live · ? keys ",
                " ctrl-y copy · esc clear · ? keys ",
            ]
        } else if self.paused() {
            [
                " type to prompt · ↑↓ pgup pgdn scroll · end back to live · drag to select · ctrl-y copy · ? keys · esc close ",
                " type to prompt · end back to live · ? keys · esc close ",
            ]
        } else {
            [
                " type to prompt · wheel/↑↓ scroll · drag to select · enter go to the tab · ←→ other agents · ? keys · esc close ",
                " type to prompt · ↑↓ scroll · enter go to the tab · ? keys · esc close ",
            ]
        };
        let room = usize::from(area.width.saturating_sub(2));
        let hints = if hints[0].width() <= room {
            hints[0]
        } else {
            hints[1]
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ac.c()))
            .title(title)
            .title_top(Line::styled(state, Style::new().fg(theme::DIM.c())).right_aligned());
        if keys {
            block = block
                .title_bottom(Line::styled(hints, Style::new().fg(theme::DIM.c())).right_aligned());
        }
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);

        if let Some(e) = &self.error {
            self.shown = None;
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
            return;
        }
        // The bottom of the screen is where the agent writes; keep it in view unless scrolled.
        let rows = usize::from(inner.height);
        let len = self.lines.len();
        if !self.loading() {
            self.offset = self.offset.min(len.saturating_sub(rows));
        }
        let first = len.saturating_sub(rows + self.offset);
        let end = (first + rows).min(len);
        self.shown = Some((inner, first));
        Paragraph::new(self.lines[first..end].to_vec()).render(inner, buf);
        for l in self.links.iter().filter(|l| (first..end).contains(&l.line)) {
            let y = inner.y + (l.line - first) as u16;
            let x = inner.x.saturating_add(l.col as u16);
            if x >= inner.right() {
                continue;
            }
            let width = (l.width as u16).min(inner.right() - x);
            underline(buf, Rect::new(x, y, width, 1));
        }
        // The selection, in reverse video.
        for i in first..end {
            let back = len - 1 - i;
            let Some((from, to)) = self.covered(back) else {
                continue;
            };
            let width = cells_wide(&self.plain(back));
            // An empty line in the middle shows as one cell, so the selection reads as one.
            let last = to.min(width.max(from + 1).saturating_sub(1));
            let y = inner.y + (i - first) as u16;
            for col in from..=last {
                let x = inner.x.saturating_add(col as u16);
                if x >= inner.right() {
                    break;
                }
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.modifier.insert(Modifier::REVERSED);
                }
            }
        }
    }
}

/// How many cells a line takes.
fn cells_wide(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// The characters of `text` that start in cells `from` to `to`, both included.
fn cells(text: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if col > to {
            break;
        }
        if col >= from {
            out.push(c);
        }
        col += w;
    }
    out
}

/// Marks a link as one.
pub fn underline(buf: &mut Buffer, rect: Rect) {
    for x in rect.left()..rect.right() {
        if let Some(cell) = buf.cell_mut((x, rect.y)) {
            cell.modifier.insert(Modifier::UNDERLINED);
        }
    }
}
