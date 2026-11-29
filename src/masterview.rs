//! The master's popup, floating over the dashboard: type a request, watch it think, then see
//! its answer and the prompts it proposes, each to be sent or left out before anything goes.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthChar;

use crate::board::{self, put};
use crate::launch;
use crate::master::{Master, Plan, Step, Target};
use crate::model::{Agent, Status};
use crate::send;
use crate::{theme, util};

pub enum Outcome {
    Stay,
    Close,
    Send(Vec<Step>),
}

enum Stage {
    /// The request is being typed.
    Typing,
    /// The master is working on it, in the background.
    Thinking {
        since: Instant,
        rx: Receiver<Result<Plan, String>>,
    },
    /// Its answer, with the prompts it proposes and which of them go.
    Answer {
        plan: Plan,
        selected: usize,
        on: Vec<bool>,
    },
    Failed(String),
}

pub struct Popup {
    master: Master,
    /// The request, as typed, and the cursor in it (in characters).
    text: String,
    cursor: usize,
    /// What was asked last.
    asked: String,
    stage: Stage,
}

/// Prompt lines shown per proposal; the rest is cut.
const PROMPT_LINES: usize = 4;
/// Lines the request may take while it is typed.
const INPUT_LINES: usize = 6;

impl Popup {
    pub fn open(master: Master) -> Self {
        Popup {
            master,
            text: String::new(),
            cursor: 0,
            asked: String::new(),
            stage: Stage::Typing,
        }
    }

    pub fn paste(&mut self, text: &str) {
        if matches!(self.stage, Stage::Typing) {
            self.insert(text);
        }
    }

    /// Takes the master's answer when it comes.
    pub fn tick(&mut self) {
        let Stage::Thinking { rx, .. } = &self.stage else {
            return;
        };
        self.stage = match rx.try_recv() {
            Ok(Ok(plan)) => Stage::Answer {
                on: plan.steps.iter().map(|s| s.blocked.is_none()).collect(),
                selected: 0,
                plan,
            },
            Ok(Err(e)) => Stage::Failed(e),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Stage::Failed("the master stopped".into()),
        };
    }

    pub fn key(&mut self, key: KeyEvent, agents: &[Agent]) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.stage {
            Stage::Typing => match key.code {
                KeyCode::Esc => return Outcome::Close,
                KeyCode::Char('c') if ctrl => return Outcome::Close,
                KeyCode::Char('u') if ctrl => {
                    self.text.clear();
                    self.cursor = 0;
                }
                KeyCode::Enter if !self.text.trim().is_empty() => self.ask(agents),
                KeyCode::Backspace if self.cursor > 0 => {
                    self.cursor -= 1;
                    let at = self.byte_at(self.cursor);
                    self.text.remove(at);
                }
                KeyCode::Delete if self.cursor < self.text.chars().count() => {
                    let at = self.byte_at(self.cursor);
                    self.text.remove(at);
                }
                KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.chars().count()),
                KeyCode::Home => self.cursor = 0,
                KeyCode::End => self.cursor = self.text.chars().count(),
                KeyCode::Char(c) if !ctrl => self.insert(&c.to_string()),
                _ => {}
            },
            // Stop waiting, and edit the request again; a late answer is dropped.
            Stage::Thinking { .. } => {
                if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
                    self.stage = Stage::Typing;
                }
            }
            Stage::Failed(_) => match key.code {
                KeyCode::Enter => self.stage = Stage::Typing,
                KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
                _ => {}
            },
            Stage::Answer { plan, selected, on } => {
                let n = plan.steps.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
                    KeyCode::Down | KeyCode::Char('j') if n > 0 => *selected = (*selected + 1) % n,
                    KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                        *selected = (*selected + n - 1) % n
                    }
                    KeyCode::Char(' ') if n > 0 && plan.steps[*selected].blocked.is_none() => {
                        on[*selected] = !on[*selected];
                    }
                    // Ask something else.
                    KeyCode::Tab => {
                        self.text.clear();
                        self.cursor = 0;
                        self.stage = Stage::Typing;
                    }
                    KeyCode::Enter => {
                        let chosen: Vec<Step> = plan
                            .steps
                            .iter()
                            .zip(on.iter())
                            .filter(|(_, on)| **on)
                            .map(|(s, _)| s.clone())
                            .collect();
                        return match chosen.is_empty() {
                            true => Outcome::Close,
                            false => Outcome::Send(chosen),
                        };
                    }
                    _ => {}
                }
            }
        }
        Outcome::Stay
    }

    /// Hands the request to the master, which answers in the background.
    fn ask(&mut self, agents: &[Agent]) {
        let request = self.text.trim().to_owned();
        let master = self.master.clone();
        let agents = agents.to_vec();
        let (tx, rx) = mpsc::channel();
        let question = request.clone();
        thread::spawn(move || {
            let folders = launch::folders(&agents);
            let plan = master
                .ask(&question, &agents, &folders)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(plan);
        });
        self.asked = request;
        self.stage = Stage::Thinking {
            since: Instant::now(),
            rx,
        };
    }

    fn insert(&mut self, s: &str) {
        let at = self.byte_at(self.cursor);
        let clean: String = s
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        self.text.insert_str(at, &clean);
        self.cursor += clean.chars().count();
    }

    fn byte_at(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    pub fn draw(&self, buf: &mut Buffer, screen: Rect, agents: &[Agent], t: f64) {
        let width = screen.width.saturating_sub(6).min(104);
        if width < 40 || screen.height < 10 {
            return;
        }
        let room = usize::from(width.saturating_sub(6));
        let bg = theme::CARD_SELECTED;
        let accent = theme::GRADIENT[0];
        let text = Style::new().fg(theme::TEXT.c()).bg(bg.c());
        let dim = Style::new().fg(theme::DIM.c()).bg(bg.c());
        let muted = Style::new().fg(theme::MUTED.c()).bg(bg.c());
        let bad = Style::new()
            .fg(theme::status(Status::Failed).c())
            .bg(bg.c());
        let mark = Style::new()
            .fg(accent.c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);

        // What to show, line by line; the span of lines to keep in view; where a cursor goes.
        let mut lines: Vec<Vec<(String, Style)>> = vec![Vec::new()];
        let mut focus = (0, 0);
        let mut cursor = None;
        let asked = |lines: &mut Vec<Vec<(String, Style)>>| {
            for (i, l) in util::wrap(&self.asked, room.saturating_sub(5))
                .into_iter()
                .enumerate()
            {
                let label = if i == 0 { "you  " } else { "     " };
                lines.push(vec![
                    (label.into(), dim),
                    (l, text.add_modifier(Modifier::BOLD)),
                ]);
            }
            lines.push(Vec::new());
        };
        let hint = match &self.stage {
            Stage::Typing => {
                let free = agents
                    .iter()
                    .filter(|a| send::refusal(a.status).is_none())
                    .count();
                lines.push(vec![(
                    format!(
                        "Ask about the agents, or give work to hand out. It sees {} agents, {free} free.",
                        agents.len()
                    ),
                    dim,
                )]);
                lines.push(Vec::new());
                let (rows, (row, col)) = input(&self.text, self.cursor, room.saturating_sub(3));
                let first = (rows.len().saturating_sub(INPUT_LINES)).min(row);
                for (i, r) in rows.iter().enumerate().skip(first).take(INPUT_LINES) {
                    let lead = if i == 0 { " › " } else { "   " };
                    if i == row {
                        cursor = Some((lines.len(), 3 + col));
                    }
                    lines.push(vec![(lead.into(), mark), (r.clone(), text)]);
                }
                focus = (lines.len(), lines.len());
                " enter ask · esc close · ctrl-u clear "
            }
            Stage::Thinking { since, .. } => {
                asked(&mut lines);
                lines.push(vec![(
                    format!(
                        "{} thinking · {}s",
                        board::spinner(t),
                        since.elapsed().as_secs()
                    ),
                    mark,
                )]);
                " esc stop waiting "
            }
            Stage::Failed(e) => {
                asked(&mut lines);
                for l in util::wrap(&format!("✕ {e}"), room) {
                    lines.push(vec![(l, bad)]);
                }
                " enter try again · esc close "
            }
            Stage::Answer { plan, selected, on } => {
                asked(&mut lines);
                for l in util::wrap(&plan.answer, room) {
                    lines.push(vec![(l, text)]);
                }
                if !plan.steps.is_empty() {
                    lines.push(Vec::new());
                }
                for (i, step) in plan.steps.iter().enumerate() {
                    let start = lines.len();
                    let chosen = i == *selected;
                    let check = if step.blocked.is_some() {
                        "[-]"
                    } else if on[i] {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    let kind = match &step.to {
                        Target::Agent { agent, .. } | Target::New { agent, .. } => *agent,
                    };
                    let who = Style::new()
                        .fg(theme::agent(kind).c())
                        .bg(bg.c())
                        .add_modifier(Modifier::BOLD);
                    lines.push(vec![
                        (if chosen { "❯ " } else { "  " }.into(), who),
                        (format!("{check} → "), if chosen { text } else { muted }),
                        (step.to.describe(), who),
                    ]);
                    let prompt = util::wrap(&step.prompt, room.saturating_sub(8));
                    let cut = prompt.len() > PROMPT_LINES;
                    for (j, l) in prompt.into_iter().take(PROMPT_LINES).enumerate() {
                        let l = if cut && j == PROMPT_LINES - 1 {
                            format!("{l} …")
                        } else {
                            l
                        };
                        lines.push(vec![("        ".into(), muted), (l, muted)]);
                    }
                    if let Some(why) = &step.blocked {
                        lines.push(vec![
                            ("        ".into(), bad),
                            (format!("✕ can't send now: {why}"), bad),
                        ]);
                    }
                    if chosen {
                        focus = (start, lines.len());
                    }
                }
                if plan.steps.is_empty() {
                    " tab ask again · enter or esc close "
                } else {
                    " ↑↓ choose · space on/off · enter send · tab ask again · esc close "
                }
            }
        };
        lines.push(Vec::new());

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
            .border_style(Style::new().fg(accent.c()).bg(bg.c()))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                format!(" ◆ master · {} ", self.master.describe()),
                mark,
            ))
            .title_bottom(
                Line::from(Span::styled(hint, Style::new().fg(theme::DIM.c()))).right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        // Scroll so what matters (the input, the chosen proposal) shows in full.
        let rows = usize::from(inner.height);
        let first = focus.1.saturating_sub(rows).min(focus.0);
        let x0 = inner.x + 2;
        let right = inner.right().saturating_sub(1);
        for (row, parts) in lines.iter().skip(first).take(rows).enumerate() {
            let y = inner.y + row as u16;
            let mut x = x0;
            for (s, style) in parts {
                x = put(buf, x, y, s, right.saturating_sub(x), *style);
            }
        }
        // A blinking block where typing goes.
        if let Some((line, col)) = cursor
            && line >= first
            && (t * 2.0) as i64 % 2 == 0
        {
            let x = x0 + col as u16;
            let y = inner.y + (line - first) as u16;
            if x < right && y < inner.bottom() {
                buf[(x, y)].set_style(Style::new().fg(theme::INK.c()).bg(accent.c()));
            }
        }
    }
}

/// The request cut into lines of `width` columns, and the cursor's line and column.
fn input(text: &str, cursor: usize, width: usize) -> (Vec<String>, (usize, usize)) {
    let width = width.max(1);
    let mut rows = vec![String::new()];
    let mut used = 0;
    let mut at = None;
    for (i, c) in text.chars().enumerate() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            rows.push(String::new());
            used = 0;
        }
        if i == cursor {
            at = Some((rows.len() - 1, used));
        }
        if let Some(r) = rows.last_mut() {
            r.push(c);
        }
        used += w;
    }
    let at = at.unwrap_or_else(|| {
        // After the last character.
        if used >= width {
            rows.push(String::new());
            used = 0;
        }
        (rows.len() - 1, used)
    });
    (rows, at)
}
