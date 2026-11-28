//! The "new agent" dialog: pick an agent and a folder, and it starts in a new terminal tab.
//!
//! Folders come from where agents ran before (loaded in the background) or can be typed as a
//! path, with Tab completing directory names.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use chrono::Utc;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, put};
use crate::launch::{self, Folder};
use crate::model::{Agent, AgentKind};
use crate::theme::{self, Rgb};
use crate::util;

/// Which line takes the typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Folder,
    Command,
}

/// A folder the dialog offers.
struct Entry {
    path: PathBuf,
    folder: Option<usize>,
}

pub enum Outcome {
    Stay,
    Cancel,
    Launch { dir: PathBuf, command: String },
}

pub struct Picker {
    kinds: Vec<AgentKind>,
    kind: usize,
    commands: Vec<String>,
    folders: Vec<Folder>,
    loading: Option<Receiver<Vec<Folder>>>,
    input: String,
    field: Field,
    entries: Vec<Entry>,
    selected: usize,
    /// Rows of the list on screen, for the mouse: (y, entry index).
    rows: std::cell::RefCell<Vec<(Rect, usize)>>,
    chips: std::cell::RefCell<Vec<(Rect, usize)>>,
}

impl Picker {
    /// Opens with the agent `prefer` selected (or the first one) and recent folders loading.
    pub fn open(running: &[Agent], prefer: Option<AgentKind>) -> Self {
        let mut kinds = launch::available(running);
        if kinds.is_empty() {
            kinds.push(AgentKind::Claude);
        }
        let commands = kinds
            .iter()
            .map(|k| launch::default_command(*k, running))
            .collect();
        let kind = prefer
            .and_then(|p| kinds.iter().position(|k| *k == p))
            .unwrap_or(0);
        let (tx, rx) = mpsc::channel();
        let agents = running.to_vec();
        thread::spawn(move || {
            let _ = tx.send(launch::folders(&agents));
        });
        let mut p = Picker {
            kinds,
            kind,
            commands,
            folders: Vec::new(),
            loading: Some(rx),
            input: String::new(),
            field: Field::Folder,
            entries: Vec::new(),
            selected: 0,
            rows: Default::default(),
            chips: Default::default(),
        };
        p.refresh();
        p
    }

    /// Picks up the folder list once it has loaded.
    fn poll(&mut self) {
        let Some(rx) = &self.loading else { return };
        if let Ok(folders) = rx.try_recv() {
            self.folders = folders;
            self.loading = None;
            self.refresh();
        }
    }

    pub fn tick(&mut self) {
        self.poll();
    }

    fn command(&mut self) -> &mut String {
        &mut self.commands[self.kind]
    }

    /// Rebuilds the list for what has been typed: a path lists its subfolders; other text
    /// filters the recent folders.
    fn refresh(&mut self) {
        let typed = self.input.trim();
        let mut entries = Vec::new();
        if typed.starts_with('/') || typed.starts_with('~') {
            let path = expand(typed);
            if path.is_dir() && typed.ends_with('/') {
                entries.push(Entry {
                    path: path.clone(),
                    folder: None,
                });
            }
            let (parent, prefix) = if typed.ends_with('/') {
                (path.clone(), String::new())
            } else {
                (
                    path.parent().map(Path::to_path_buf).unwrap_or_default(),
                    util::file_name(&path).to_lowercase(),
                )
            };
            let mut subs: Vec<PathBuf> = util::read_dir(&parent)
                .into_iter()
                .filter(|p| p.is_dir())
                .filter(|p| {
                    let name = util::file_name(p).to_lowercase();
                    name.starts_with(&prefix) && (prefix.starts_with('.') || !name.starts_with('.'))
                })
                .collect();
            subs.sort();
            entries.extend(
                subs.into_iter()
                    .take(200)
                    .map(|path| Entry { path, folder: None }),
            );
        } else {
            let needle = typed.to_lowercase();
            let mut scored: Vec<(u8, usize)> = self
                .folders
                .iter()
                .enumerate()
                .filter_map(|(i, f)| {
                    let path = f.path.to_string_lossy().to_lowercase();
                    let name = util::file_name(&f.path).to_lowercase();
                    let score = if needle.is_empty() || name.starts_with(&needle) {
                        0
                    } else if name.contains(&needle) {
                        1
                    } else if path.contains(&needle) {
                        2
                    } else if subsequence(&needle, &path) {
                        3
                    } else {
                        return None;
                    };
                    Some((score, i))
                })
                .collect();
            // Better matches first; among equals, the most recent (the list's order).
            scored.sort_by_key(|(score, i)| (*score, *i));
            entries.extend(scored.into_iter().map(|(_, i)| Entry {
                path: self.folders[i].path.clone(),
                folder: Some(i),
            }));
        }
        self.entries = entries;
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    pub fn paste(&mut self, text: &str) {
        let clean: String = text
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        match self.field {
            Field::Folder => {
                self.input.push_str(clean.trim());
                self.selected = 0;
                self.refresh();
            }
            Field::Command => self.command().push_str(&clean),
        }
    }

    /// Where the agent would start right now.
    fn target(&self) -> Option<PathBuf> {
        if let Some(e) = self.entries.get(self.selected) {
            return Some(e.path.clone());
        }
        let typed = expand(self.input.trim());
        typed.is_dir().then_some(typed)
    }

    fn launch(&self) -> Outcome {
        match self.target() {
            Some(dir) => Outcome::Launch {
                dir,
                command: self.commands[self.kind].trim().to_owned(),
            },
            None => Outcome::Stay,
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        self.poll();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Char('c') if ctrl => return Outcome::Cancel,
            KeyCode::Enter => return self.launch(),
            KeyCode::Char('e') if ctrl => {
                self.field = match self.field {
                    Field::Folder => Field::Command,
                    Field::Command => Field::Folder,
                };
            }
            KeyCode::Left => self.kind = (self.kind + self.kinds.len() - 1) % self.kinds.len(),
            KeyCode::Right => self.kind = (self.kind + 1) % self.kinds.len(),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1));
            }
            KeyCode::Tab if self.field == Field::Folder => {
                // Complete to the selected folder, ready to go into it.
                if let Some(e) = self.entries.get(self.selected) {
                    self.input = format!("{}/", util::short_path(&e.path).trim_end_matches('/'));
                    self.selected = 0;
                    self.refresh();
                }
            }
            KeyCode::Char('u') if ctrl => {
                match self.field {
                    Field::Folder => self.input.clear(),
                    Field::Command => self.command().clear(),
                }
                self.refresh();
            }
            KeyCode::Backspace => {
                match self.field {
                    Field::Folder => {
                        self.input.pop();
                    }
                    Field::Command => {
                        self.command().pop();
                    }
                }
                self.selected = 0;
                self.refresh();
            }
            KeyCode::Char(c) if !ctrl => {
                match self.field {
                    Field::Folder => self.input.push(c),
                    Field::Command => self.command().push(c),
                }
                self.selected = 0;
                self.refresh();
            }
            _ => {}
        }
        Outcome::Stay
    }

    /// A click picks an agent or a folder; clicking the selected folder starts the agent.
    pub fn click(&mut self, x: u16, y: u16) -> Outcome {
        let hit = |list: &[(Rect, usize)]| {
            list.iter()
                .find(|(r, _)| r.contains((x, y).into()))
                .map(|(_, i)| *i)
        };
        if let Some(i) = hit(&self.chips.borrow()) {
            self.kind = i;
            return Outcome::Stay;
        }
        if let Some(i) = hit(&self.rows.borrow()) {
            if i == self.selected {
                return self.launch();
            }
            self.selected = i;
        }
        Outcome::Stay
    }

    pub fn scroll(&mut self, down: bool) {
        if down {
            self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1));
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn draw(&self, buf: &mut Buffer, screen: Rect, t: f64) {
        let width = screen.width.saturating_sub(4).min(96);
        let height = screen.height.saturating_sub(4).min(22);
        if width < 40 || height < 10 {
            return;
        }
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let kind = self.kinds[self.kind];
        let ac = theme::agent(kind);
        let bg = theme::CARD_SELECTED;
        let dim = Style::new().fg(theme::DIM.c()).bg(bg.c());
        let text = Style::new().fg(theme::TEXT.c()).bg(bg.c());
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ac.c()).bg(bg.c()))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                " + new agent ",
                Style::new().fg(ac.c()).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(
                Line::from(Span::styled(
                    " ←→ agent · ↑↓ folder · tab complete · ctrl-e edit command · enter start · esc ",
                    Style::new().fg(theme::DIM.c()),
                ))
                .right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        let x0 = inner.x + 1;
        let right = inner.right().saturating_sub(1);
        let mut y = inner.y;

        // Agents to choose from.
        let mut chips = self.chips.borrow_mut();
        chips.clear();
        let mut x = x0;
        for (i, k) in self.kinds.iter().enumerate() {
            let label = format!(" {} ", k.label());
            let w = label.width() as u16;
            if x + w > right {
                break;
            }
            let style = if i == self.kind {
                Style::new()
                    .fg(theme::INK.c())
                    .bg(theme::agent(*k).c())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(theme::agent(*k).c()).bg(bg.c())
            };
            put(buf, x, y, &label, w, style);
            chips.push((Rect::new(x, y, w, 1), i));
            x += w + 1;
        }
        y += 2;

        // The command, and the folder being typed.
        let cursor = |field: Field| {
            let on = self.field == field && (t * 2.0) as i64 % 2 == 0;
            if on {
                Style::new().fg(theme::INK.c()).bg(ac.c())
            } else {
                text
            }
        };
        let label = |s: &str, field: Field| {
            let style = if self.field == field {
                Style::new()
                    .fg(ac.c())
                    .bg(bg.c())
                    .add_modifier(Modifier::BOLD)
            } else {
                dim
            };
            (format!("{s:<8}"), style)
        };
        let (l, s) = label("runs", Field::Command);
        let mut cx = put(buf, x0, y, &l, 8, s);
        let command = &self.commands[self.kind];
        cx = put(buf, cx, y, command, right.saturating_sub(cx), text);
        if self.field == Field::Command {
            put(buf, cx, y, " ", 1, cursor(Field::Command));
        }
        y += 1;
        let (l, s) = label("folder", Field::Folder);
        let mut cx = put(buf, x0, y, &l, 8, s);
        let shown = tail(&self.input, usize::from(right.saturating_sub(cx + 2)));
        cx = put(buf, cx, y, &shown, right.saturating_sub(cx), text);
        if self.field == Field::Folder {
            put(buf, cx, y, " ", 1, cursor(Field::Folder));
        }
        if self.input.is_empty() {
            let hint = if self.loading.is_some() {
                format!("{} reading recent folders…", board::spinner(t))
            } else {
                "type to filter, or a path like ~/code/".to_owned()
            };
            put(buf, cx + 2, y, &hint, right.saturating_sub(cx + 2), dim);
        }
        y += 2;

        // The folders.
        let mut rows = self.rows.borrow_mut();
        rows.clear();
        let list_h = usize::from(inner.bottom().saturating_sub(y));
        if self.entries.is_empty() {
            let msg = if self.loading.is_some() {
                "loading…"
            } else if self.input.trim().is_empty() {
                "no recent folders: type a path"
            } else {
                "no folder matches"
            };
            put(buf, x0 + 2, y, msg, right.saturating_sub(x0 + 2), dim);
        }
        let first = self.selected.saturating_sub(list_h.saturating_sub(1));
        let now = Utc::now();
        for (row, (i, e)) in self
            .entries
            .iter()
            .enumerate()
            .skip(first)
            .take(list_h)
            .enumerate()
        {
            let ry = y + row as u16;
            let selected = i == self.selected;
            let row_bg = if selected { theme::CARD } else { bg };
            let fill = Rect::new(inner.x, ry, inner.width, 1);
            buf.set_style(fill, Style::new().bg(row_bg.c()));
            rows.push((fill, i));
            let marker = if selected { "▸" } else { " " };
            put(
                buf,
                x0,
                ry,
                marker,
                1,
                Style::new().fg(ac.c()).bg(row_bg.c()),
            );

            // Right side: who worked there and when.
            let mut side: Vec<(String, Rgb)> = Vec::new();
            if let Some(f) = e.folder.map(|i| &self.folders[i]) {
                for k in f.agents.iter().take(3) {
                    side.push((k.label().to_owned(), theme::agent(*k)));
                }
                let when = if f.running {
                    "running".to_owned()
                } else {
                    f.last
                        .map(|t| util::fmt_duration(now - t))
                        .unwrap_or_default()
                };
                side.push((when, theme::DIM));
            }
            let side_w: u16 = side.iter().map(|(s, _)| s.width() as u16 + 1).sum();
            let mut sx = right.saturating_sub(side_w);
            for (s, c) in &side {
                sx = put(
                    buf,
                    sx,
                    ry,
                    s,
                    s.width() as u16,
                    Style::new().fg(c.c()).bg(row_bg.c()),
                ) + 1;
            }

            // The path, with the folder's own name stressed.
            let room = usize::from(right.saturating_sub(x0 + 2 + side_w + 1));
            let path = util::short_path(&e.path);
            let name = util::file_name(&e.path);
            let path = tail(&path, room);
            let (head, last) = match path.rfind('/') {
                Some(p) if path[p + 1..] == name => path.split_at(p + 1),
                _ => ("", path.as_str()),
            };
            let px = put(
                buf,
                x0 + 2,
                ry,
                head,
                head.width() as u16,
                Style::new().fg(theme::MUTED.c()).bg(row_bg.c()),
            );
            let style = Style::new()
                .fg(if selected { theme::WHITE } else { theme::TEXT }.c())
                .bg(row_bg.c())
                .add_modifier(Modifier::BOLD);
            put(buf, px, ry, last, last.width() as u16, style);
        }
    }
}

/// `~` and `~/…` to the home directory.
fn expand(s: &str) -> PathBuf {
    match s.strip_prefix('~') {
        Some(rest) => util::home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(s),
    }
}

fn subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// The end of `s` that fits in `room` columns, with `…` in front when cut.
fn tail(s: &str, room: usize) -> String {
    if s.width() <= room {
        return s.to_owned();
    }
    let mut out: String = s.to_owned();
    while out.width() + 1 > room && !out.is_empty() {
        out.remove(0);
    }
    format!("…{out}")
}
