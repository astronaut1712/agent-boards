//! The web view from the dashboard: `w` serves the page in the background, as
//! `agent-boards serve` does, and shows a QR code to open it with from a phone. With a
//! password set, the page can also send prompts, answer prompts, name agents, ask the master
//! and show terminals, and `t` opens a Cloudflare tunnel to reach it from anywhere.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, put};
use crate::collector::Snapshot;
use crate::model::Status;
use crate::{theme, util, web};

/// The port it tries first, as `agent-boards serve` does; the next ones when it's taken.
const PORT: u16 = 8787;

pub enum Outcome {
    Stay,
    /// Put the panel away; the page is still served.
    Hide,
    /// Stop serving.
    Stop,
    /// Something to say in the footer, and whether it went wrong.
    Say(String, bool),
    /// Show the keys.
    Help,
}

/// A tunnel being opened in the background: since when, whether it is your own, and what it
/// comes to.
struct Opening {
    since: Instant,
    fixed: bool,
    done: Receiver<Result<web::Tunnel, String>>,
}

pub struct Web {
    server: web::Server,
    /// The panel with the QR code is up.
    pub shown: bool,
    opening: Option<Opening>,
    error: Option<String>,
}

impl Web {
    /// Serves the page on the local network, with what the dashboard shows now.
    pub fn start(snapshot: Option<&Snapshot>) -> Result<Web> {
        let password = web::has_password();
        let server = web::start(web::Start {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: PORT,
            exact: false,
            // Without a password the token in the link is all that keeps others out: the page
            // only reads then, and shows no terminals.
            screen: password,
            send: password,
            quiet: true,
            feed: web::Feed::Publish,
        })?;
        if let Some(s) = snapshot {
            server.publish(s);
        }
        Ok(Web {
            server,
            shown: true,
            opening: None,
            error: None,
        })
    }

    pub fn publish(&self, snapshot: &Snapshot) {
        self.server.publish(snapshot);
    }

    /// What the header says: served, and through a tunnel.
    pub fn label(&self) -> &'static str {
        if self.server.has_tunnel() {
            "◉ web + tunnel"
        } else {
            "◉ web"
        }
    }

    /// Takes a tunnel that opened, and gives what the server logged, for the footer.
    pub fn tick(&mut self) -> Vec<(String, bool)> {
        let mut said: Vec<(String, bool)> = self
            .server
            .notes()
            .into_iter()
            .map(|n| {
                let bad =
                    n.contains("wrong password") || n.contains("refused") || n.contains("stopped");
                (n, bad)
            })
            .collect();
        if let Some(opening) = &self.opening {
            match opening.done.try_recv() {
                Ok(Ok(tunnel)) => {
                    self.opening = None;
                    self.server.set_tunnel(Some(tunnel));
                    let link = self.server.public().unwrap_or_default();
                    said.push((
                        format!("the page is reachable from anywhere at {link}"),
                        false,
                    ));
                }
                Ok(Err(e)) => {
                    self.opening = None;
                    said.push((format!("no tunnel: {e}"), true));
                    self.error = Some(e);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.opening = None;
                    self.error = Some("the tunnel stopped opening".into());
                }
            }
        }
        said
    }

    /// The link to show: through the tunnel when there is one.
    fn link(&self) -> String {
        self.server
            .public()
            .unwrap_or_else(|| self.server.local().to_owned())
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('w') | KeyCode::Char('q') => Outcome::Hide,
            KeyCode::Char('c') if ctrl => Outcome::Hide,
            KeyCode::Char('x') => Outcome::Stop,
            KeyCode::Char('?') => Outcome::Help,
            KeyCode::Char('t') => self.toggle_tunnel(),
            KeyCode::Char('o') => match util::open_url(self.server.local()) {
                Ok(()) => Outcome::Say("opened the page in the browser".into(), false),
                Err(e) => Outcome::Say(format!("{e:#}"), true),
            },
            KeyCode::Char('c') | KeyCode::Char('y') => {
                let link = self.link();
                match util::copy(&link) {
                    Ok(whose) => Outcome::Say(format!("copied the link to {whose}"), false),
                    Err(e) => Outcome::Say(format!("could not copy: {e:#}"), true),
                }
            }
            _ => Outcome::Stay,
        }
    }

    fn toggle_tunnel(&mut self) -> Outcome {
        if self.opening.is_some() {
            return Outcome::Say("the tunnel is still opening".into(), false);
        }
        if self.server.has_tunnel() {
            self.server.set_tunnel(None);
            return Outcome::Say(
                "closed the tunnel: the page is on this network only".into(),
                false,
            );
        }
        self.error = None;
        let open = match self.server.tunnel_opener() {
            Ok(open) => open,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                return Outcome::Say(format!("{e:#}"), true);
            }
        };
        let fixed = web::fixed_tunnel().is_some();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(open().map_err(|e| format!("{e:#}")));
        });
        self.opening = Some(Opening {
            since: Instant::now(),
            fixed,
            done: rx,
        });
        Outcome::Stay
    }

    pub fn draw(&self, buf: &mut Buffer, screen: Rect, t: f64) {
        let bg = theme::CARD_SELECTED;
        let accent = theme::accents()[0];
        let text = Style::new().fg(theme::TEXT.c()).bg(bg.c());
        let dim = Style::new().fg(theme::DIM.c()).bg(bg.c());
        let muted = Style::new().fg(theme::MUTED.c()).bg(bg.c());
        let ok = Style::new()
            .fg(theme::status(Status::Working).c())
            .bg(bg.c());
        let bad = Style::new()
            .fg(theme::status(Status::Failed).c())
            .bg(bg.c());
        let mark = Style::new()
            .fg(accent.c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);

        let link = self.link();
        let public = self.server.public();
        let mut lines: Vec<Vec<(String, Style)>> = Vec::new();
        match &public {
            Some(p) => {
                lines.push(vec![(p.clone(), text.add_modifier(Modifier::BOLD))]);
                lines.push(vec![(
                    format!("from anywhere · on this network: {}", self.server.local()),
                    dim,
                )]);
            }
            None => {
                lines.push(vec![(link.clone(), text.add_modifier(Modifier::BOLD))]);
                lines.push(vec![(
                    "Scan it with a phone on the same network.".into(),
                    dim,
                )]);
            }
        }
        lines.push(Vec::new());
        let yes = |s: &str| vec![("✓ ".to_owned(), ok), (s.to_owned(), text)];
        if self.server.password() {
            lines.push(yes("Sign in with your password."));
        } else {
            lines.push(vec![
                ("! ".into(), mark),
                (
                    "The token in the link is all that keeps others out.".into(),
                    text,
                ),
            ]);
        }
        if self.server.send() {
            let master = match self.server.master() {
                Some(m) => format!(", ask the master ({m})"),
                None => String::new(),
            };
            lines.push(yes(&format!(
                "Send prompts, answer prompts, name agents{master}."
            )));
        } else {
            lines.push(vec![
                ("· ".into(), dim),
                (
                    "Read-only. To send and answer from it, and for the tunnel,".into(),
                    muted,
                ),
            ]);
            lines.push(vec![
                ("  ".into(), dim),
                (
                    "set a password: `agent-boards serve password`.".into(),
                    muted,
                ),
            ]);
        }
        if self.server.screen() {
            lines.push(yes("Terminals shown, credential-looking values masked."));
        }
        lines.push(Vec::new());
        match (&self.opening, &public) {
            (Some(opening), _) => lines.push(vec![(
                format!(
                    "{} opening {} · {}s{}",
                    board::spinner(t),
                    if opening.fixed {
                        "your Cloudflare tunnel"
                    } else {
                        "a Cloudflare tunnel"
                    },
                    opening.since.elapsed().as_secs(),
                    if opening.fixed { "" } else { " (about 15)" }
                ),
                mark,
            )]),
            (None, Some(_)) => lines.push(vec![
                ("tunnel ".into(), dim),
                ("on".into(), ok.add_modifier(Modifier::BOLD)),
                (
                    " · Cloudflare carries the traffic · t closes it".into(),
                    dim,
                ),
            ]),
            (None, None) if self.server.password() => lines.push(vec![
                ("tunnel ".into(), dim),
                ("off".into(), muted.add_modifier(Modifier::BOLD)),
                (" · t opens one, to reach it from anywhere".into(), dim),
            ]),
            (None, None) => {}
        }
        if let Some(e) = &self.error {
            lines.push(vec![(format!("✕ {}", util::one_line(e, 200)), bad)]);
        }

        // The QR code on top, when the screen has room for it and the text under it.
        let qr = web::qr_rows(&link).unwrap_or_default();
        let qr_w = qr.first().map_or(0, |r| r.width()) as u16;
        let wide = |lines: &[Vec<(String, Style)>]| {
            lines
                .iter()
                .map(|l| l.iter().map(|(s, _)| s.width()).sum::<usize>())
                .max()
                .unwrap_or(0) as u16
        };
        let fits = |w: u16, h: u16| w + 4 <= screen.width && h + 2 <= screen.height;
        let with_qr = !qr.is_empty()
            && fits(
                qr_w.max(wide(&lines)) + 4,
                qr.len() as u16 + 1 + lines.len() as u16,
            );
        if !with_qr && !qr.is_empty() {
            lines.insert(0, vec![("(a larger window shows the QR code)".into(), dim)]);
        }
        let (text_w, text_h) = (wide(&lines), lines.len() as u16);
        let width = (if with_qr { qr_w.max(text_w) } else { text_w } + 6)
            .min(screen.width.saturating_sub(2));
        let height = if with_qr {
            qr.len() as u16 + 1 + text_h + 2
        } else {
            text_h + 3
        }
        .min(screen.height);
        if width < 24 || height < 6 {
            return;
        }
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + screen.height.saturating_sub(height) / 2,
            width,
            height,
        );
        let hint = if self.server.password() {
            " t tunnel · c copy link · o open here · x stop · ? help · esc hide "
        } else {
            " c copy link · o open here · x stop · ? help · esc hide "
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(accent.c()).bg(bg.c()))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(" ◉ web view ", mark))
            .title_bottom(
                Line::from(Span::styled(hint, Style::new().fg(theme::DIM.c()))).right_aligned(),
            );
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        let mut y = inner.y;
        if with_qr {
            // Black on white whatever the theme: that's what a camera reads.
            let code = Style::new()
                .fg(Color::Rgb(0, 0, 0))
                .bg(Color::Rgb(255, 255, 255));
            let x = inner.x + inner.width.saturating_sub(qr_w) / 2;
            for row in &qr {
                put(buf, x, y, row, qr_w, code);
                y += 1;
            }
        }
        y += u16::from(with_qr);
        let x0 = inner.x + 2;
        let right = inner.right().saturating_sub(1);
        for parts in &lines {
            if y >= inner.bottom() {
                break;
            }
            let mut x = x0;
            for (s, style) in parts {
                x = put(buf, x, y, s, right.saturating_sub(x), *style);
            }
            y += 1;
        }
    }
}
