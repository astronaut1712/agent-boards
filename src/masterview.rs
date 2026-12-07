//! The master's chat, floating over the dashboard: ask about the agents or give work to hand
//! out, then follow up on its answers. The prompts it proposes in its last answer can each be
//! sent or left out before anything goes. Closing only hides the chat: it carries on where it
//! was, after a restart and in the web view too, until a new chat starts.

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
use crate::master::{self, Chat, Delivered, Master, Plan, Step, Target, Turn};
use crate::model::{Agent, Status};
use crate::send;
use crate::{theme, util};

pub enum Outcome {
    Stay,
    Hide,
    Send(Vec<Step>),
}

enum Stage {
    /// Waiting for a request.
    Ready,
    /// The master is working on one, in the background, for the chat `chat`.
    Thinking {
        since: Instant,
        rx: Receiver<Result<Plan, String>>,
        request: String,
        chat: u64,
    },
}

/// The prompts of the last answer, while they can be sent, and which of them go.
struct Choice {
    turn: u64,
    plan: Plan,
    selected: usize,
    on: Vec<bool>,
    /// The places of those on their way, while the dashboard sends them.
    sending: Vec<usize>,
}

pub struct Popup {
    master: Master,
    chat: Chat,
    choice: Option<Choice>,
    /// The request, as typed, and the cursor in it (in characters).
    text: String,
    cursor: usize,
    stage: Stage,
    /// What went wrong last: an answer that didn't come, a chat that couldn't be saved.
    note: Option<String>,
    /// Lines scrolled back from the end of the chat.
    back: usize,
    pub shown: bool,
}

/// Prompt lines shown per proposal; the rest is cut.
const PROMPT_LINES: usize = 4;
/// Lines the request may take while it is typed.
const INPUT_LINES: usize = 4;
/// Lines `PgUp` and `PgDn` scroll by.
const PAGE: usize = 10;
const NOTHING_TO_SEND: &str = "nothing to send: no proposed prompt is chosen, or none can go now";

impl Popup {
    pub fn open(master: Master) -> Self {
        Popup {
            master,
            chat: Chat::load(),
            choice: None,
            text: String::new(),
            cursor: 0,
            stage: Stage::Ready,
            note: None,
            back: 0,
            shown: true,
        }
    }

    /// Shows it again, with the chat as saved: the web view may have carried it on.
    pub fn show(&mut self) {
        self.shown = true;
        if matches!(self.stage, Stage::Ready) {
            self.reload();
        }
        self.back = 0;
    }

    fn reload(&mut self) {
        if let Some(chat) = Chat::read() {
            self.chat = chat;
        }
        // Its proposals go only while their turn is the chat's last.
        let last = self.chat.turns.last().map(|t| t.id);
        if self.choice.as_ref().is_some_and(|c| Some(c.turn) != last) {
            self.choice = None;
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.insert(text);
    }

    pub fn scroll(&mut self, up: isize) {
        self.back = self.back.saturating_add_signed(up);
    }

    /// Takes the master's answer when it comes: says whether it answered, once it has, or
    /// couldn't.
    pub fn tick(&mut self) -> Option<bool> {
        let Stage::Thinking { rx, .. } = &self.stage else {
            return None;
        };
        let got = match rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("the master stopped".into()),
        };
        let Stage::Thinking { request, chat, .. } =
            std::mem::replace(&mut self.stage, Stage::Ready)
        else {
            return None;
        };
        self.back = 0;
        match got {
            Ok(plan) => {
                self.answered(&request, chat, plan);
                Some(true)
            }
            Err(e) => {
                self.note = Some(e);
                // What was asked comes back, to try again, unless more was typed meanwhile.
                if self.text.trim().is_empty() {
                    self.set_text(&request);
                }
                Some(false)
            }
        }
    }

    fn answered(&mut self, request: &str, chat: u64, plan: Plan) {
        let turn = match Chat::record(chat, request, &plan) {
            Ok((Some(turn), saved)) => {
                self.chat = saved;
                turn
            }
            Ok((None, saved)) => {
                self.chat = saved;
                self.note = Some("a new chat started meanwhile: that answer was left out".into());
                return;
            }
            Err(e) => {
                // Kept here at least.
                self.note = Some(format!("couldn't save the chat: {e:#}"));
                self.chat.push(request, &plan)
            }
        };
        self.choice = (!plan.steps.is_empty()).then(|| Choice {
            turn,
            on: plan.steps.iter().map(|s| s.blocked.is_none()).collect(),
            selected: 0,
            sending: Vec::new(),
            plan,
        });
    }

    /// What became of the prompts that went, in the order they were handed over.
    pub fn delivered(&mut self, results: Vec<(bool, String)>) {
        let Some(c) = self.choice.take() else { return };
        let done: Vec<(usize, Delivered)> = c
            .sending
            .iter()
            .zip(results)
            .map(|(&i, (ok, text))| (i, Delivered { ok, text }))
            .collect();
        match Chat::delivered(c.turn, &done) {
            Ok(saved) => self.chat = saved,
            Err(e) => {
                self.chat.mark(c.turn, &done);
                self.note = Some(format!("couldn't save the chat: {e:#}"));
            }
        }
        self.back = 0;
    }

    pub fn key(&mut self, key: KeyEvent, agents: &[Agent]) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let thinking = matches!(self.stage, Stage::Thinking { .. });
        match key.code {
            KeyCode::Esc => return Outcome::Hide,
            KeyCode::Char('c') if ctrl => {
                let Stage::Thinking { request, .. } =
                    std::mem::replace(&mut self.stage, Stage::Ready)
                else {
                    return Outcome::Hide;
                };
                // Stop waiting: a late answer is dropped, and the request comes back to edit.
                if self.text.trim().is_empty() {
                    self.set_text(&request);
                }
            }
            KeyCode::Char('n') if ctrl && !thinking => match Chat::start() {
                Ok(chat) => {
                    self.chat = chat;
                    self.choice = None;
                    self.note = None;
                    self.back = 0;
                }
                Err(e) => self.note = Some(format!("couldn't start a new chat: {e:#}")),
            },
            KeyCode::Char('u') if ctrl => self.set_text(""),
            KeyCode::PageUp => self.back += PAGE,
            KeyCode::PageDown => self.back = self.back.saturating_sub(PAGE),
            KeyCode::Up | KeyCode::Down => {
                let up = key.code == KeyCode::Up;
                match &mut self.choice {
                    Some(c) if !thinking => {
                        let n = c.plan.steps.len();
                        c.selected = if up {
                            (c.selected + n - 1) % n
                        } else {
                            (c.selected + 1) % n
                        };
                        self.back = 0;
                    }
                    _ => self.scroll(if up { 1 } else { -1 }),
                }
            }
            KeyCode::Enter if thinking => {}
            // A plain yes ("ok", "gửi đi") to the prompts proposed last sends them, as a
            // reply would be expected to.
            KeyCode::Enter if self.choice.is_some() && master::confirms(&self.text) => {
                match self.send_chosen() {
                    Some(send) => {
                        self.set_text("");
                        return send;
                    }
                    None => self.note = Some(NOTHING_TO_SEND.into()),
                }
            }
            KeyCode::Enter if !self.text.trim().is_empty() => self.ask(agents),
            KeyCode::Enter => {
                if let Some(send) = self.send_chosen() {
                    return send;
                }
            }
            // With nothing typed, space leaves a proposal out or takes it back.
            KeyCode::Char(' ') if self.text.is_empty() && self.choice.is_some() && !thinking => {
                if let Some(c) = &mut self.choice
                    && c.plan.steps[c.selected].blocked.is_none()
                {
                    c.on[c.selected] = !c.on[c.selected];
                }
            }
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
        }
        Outcome::Stay
    }

    /// The chosen prompts of the last answer, to send, when any of them can go now.
    fn send_chosen(&mut self) -> Option<Outcome> {
        let c = self.choice.as_mut()?;
        let chosen: Vec<usize> = (0..c.plan.steps.len())
            .filter(|&i| c.on[i] && c.plan.steps[i].blocked.is_none())
            .collect();
        if chosen.is_empty() {
            return None;
        }
        let steps = chosen.iter().map(|&i| c.plan.steps[i].clone()).collect();
        c.sending = chosen;
        Some(Outcome::Send(steps))
    }

    /// Hands the request to the master, with the chat so far, to answer in the background.
    fn ask(&mut self, agents: &[Agent]) {
        // The chat as saved: the web view may have carried it on.
        self.reload();
        let request = self.text.trim().to_owned();
        let master = self.master.clone();
        let agents = agents.to_vec();
        let history: Vec<Turn> = self.chat.turns.clone();
        let (tx, rx) = mpsc::channel();
        let question = request.clone();
        thread::spawn(move || {
            let folders = launch::folders(&agents);
            let plan = master
                .ask(&question, &history, &agents, &folders)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(plan);
        });
        // What was proposed before and not sent stays in the chat, not sent.
        self.choice = None;
        self.note = None;
        self.back = 0;
        self.set_text("");
        self.stage = Stage::Thinking {
            since: Instant::now(),
            rx,
            request,
            chat: self.chat.id,
        };
    }

    fn set_text(&mut self, text: &str) {
        self.text = text.to_owned();
        self.cursor = self.text.chars().count();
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
        if width < 40 || screen.height < 12 {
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
        let good = Style::new()
            .fg(theme::status(Status::Working).c())
            .bg(bg.c());
        let mark = Style::new()
            .fg(accent.c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);

        // The chat, line by line, and the lines of the chosen proposal, to keep in view.
        let mut lines: Vec<Vec<(String, Style)>> = Vec::new();
        let mut focus = None;
        let you = |lines: &mut Vec<Vec<(String, Style)>>, request: &str| {
            for (i, l) in util::wrap(request, room.saturating_sub(5))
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
        let free = agents
            .iter()
            .filter(|a| send::refusal(a.status).is_none())
            .count();
        if self.chat.turns.is_empty() && matches!(self.stage, Stage::Ready) {
            for l in util::wrap(
                "Ask about the agents, or give work to hand out, then follow up on what it says. \
                 The chat carries on until ctrl-n starts a new one.",
                room,
            ) {
                lines.push(vec![(l, dim)]);
            }
        }
        for (n, turn) in self.chat.turns.iter().enumerate() {
            if n > 0 {
                lines.push(vec![("─".repeat(room.min(24)), dim)]);
                lines.push(Vec::new());
            }
            you(&mut lines, &turn.request);
            for l in util::wrap(&turn.answer, room) {
                lines.push(vec![(l, text)]);
            }
            let choice = self.choice.as_ref().filter(|c| c.turn == turn.id);
            if !turn.proposed.is_empty() {
                lines.push(Vec::new());
            }
            match choice {
                // The last answer's proposals, to choose from.
                Some(c) => {
                    for (i, step) in c.plan.steps.iter().enumerate() {
                        let start = lines.len();
                        let chosen = i == c.selected;
                        let check = if step.blocked.is_some() {
                            "[-]"
                        } else if c.on[i] {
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
                        prompt_lines(&mut lines, &step.prompt, room, muted);
                        if let Some(why) = &step.blocked {
                            lines.push(vec![
                                ("        ".into(), bad),
                                (format!("✕ can't send now: {why}"), bad),
                            ]);
                        }
                        if chosen {
                            focus = Some((start, lines.len()));
                        }
                    }
                    let going = (0..c.plan.steps.len())
                        .filter(|&i| c.on[i] && c.plan.steps[i].blocked.is_none())
                        .count();
                    if going > 0 {
                        let what = if going == 1 { "it" } else { "them" };
                        lines.push(Vec::new());
                        lines.push(vec![(
                            format!(
                                "enter, or a reply like “ok”, sends {what} · anything else asks on"
                            ),
                            mark,
                        )]);
                    }
                }
                // Earlier ones: what they were, and what became of them.
                None => {
                    for p in &turn.proposed {
                        let (sign, style, said) = match &p.sent {
                            Some(d) if d.ok => ("✓", good, None),
                            Some(d) => ("✕", bad, Some(d.text.as_str())),
                            None => ("·", dim, Some("not sent")),
                        };
                        lines.push(vec![
                            (format!("  {sign} → "), style),
                            (p.to.clone(), muted.add_modifier(Modifier::BOLD)),
                        ]);
                        prompt_lines(&mut lines, &p.prompt, room, dim);
                        if let Some(said) = said {
                            for l in util::wrap(said, room.saturating_sub(8)) {
                                lines.push(vec![("        ".into(), style), (l, style)]);
                            }
                        }
                    }
                }
            }
            lines.push(Vec::new());
        }
        if let Stage::Thinking { since, request, .. } = &self.stage {
            if !self.chat.turns.is_empty() {
                lines.push(vec![("─".repeat(room.min(24)), dim)]);
                lines.push(Vec::new());
            }
            you(&mut lines, request);
            lines.push(vec![(
                format!(
                    "{} thinking · {}s",
                    board::spinner(t),
                    since.elapsed().as_secs()
                ),
                mark,
            )]);
            lines.push(Vec::new());
        }
        if let Some(e) = &self.note {
            for l in util::wrap(&format!("✕ {e}"), room) {
                lines.push(vec![(l, bad)]);
            }
            lines.push(Vec::new());
        }

        // The request being typed, at the bottom.
        let (rows, (row, col)) = input(&self.text, self.cursor, room.saturating_sub(3));
        let first_row = (rows.len().saturating_sub(INPUT_LINES)).min(row);
        let shown_rows: Vec<&String> = rows.iter().skip(first_row).take(INPUT_LINES).collect();
        // The keys, or the short form of them when they don't fit along the border.
        let yes = self.choice.is_some() && master::confirms(&self.text);
        let hints: [&str; 2] = if matches!(self.stage, Stage::Thinking { .. }) {
            [
                " type the next one · ctrl-c stop waiting · esc hide ",
                " ctrl-c stop waiting · esc hide ",
            ]
        } else if yes {
            [
                " enter sends the chosen prompts · ctrl-u clear · esc hide ",
                " enter send · esc hide ",
            ]
        } else if self.choice.is_some() && self.text.is_empty() {
            [
                " ↑↓ choose · space on/off · enter send · type to follow up · ctrl-n new chat · esc hide ",
                " ↑↓ choose · space on/off · enter send · esc hide ",
            ]
        } else {
            [
                " enter ask · pgup pgdn scroll · ctrl-n new chat · esc hide ",
                " enter ask · ctrl-n new chat · esc hide ",
            ]
        };
        let hint = if hints[0].chars().count() + 2 <= usize::from(width) {
            hints[0]
        } else {
            hints[1]
        };

        // As tall as it needs, above the middle of the screen.
        let input_h = shown_rows.len().max(1);
        let want = lines.len() + 1 + input_h;
        let height = (want as u16 + 2).min(screen.height.saturating_sub(2));
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height.saturating_sub(height)) / 3,
            width,
            height,
        );
        let n = agents.len();
        let sees = format!(" {n} agent{} · {free} free ", if n == 1 { "" } else { "s" });
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(accent.c()).bg(bg.c()))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                format!(" ◆ master · {} ", self.master.describe()),
                mark,
            ))
            .title_top(Line::from(Span::styled(sees, dim)).right_aligned())
            .title_bottom(
                Line::from(Span::styled(hint, Style::new().fg(theme::DIM.c()))).right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);

        // The chat scrolls above the input: to its end, unless scrolled back, with the
        // chosen proposal kept in view.
        let x0 = inner.x + 2;
        let right = inner.right().saturating_sub(1);
        let chat_rows = usize::from(inner.height).saturating_sub(input_h + 1);
        let len = lines.len();
        let back = self.back.min(len.saturating_sub(chat_rows));
        let mut first = len.saturating_sub(chat_rows + back);
        if back == 0
            && let Some((a, b)) = focus
        {
            if b > first + chat_rows {
                first = b.saturating_sub(chat_rows);
            }
            first = first.min(a);
        }
        for (row, parts) in lines.iter().skip(first).take(chat_rows).enumerate() {
            let y = inner.y + row as u16;
            let mut x = x0;
            for (s, style) in parts {
                x = put(buf, x, y, s, right.saturating_sub(x), *style);
            }
        }
        if chat_rows > 0 && first + chat_rows < len {
            let more = format!(" ↓ {} more ", len - first - chat_rows);
            let x = right.saturating_sub(more.chars().count() as u16);
            put(
                buf,
                x,
                inner.y + chat_rows as u16 - 1,
                &more,
                right - x,
                dim,
            );
        }
        // The input, under a rule.
        let rule_y = inner.y + chat_rows as u16;
        put(
            buf,
            x0,
            rule_y,
            &"╌".repeat(room),
            right.saturating_sub(x0),
            dim,
        );
        let iy = rule_y + 1;
        if self.text.is_empty() {
            let placeholder = if self.chat.turns.is_empty() {
                "ask about the agents, or give work to hand out"
            } else if self.choice.is_some() {
                "enter or “ok” sends the prompt above; anything else asks on"
            } else {
                "follow up, or ask something else"
            };
            put(buf, x0, iy, " › ", 3, mark);
            put(
                buf,
                x0 + 3,
                iy,
                placeholder,
                right.saturating_sub(x0 + 3),
                dim,
            );
        }
        for (i, r) in shown_rows.iter().enumerate() {
            if self.text.is_empty() {
                break;
            }
            let y = iy + i as u16;
            let lead = if first_row + i == 0 { " › " } else { "   " };
            let x = put(buf, x0, y, lead, 3, mark);
            put(buf, x, y, r, right.saturating_sub(x), text);
        }
        // A blinking block where typing goes.
        if (t * 2.0) as i64 % 2 == 0 {
            let x = x0 + 3 + col as u16;
            let y = iy + (row - first_row) as u16;
            if x < right && y < inner.bottom() {
                buf[(x, y)].set_style(Style::new().fg(theme::INK.c()).bg(accent.c()));
            }
        }
    }
}

/// A proposal's prompt, indented, cut after a few lines.
fn prompt_lines(lines: &mut Vec<Vec<(String, Style)>>, prompt: &str, room: usize, style: Style) {
    let rows = util::wrap(prompt, room.saturating_sub(8));
    let cut = rows.len() > PROMPT_LINES;
    for (j, l) in rows.into_iter().take(PROMPT_LINES).enumerate() {
        let l = if cut && j == PROMPT_LINES - 1 {
            format!("{l} …")
        } else {
            l
        };
        lines.push(vec![("        ".into(), style), (l, style)]);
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
