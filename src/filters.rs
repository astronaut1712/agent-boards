//! The Jira view's filter dialog: whose tickets, which statuses, which project. The choices
//! are the usual ones plus what Jira's answers have shown so far; a project key can also be
//! typed. Applying sends Jira the JQL the filters make.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthChar;

use crate::board::put;
use crate::dispatch::Dispatcher;
use crate::jira::{Assignee, Filters, Statuses};
use crate::theme;

pub enum Outcome {
    Stay,
    Cancel,
    Apply(Filters),
}

pub struct Editor {
    row: usize,
    draft: Filters,
    people: Vec<Assignee>,
    statuses: Vec<Statuses>,
    projects: Vec<Option<String>>,
    /// A project key is being typed (the first key replaces what the row showed).
    typed: bool,
    /// The JQL in the settings, which the filters narrow.
    base: Option<String>,
}

const ROWS: usize = 3;
const PROJECT: usize = 2;

impl Editor {
    pub fn open(d: &Dispatcher) -> Self {
        let draft = d.filters.clone();
        let mut people = vec![Assignee::Me, Assignee::Unassigned, Assignee::Anyone];
        people.extend(d.known.people.iter().cloned().map(Assignee::Person));
        keep(&mut people, &draft.assignee);
        let mut statuses = vec![
            Statuses::NotDone,
            Statuses::ToDo,
            Statuses::InProgress,
            Statuses::Done,
            Statuses::Any,
        ];
        statuses.extend(d.known.statuses.iter().cloned().map(Statuses::Named));
        keep(&mut statuses, &draft.status);
        let mut projects = vec![None];
        projects.extend(d.known.projects.iter().cloned().map(Some));
        keep(&mut projects, &draft.project);
        Editor {
            row: 0,
            draft,
            people,
            statuses,
            projects,
            typed: false,
            base: d.config.as_ref().and_then(|c| c.jql.clone()),
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        match key.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter => return Outcome::Apply(self.draft.clone()),
            KeyCode::Up | KeyCode::BackTab => self.row = (self.row + ROWS - 1) % ROWS,
            KeyCode::Down | KeyCode::Tab => self.row = (self.row + 1) % ROWS,
            KeyCode::Left => self.step(-1),
            KeyCode::Right => self.step(1),
            KeyCode::Backspace if self.row == PROJECT => {
                let mut typed = self.draft.project.clone().unwrap_or_default();
                typed.pop();
                self.typed = true;
                self.draft.project = Some(typed).filter(|k| !k.is_empty());
            }
            KeyCode::Char(c)
                if self.row == PROJECT && (c.is_ascii_alphanumeric() || c == '_' || c == '-') =>
            {
                let mut typed = match self.typed {
                    true => self.draft.project.clone().unwrap_or_default(),
                    false => String::new(),
                };
                typed.push(c.to_ascii_uppercase());
                self.typed = true;
                self.draft.project = Some(typed);
            }
            _ => {}
        }
        Outcome::Stay
    }

    fn step(&mut self, delta: isize) {
        match self.row {
            0 => cycle(&self.people, &mut self.draft.assignee, delta),
            1 => cycle(&self.statuses, &mut self.draft.status, delta),
            _ => {
                self.typed = false;
                cycle(&self.projects, &mut self.draft.project, delta);
            }
        }
    }

    pub fn draw(&self, buf: &mut Buffer, screen: Rect, t: f64) {
        let width = screen.width.saturating_sub(4).min(84);
        let height = screen.height.saturating_sub(2).min(11);
        if width < 44 || height < 9 {
            return;
        }
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let accent = theme::GRADIENT[1];
        let bg = theme::CARD_SELECTED;
        let dim = Style::new().fg(theme::DIM.c()).bg(bg.c());
        let text = Style::new().fg(theme::TEXT.c()).bg(bg.c());
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(accent.c()).bg(bg.c()))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                " filter tickets ",
                Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(
                Line::from(Span::styled(
                    " ↑↓ filter · ←→ change · type a project key · enter apply · esc ",
                    Style::new().fg(theme::DIM.c()),
                ))
                .right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        let x0 = inner.x + 2;
        let right = inner.right().saturating_sub(1);
        let project = self.draft.project.clone().unwrap_or_else(|| "all".into());
        let rows = [
            (
                "assignee",
                self.draft.assignee.label(),
                position(&self.people, &self.draft.assignee),
                self.people.len(),
            ),
            (
                "status",
                self.draft.status.label(),
                position(&self.statuses, &self.draft.status),
                self.statuses.len(),
            ),
            (
                "project",
                project,
                position(&self.projects, &self.draft.project),
                self.projects.len(),
            ),
        ];
        for (i, (name, value, at, n)) in rows.iter().enumerate() {
            let y = inner.y + 1 + i as u16;
            let on = i == self.row;
            let label = if on {
                text.add_modifier(Modifier::BOLD)
            } else {
                dim
            };
            put(buf, x0, y, name, 10, label);
            let typing = on && i == PROJECT && self.typed;
            let cursor = if typing && (t * 2.0) as i64 % 2 == 0 {
                "▏"
            } else {
                " "
            };
            let shown = match (on, typing) {
                (true, true) => format!(" {value}{cursor} "),
                (true, false) => format!(" ‹ {value} › "),
                (false, _) => format!("   {value}   "),
            };
            let style = if on {
                Style::new()
                    .fg(theme::INK.c())
                    .bg(accent.c())
                    .add_modifier(Modifier::BOLD)
            } else {
                text
            };
            let x = put(
                buf,
                x0 + 11,
                y,
                &shown,
                right.saturating_sub(x0 + 11),
                style,
            );
            let count = match at {
                Some(a) => format!("{} of {n}", a + 1),
                None => "typed".into(),
            };
            put(buf, x + 2, y, &count, right.saturating_sub(x + 2), dim);
        }
        // The query the filters make, wrapped.
        let y = inner.y + 5;
        put(buf, x0, y, "JQL", 10, dim);
        let room = usize::from(right.saturating_sub(x0 + 11)).max(10);
        let jql = self.draft.jql(self.base.as_deref());
        for (i, line) in wrap(&jql, room)
            .iter()
            .take(usize::from(inner.bottom().saturating_sub(y)))
            .enumerate()
        {
            put(
                buf,
                x0 + 11,
                y + i as u16,
                line,
                right.saturating_sub(x0 + 11),
                Style::new().fg(theme::BRANCH.c()).bg(bg.c()),
            );
        }
    }
}

/// The current value stays a choice, even when it isn't one of the usual ones.
fn keep<T: PartialEq + Clone>(options: &mut Vec<T>, current: &T) {
    if !options.contains(current) {
        options.push(current.clone());
    }
}

fn position<T: PartialEq>(options: &[T], current: &T) -> Option<usize> {
    options.iter().position(|o| o == current)
}

fn cycle<T: PartialEq + Clone>(options: &[T], current: &mut T, delta: isize) {
    if options.is_empty() {
        return;
    }
    let at = position(options, current).unwrap_or(0) as isize;
    *current = options[(at + delta).rem_euclid(options.len() as isize) as usize].clone();
}

/// Lines of at most `width` columns, broken at spaces where possible.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in s.split(' ') {
        let w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
        if used > 0 && used + 1 + w > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        line.push_str(word);
        used += w;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
