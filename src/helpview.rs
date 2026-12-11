//! Every key, and what the marks on screen mean: `h` (or `?`) opens it over the dashboard,
//! with the keys of the view it was opened from first.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::put;
use crate::guard::Level;
use crate::model::Status;
use crate::theme::{self, Rgb};
use crate::{guardview, util};

/// Where it was opened from: those keys come first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    Dashboard,
    Zoom,
    Web,
    Jira,
}

/// A line of the help: keys and what they do, or marks (in their colors) and what they mean.
enum Row {
    Key(&'static str, &'static str),
    Mark(Vec<(&'static str, Rgb)>, &'static str),
}

struct Section {
    title: &'static str,
    of: Option<Context>,
    rows: Vec<Row>,
}

fn sections(first: Context) -> Vec<Section> {
    use Row::{Key, Mark};
    let st = |s: Status| theme::status(s);
    let mut all = vec![
        Section {
            title: "Dashboard: every layout",
            of: Some(Context::Dashboard),
            rows: vec![
                Key("←↑↓→ h j k l", "select an agent (lanes: ←→ another lane)"),
                Key("↑ ↓ j k", "logs: back through its log, and on"),
                Key("pgup pgdn", "a page of agents"),
                Key("g G home end", "the first, the last"),
                Key("enter d", "details pane on or off"),
                Key("v tab", "the next layout, remembered"),
                Key("V shift-tab", "the layout before"),
                Key("1 … 7", "board lanes office graph timeline table logs"),
                Key("z space", "zoom into its terminal tab"),
                Key("o", "go to its tab, or to its session in VS Code"),
                Key("p", "type a prompt into it"),
                Key("e", "give it a name"),
                Key("m", "ask the master about all agents"),
                Key("!", "what the guard flagged"),
                Key("n", "start a new agent in a new tab"),
                Key("w", "web view, with its QR code"),
                Key("t", "Jira tickets"),
                Key("s", "sort"),
                Key("f", "only one kind of agent"),
                Key("a A", "the next mascots, or back"),
                Key("c C", "the next theme, or back"),
                Key("r", "read everything again now"),
                Key("?", "these keys"),
                Key("q esc", "quit"),
            ],
        },
        Section {
            title: "Zoomed tab: z",
            of: Some(Context::Zoom),
            rows: vec![
                Key("type", "a prompt for it; enter sends it"),
                Key("esc", "the prompt, the selection, then close"),
                Key("space", "close (nothing typed)"),
                Key("wheel ↑↓", "scroll back through the output"),
                Key("pgup pgdn home", "a page back, the top"),
                Key("end", "back to the live end"),
                Key("drag", "select text; letting go copies it"),
                Key("ctrl-y", "copy again, or what is in view"),
                Key("← →", "the other agents"),
                Key("enter ctrl-o", "go to the tab (nothing typed)"),
                Key("ctrl-e", "rename it"),
                Key("click", "open a link"),
                Key("? f1", "these keys"),
            ],
        },
        Section {
            title: "Web view: w",
            of: Some(Context::Web),
            rows: vec![
                Key("t", "tunnel on or off (needs a password)"),
                Key("c", "copy the link"),
                Key("o", "open the page here"),
                Key("x", "stop serving"),
                Key("esc w", "put the QR away; it is still served"),
            ],
        },
        Section {
            title: "Jira: t",
            of: Some(Context::Jira),
            rows: vec![
                Key("↑↓ j k", "a ticket"),
                Key("←→ h l", "who gets it"),
                Key("enter", "hand it over"),
                Key("f", "filters"),
                Key("a", "autopilot on or off"),
                Key("o", "open it in Jira"),
                Key("r", "fetch again"),
                Key("t esc", "back"),
            ],
        },
        Section {
            title: "Mouse",
            of: None,
            rows: vec![
                Key("click", "select an agent, open a link"),
                Key("wheel", "move the selection (logs: through its log)"),
                Key("wheel ←→", "as ← and →"),
                Key("shift-drag", "select text outside a zoomed tab"),
            ],
        },
        Section {
            title: "On screen",
            of: None,
            rows: vec![
                Mark(
                    vec![("◆ input", st(Status::Input))],
                    "needs you: a permission prompt, a question",
                ),
                Mark(
                    vec![("◔ waiting", st(Status::Waiting))],
                    "done, waits for your next prompt",
                ),
                Mark(
                    vec![("✕ failed", st(Status::Failed))],
                    "its last turn ended in an error",
                ),
                Mark(
                    vec![("● working", st(Status::Working))],
                    "thinking, or running a tool",
                ),
                Mark(vec![("○ idle", st(Status::Idle))], "done a while ago"),
                Mark(
                    vec![("◌ running", st(Status::Running))],
                    "a process with no session data",
                ),
                Mark(
                    vec![
                        ("▲", guardview::color(Level::Warn)),
                        (" ", theme::TEXT),
                        ("▲", guardview::color(Level::Alert)),
                    ],
                    "the guard flagged it: a warning, an alert",
                ),
                Mark(
                    vec![("$ ± ≡ ⌕ ◎ ↳", theme::TEXT)],
                    "the tool: shell, edit, read, search, web, agent",
                ),
                Mark(
                    vec![("∘ ◐ ✓", theme::MUTED)],
                    "a sub-agent thinking, at a tool, done",
                ),
                Mark(vec![("⌥ main", theme::BRANCH)], "its git branch"),
                Mark(
                    vec![("ctx ━━──", theme::MUTED)],
                    "how full its context window is",
                ),
                Mark(
                    vec![
                        ("▂▂", theme::FAINT.mix(theme::MUTED, 0.3)),
                        ("▄▄", st(Status::Working)),
                    ],
                    "timeline: since it started, and in its status",
                ),
                Mark(
                    vec![("◉ web", theme::accents()[0])],
                    "in the header: the web view is up",
                ),
            ],
        },
    ];
    // The keys of the view it was opened from go first.
    if let Some(i) = all.iter().position(|s| s.of == Some(first))
        && i > 0
    {
        let s = all.remove(i);
        all.insert(0, s);
    }
    all
}

pub struct Help {
    first: Context,
    /// How far down it is scrolled, in lines, and how far it can be, as last drawn.
    scroll: usize,
    most: usize,
}

impl Help {
    pub fn open(first: Context) -> Help {
        Help {
            first,
            scroll: 0,
            most: 0,
        }
    }

    /// Scrolls, or says to close (true).
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => return true,
            KeyCode::Char('c') if ctrl => return true,
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(10),
            KeyCode::PageUp => self.scroll_by(-10),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = self.most,
            _ => {}
        }
        false
    }

    pub fn scroll_by(&mut self, n: isize) {
        self.scroll = (self.scroll as isize + n).clamp(0, self.most as isize) as usize;
    }

    pub fn draw(&mut self, buf: &mut Buffer, screen: Rect) {
        let bg = theme::CARD_SELECTED;
        let accent = theme::accents()[0];
        let on = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
        let all = sections(self.first);

        // Each section is as wide as its widest keys and texts; the keys line up in it.
        let key_w = |s: &Section| {
            s.rows
                .iter()
                .map(|r| match r {
                    Row::Key(k, _) => k.width(),
                    Row::Mark(parts, _) => parts.iter().map(|(p, _)| p.width()).sum(),
                })
                .max()
                .unwrap_or(0)
        };
        let wide = |s: &Section| {
            let text = s
                .rows
                .iter()
                .map(|r| match r {
                    Row::Key(_, t) | Row::Mark(_, t) => t.width(),
                })
                .max()
                .unwrap_or(0);
            (key_w(s) + 2 + text).max(s.title.width())
        };
        let tall = |s: &Section| s.rows.len() + 1;
        const GAP: usize = 4;
        let room_w = usize::from(screen.width.saturating_sub(6));
        let room_h = usize::from(screen.height.saturating_sub(4));
        if room_w < 30 || room_h < 6 {
            return;
        }

        // As many columns as fit, with the sections split among them, in order, so the tallest
        // is as short as it can be.
        let n = all.len();
        let mut best: Option<(usize, Vec<usize>)> = None;
        for cols in 1..=3usize.min(n) {
            for split in splits(n, cols) {
                let groups: Vec<&[Section]> = bounds(&split, n).map(|(a, b)| &all[a..b]).collect();
                let width: usize = groups
                    .iter()
                    .map(|g| g.iter().map(&wide).max().unwrap_or(0))
                    .sum::<usize>()
                    + GAP * (cols - 1);
                if width > room_w {
                    continue;
                }
                let height = groups
                    .iter()
                    .map(|g| g.iter().map(&tall).sum::<usize>() + g.len().saturating_sub(1))
                    .max()
                    .unwrap_or(0);
                if best.as_ref().is_none_or(|(h, _)| height < *h) {
                    best = Some((height, split));
                }
            }
        }
        let Some((height, split)) = best else {
            // Not even one column fits: the widest section is cut to the screen.
            return self.draw_cut(buf, screen, &all);
        };
        let groups: Vec<&[Section]> = bounds(&split, n).map(|(a, b)| &all[a..b]).collect();
        let col_w: Vec<usize> = groups
            .iter()
            .map(|g| g.iter().map(&wide).max().unwrap_or(0))
            .collect();
        let inner_w = col_w.iter().sum::<usize>() + GAP * (groups.len() - 1);
        let shown = height.min(room_h);
        self.most = height.saturating_sub(shown);
        self.scroll = self.scroll.min(self.most);

        let area = Rect::new(
            screen.x + (screen.width - (inner_w as u16 + 4)) / 2,
            screen.y + (screen.height - (shown as u16 + 2)) / 2,
            inner_w as u16 + 4,
            shown as u16 + 2,
        );
        let hint = if self.most > 0 {
            " ↑↓ scroll · esc close "
        } else {
            " esc close "
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(on(accent))
            .style(Style::new().bg(bg.c()))
            .title(Span::styled(
                " ? keys ",
                on(accent).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(Line::from(Span::styled(hint, on(theme::DIM))).right_aligned());
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);

        let mut x = inner.x + 1;
        for (g, w) in groups.iter().zip(&col_w) {
            let mut line = 0usize;
            for (i, s) in g.iter().enumerate() {
                if i > 0 {
                    line += 1;
                }
                let kw = key_w(s) as u16;
                let mut row = |line: usize, parts: &[(String, Style, u16)]| {
                    let Some(y) = line.checked_sub(self.scroll) else {
                        return;
                    };
                    if y >= shown {
                        return;
                    }
                    let y = inner.y + y as u16;
                    for (text, style, at) in parts {
                        let max = (*w as u16).saturating_sub(*at);
                        put(buf, x + at, y, text, max, *style);
                    }
                };
                row(
                    line,
                    &[(
                        s.title.to_owned(),
                        on(accent).add_modifier(Modifier::BOLD),
                        0,
                    )],
                );
                line += 1;
                for r in &s.rows {
                    match r {
                        Row::Key(k, t) => row(
                            line,
                            &[
                                (
                                    (*k).to_owned(),
                                    on(theme::TEXT).add_modifier(Modifier::BOLD),
                                    0,
                                ),
                                ((*t).to_owned(), on(theme::MUTED), kw + 2),
                            ],
                        ),
                        Row::Mark(parts, t) => {
                            let mut at = 0;
                            let mut spans = Vec::new();
                            for (p, c) in parts {
                                spans.push((
                                    (*p).to_owned(),
                                    on(*c).add_modifier(Modifier::BOLD),
                                    at,
                                ));
                                at += p.width() as u16;
                            }
                            spans.push(((*t).to_owned(), on(theme::MUTED), kw + 2));
                            row(line, &spans);
                        }
                    }
                    line += 1;
                }
            }
            x += *w as u16 + GAP as u16;
        }
    }

    /// A screen too narrow for any section: one column, each line cut to fit.
    fn draw_cut(&mut self, buf: &mut Buffer, screen: Rect, all: &[Section]) {
        let mut lines: Vec<(String, Style)> = Vec::new();
        let bg = theme::CARD_SELECTED;
        for (i, s) in all.iter().enumerate() {
            if i > 0 {
                lines.push((String::new(), Style::new().bg(bg.c())));
            }
            lines.push((
                s.title.to_owned(),
                Style::new()
                    .fg(theme::accents()[0].c())
                    .bg(bg.c())
                    .add_modifier(Modifier::BOLD),
            ));
            for r in &s.rows {
                let text = match r {
                    Row::Key(k, t) => format!("{k}  {t}"),
                    Row::Mark(parts, t) => {
                        let marks: String = parts.iter().map(|(p, _)| *p).collect();
                        format!("{marks}  {t}")
                    }
                };
                lines.push((text, Style::new().fg(theme::TEXT.c()).bg(bg.c())));
            }
        }
        let area = screen;
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(bg.c()))
            .title(" ? keys ");
        Clear.render(area, buf);
        let inner = block.inner(area);
        block.render(area, buf);
        let shown = usize::from(inner.height);
        self.most = lines.len().saturating_sub(shown);
        self.scroll = self.scroll.min(self.most);
        for (i, (text, style)) in lines.iter().skip(self.scroll).take(shown).enumerate() {
            let cut = util::truncate(text, usize::from(inner.width));
            put(buf, inner.x, inner.y + i as u16, &cut, inner.width, *style);
        }
    }
}

/// Every way to cut `n` items into `cols` runs that aren't empty, as the starts of the runs
/// after the first.
fn splits(n: usize, cols: usize) -> Vec<Vec<usize>> {
    if cols <= 1 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for first in 1..=n.saturating_sub(cols - 1) {
        for rest in splits(n - first, cols - 1) {
            let mut s = vec![first];
            s.extend(rest.iter().map(|r| r + first));
            out.push(s);
        }
    }
    out
}

/// The runs a split makes of `n` items, as (start, end).
fn bounds(split: &[usize], n: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    let starts = std::iter::once(0).chain(split.iter().copied());
    let ends = split.iter().copied().chain(std::iter::once(n));
    starts.zip(ends)
}
