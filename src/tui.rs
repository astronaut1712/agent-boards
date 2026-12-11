//! Interactive dashboard: an animated board of agent cards, or a compact table.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration as StdDuration, Instant};

use anyhow::{Result, bail};
use chrono::{Local, Utc};
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, Card, Fx, Sample};
use crate::charts;
use crate::collector::{Collector, Options, Snapshot};
use crate::dispatch;
use crate::editor;
use crate::filters;
use crate::graph::{self, Pick};
use crate::guard::Level;
use crate::helpview::{self, Help};
use crate::jira;
use crate::launch;
use crate::model::{Agent, AgentKind, Status};
use crate::names;
use crate::newagent;
use crate::overview;
use crate::preview;
use crate::send;
use crate::sprites;
use crate::theme::{self, Rgb};
use crate::tickets;
use crate::usage::Usage;
use crate::util;
use crate::view::{self, Sort};
use crate::{
    guardview, lanes, logs, master, masterview, office, themes, timeline, update, webview,
};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPARK: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const DETAILS_HEIGHT: u16 = 12;
/// From this width on, the details pane has two columns.
const DETAILS_COLUMNS: u16 = 100;
/// Sub-agents listed in the details pane before "+N more".
const DETAILS_SUBAGENTS: usize = 4;
/// Redraw interval; animations are driven by wall-clock time, so this only sets smoothness.
const FRAME: StdDuration = StdDuration::from_millis(66);
const APPEAR: f32 = 0.6;
const FLASH: f32 = 1.4;
const EXIT_FADE: StdDuration = StdDuration::from_secs(4);
/// Samples kept per agent: enough for the overview's lanes, which reach this far back.
const HISTORY_SPAN: StdDuration = StdDuration::from_secs(15 * 60);
const HISTORY_MAX: usize = 4000;
/// Lines kept in the overview's feed.
const EVENTS: usize = 200;
const TOAST: StdDuration = StdDuration::from_secs(5);

/// What the dashboard remembers between runs, in `~/.config/agent-boards/dashboard.json`.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Remembered {
    mascots: sprites::Set,
    theme: themes::Theme,
    /// The layout it was left in, by its label; one this version doesn't know is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<String>,
}

impl Remembered {
    fn path() -> std::path::PathBuf {
        jira::config_dir().join("dashboard.json")
    }

    /// The file, or the defaults when there is none or it can't be read.
    fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, serde_json::to_string_pretty(self)? + "\n")?;
        Ok(())
    }
}

/// The theme the dashboard was left in (`c`): the web view and the notch app take it too.
pub fn remembered_theme() -> themes::Theme {
    Remembered::load().theme
}

pub fn run(opts: Options, interval: StdDuration, sort: Sort) -> Result<()> {
    theme::init();
    let remembered = Remembered::load();
    sprites::use_set(remembered.mascots);
    themes::use_theme(remembered.theme);
    let (snap_tx, snap_rx) = mpsc::channel::<Snapshot>();
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let worker_opts = opts.clone();
    thread::spawn(move || {
        let mut collector = Collector::new(worker_opts);
        collector.prime();
        thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        loop {
            if snap_tx.send(collector.collect()).is_err() {
                return;
            }
            if let Err(RecvTimeoutError::Disconnected) = wake_rx.recv_timeout(interval) {
                return;
            }
        }
    });

    let mut terminal = ratatui::try_init()?;
    // Pastes into the prompt box arrive as one event instead of a burst of keys (and Enters).
    // Clicks select agents; holding Shift (in most terminals) still selects text.
    let _ =
        ratatui::crossterm::execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture);
    // Leave the terminal usable if something panics: ratatui restores the screen, not these.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = ratatui::crossterm::execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        hook(info);
    }));
    let mut app = App::new(opts, sort);
    if let Some(mode) = remembered.layout.as_deref().and_then(Mode::layout) {
        app.mode = mode;
    }
    let (update_tx, update_rx) = mpsc::channel();
    update::watch(update_tx);
    app.updates = Some(update_rx);
    let result = app.run(&mut terminal, &snap_rx, &wake_tx);
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    ratatui::restore();
    result
}

/// What the text box at the bottom is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// A prompt to type into the agent.
    Prompt,
    /// A name for the agent; the process started at this time (Unix seconds).
    Rename { started: i64 },
}

/// The prompt being typed for an agent, or its new name.
struct Compose {
    pid: u32,
    who: String,
    text: String,
    /// Cursor position, in characters.
    cursor: usize,
    purpose: Purpose,
    /// Typed in a zoomed tab: once its text is gone, the keys work the zoom again.
    zoom: bool,
}

impl Compose {
    fn insert(&mut self, s: &str) {
        let at = self.byte_at(self.cursor);
        let mut clean: String = s
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        if let Purpose::Rename { .. } = self.purpose {
            let room = names::MAX.saturating_sub(self.text.chars().count());
            clean = clean.chars().take(room).collect();
        }
        self.text.insert_str(at, &clean);
        self.cursor += clean.chars().count();
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte_at(self.cursor);
            self.text.remove(at);
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.text.chars().count() {
            let at = self.byte_at(self.cursor);
            self.text.remove(at);
        }
    }

    fn byte_at(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }
}

/// A one-line message in the footer, for a few seconds.
struct Toast {
    text: String,
    tone: Tone,
    at: Instant,
}

#[derive(Debug, Clone, Copy)]
enum Tone {
    Ok,
    Error,
    /// Something the guard flagged.
    Guard(Level),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A card per agent.
    Board,
    /// A column per status.
    Lanes,
    /// Each agent at a desk.
    Office,
    /// Sessions around their providers.
    Graph,
    /// How long each agent has run, and been in its status.
    Timeline,
    Table,
    /// What each agent's log says it did lately.
    Logs,
    /// Jira tickets, opened with `t`; not one of the layouts `v` goes through.
    Tickets,
}

impl Mode {
    /// The layouts in the order `v` goes through them; `1` to `7` pick one.
    const LAYOUTS: [Mode; 7] = [
        Mode::Board,
        Mode::Lanes,
        Mode::Office,
        Mode::Graph,
        Mode::Timeline,
        Mode::Table,
        Mode::Logs,
    ];

    /// The layout after this one (`delta` 1) or before it (-1).
    fn step(self, delta: isize) -> Self {
        let Some(at) = Self::LAYOUTS.iter().position(|m| *m == self) else {
            return Mode::Board;
        };
        let n = Self::LAYOUTS.len() as isize;
        Self::LAYOUTS[(at as isize + delta).rem_euclid(n) as usize]
    }

    fn label(self) -> &'static str {
        match self {
            Mode::Board => "board",
            Mode::Lanes => "lanes",
            Mode::Office => "office",
            Mode::Graph => "graph",
            Mode::Timeline => "timeline",
            Mode::Table => "table",
            Mode::Logs => "logs",
            Mode::Tickets => "jira",
        }
    }

    /// The layout with this label.
    fn layout(label: &str) -> Option<Mode> {
        Self::LAYOUTS.into_iter().find(|m| m.label() == label)
    }
}

/// Far enough for `move_by` to reach the first or the last agent.
const FAR: isize = isize::MAX / 4;

/// A position on the board: a live agent (index into `view`) or an exited one fading out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Live(usize),
    Gone(usize),
}

/// What we remember about an agent between snapshots, for history and effects.
struct Tracked {
    first_seen: Instant,
    /// Part of the first snapshot: cards appear one after another.
    intro: bool,
    status: Status,
    changed: Option<Instant>,
    history: VecDeque<Sample>,
    last: Agent,
}

struct Departed {
    agent: Agent,
    history: Vec<Sample>,
    gone: Instant,
    /// Position on the board when it left, so the fading card stays in place.
    slot: usize,
}

struct App {
    opts: Options,
    snapshot: Option<Snapshot>,
    /// Indices into `snapshot.agents`, in display order.
    view: Vec<usize>,
    table: TableState,
    selected_pid: Option<u32>,
    sort: Sort,
    filter: Option<AgentKind>,
    details: bool,
    mode: Mode,
    started: Instant,
    tracked: HashMap<u32, Tracked>,
    departed: Vec<Departed>,
    /// Board or office geometry from the last frame, for keyboard navigation.
    grid_cols: usize,
    grid_rows: usize,
    /// Rows of cards or desks scrolled out of view at the top.
    scroll: usize,
    /// What the graph or the timeline shows, in on-screen order, for the arrow keys there.
    order: Vec<Pick>,
    /// The agents in each lane drawn, left to right, for the arrow keys in lanes.
    lanes: Vec<Vec<u32>>,
    /// How far the lanes are scrolled, down and sideways.
    lane_scroll: lanes::Scroll,
    /// Agents scrolled out of view at the top of the timeline.
    timeline_scroll: usize,
    /// Columns scrolled out of view on the left of the logs.
    logs_scroll: usize,
    /// How far back each agent's log is scrolled in the logs: the `seq` of the newest step
    /// shown. Not there: the newest of all.
    log_anchor: HashMap<u32, u64>,
    /// Agents a page of lanes or of the timeline shows, from the last frame.
    page: usize,
    /// Where each agent (or graph provider) was drawn in the last frame, for mouse clicks.
    targets: Vec<(Rect, Pick)>,
    /// Web links drawn in the last frame (details pane, zoomed tab), opened by a click.
    links: Vec<(Rect, String)>,
    /// A provider selected in the graph; its usage replaces the session details.
    selected_hub: Option<AgentKind>,
    hub_opened: Instant,
    usage: Usage,
    /// Recent changes across agents, oldest first.
    events: VecDeque<overview::Event>,
    compose: Option<Compose>,
    /// The "new agent" dialog, while open.
    picker: Option<newagent::Picker>,
    /// The selected agent's tab, enlarged.
    preview: Option<preview::Preview>,
    /// Jira tickets and who takes them.
    dispatcher: dispatch::Dispatcher,
    tickets: tickets::View,
    /// The Jira view's filter dialog, while open.
    filtering: Option<filters::Editor>,
    /// The master's popup, while open.
    master: Option<masterview::Popup>,
    /// The guard's list of findings, while open.
    guard: Option<guardview::Popup>,
    /// New agents the master started, which get their prompt once they are up.
    handoffs: launch::Handoffs<String>,
    /// Where `t` goes back to.
    before_tickets: Mode,
    toast: Option<Toast>,
    /// The web view, once `w` started it.
    web: Option<webview::Web>,
    /// The keys, while `h` shows them.
    help: Option<Help>,
    /// A newer agent-boards, once the check in the background found one.
    update: Option<update::Update>,
    updates: Option<Receiver<update::Update>>,
}

impl App {
    fn new(opts: Options, sort: Sort) -> Self {
        Self {
            opts,
            snapshot: None,
            view: Vec::new(),
            table: TableState::default(),
            selected_pid: None,
            sort,
            filter: None,
            details: true,
            mode: Mode::Board,
            started: Instant::now(),
            tracked: HashMap::new(),
            departed: Vec::new(),
            grid_cols: 1,
            grid_rows: 1,
            scroll: 0,
            order: Vec::new(),
            lanes: Vec::new(),
            lane_scroll: lanes::Scroll::default(),
            timeline_scroll: 0,
            logs_scroll: 0,
            log_anchor: HashMap::new(),
            page: 1,
            targets: Vec::new(),
            links: Vec::new(),
            selected_hub: None,
            hub_opened: Instant::now(),
            usage: Usage::default(),
            events: VecDeque::new(),
            compose: None,
            picker: None,
            preview: None,
            dispatcher: dispatch::Dispatcher::new(),
            tickets: tickets::View::default(),
            filtering: None,
            master: None,
            guard: None,
            handoffs: launch::Handoffs::default(),
            before_tickets: Mode::Board,
            toast: None,
            web: None,
            help: None,
            update: None,
            updates: None,
        }
    }

    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        rx: &Receiver<Snapshot>,
        wake: &Sender<()>,
    ) -> Result<()> {
        loop {
            loop {
                match rx.try_recv() {
                    Ok(snap) => self.apply(snap),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        bail!("the background collector stopped unexpectedly")
                    }
                }
            }
            self.dispatch_tick();
            self.master_tick();
            self.web_tick();
            self.update_tick();
            terminal.draw(|f| self.draw(f))?;

            if !event::poll(FRAME)? {
                continue;
            }
            let key = match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => key,
                Event::Paste(text) => {
                    let web = self.web.as_ref().is_some_and(|w| w.shown);
                    if self.help.is_some() || web || self.guard.is_some() {
                        // The guard's list takes no text.
                    } else if let Some(m) = self.master.as_mut().filter(|m| m.shown) {
                        m.paste(&text);
                    } else if self.filtering.is_some() {
                        // Nothing in the filter dialog takes pasted text.
                    } else if let Some(p) = &mut self.picker {
                        p.paste(&text);
                    } else if let Some(c) = &mut self.compose {
                        c.insert(&text);
                    } else if self.preview.is_some() {
                        self.type_prompt(&text);
                    }
                    continue;
                }
                Event::Mouse(m) => {
                    let web = self.web.as_ref().is_some_and(|w| w.shown);
                    if let Some(h) = &mut self.help {
                        // The wheel scrolls the keys; nothing behind them takes a click.
                        match m.kind {
                            MouseEventKind::ScrollDown => h.scroll_by(3),
                            MouseEventKind::ScrollUp => h.scroll_by(-3),
                            _ => {}
                        }
                    } else if let Some(popup) = self.master.as_mut().filter(|m| m.shown) {
                        // The wheel scrolls the chat and a drag copies from it; nothing behind
                        // it takes a click.
                        if let Some(text) = popup.mouse(m) {
                            self.copy(&text);
                        }
                    } else if web || self.filtering.is_some() || self.guard.is_some() {
                        // The dialog is keyboard only; clicks don't reach what's behind it.
                    } else if self.picker.is_some() {
                        self.picker_mouse(m, wake);
                    } else if let Some(p) = &mut self.preview {
                        // The wheel scrolls back through the output, a drag selects text to
                        // copy, and a click opens a link; nothing reaches what's behind.
                        match p.mouse(m) {
                            preview::Mouse::Nothing => {}
                            preview::Mouse::Open(url) => self.open_link(&url),
                            preview::Mouse::Copy(text) => self.copy(&text),
                        }
                    } else if self.compose.is_none() {
                        self.mouse(m);
                    }
                    continue;
                }
                _ => continue,
            };
            if let Some(h) = &mut self.help {
                if h.key(key) {
                    self.help = None;
                }
                continue;
            }
            if let Some(w) = self.web.as_mut().filter(|w| w.shown) {
                match w.key(key) {
                    webview::Outcome::Stay => {}
                    webview::Outcome::Hide => w.shown = false,
                    webview::Outcome::Say(text, error) => self.notify(text, error),
                    webview::Outcome::Help => self.help = Some(Help::open(helpview::Context::Web)),
                    webview::Outcome::Stop => {
                        // A tunnel takes a moment to close; the dashboard doesn't wait for it.
                        if let Some(w) = self.web.take() {
                            thread::spawn(move || drop(w));
                        }
                        self.notify("stopped serving the web view".into(), false);
                    }
                }
                continue;
            }
            if let Some(popup) = &mut self.guard {
                let agents = self
                    .snapshot
                    .as_ref()
                    .map(|s| s.agents.as_slice())
                    .unwrap_or_default();
                match popup.key(key, agents) {
                    guardview::Outcome::Stay => {}
                    guardview::Outcome::Close => self.guard = None,
                    guardview::Outcome::Go(pid) => {
                        self.guard = None;
                        self.select_pid(pid);
                    }
                }
                continue;
            }
            if let Some(popup) = self.master.as_mut().filter(|m| m.shown) {
                let agents = self
                    .snapshot
                    .as_ref()
                    .map(|s| s.agents.as_slice())
                    .unwrap_or_default();
                match popup.key(key, agents) {
                    masterview::Outcome::Stay => {}
                    // The chat stays as it is, a request on its way too, for `m` to show again.
                    masterview::Outcome::Hide => popup.shown = false,
                    masterview::Outcome::Copy(text) => self.copy(&text),
                    masterview::Outcome::Send(steps) => {
                        let results = self.send_steps(&steps);
                        if let Some(popup) = &mut self.master {
                            popup.delivered(results);
                        }
                        let _ = wake.send(());
                    }
                }
                continue;
            }
            if let Some(editor) = &mut self.filtering {
                match editor.key(key) {
                    filters::Outcome::Stay => {}
                    filters::Outcome::Cancel => self.filtering = None,
                    filters::Outcome::Apply(f) => {
                        self.filtering = None;
                        let what = f.describe();
                        self.dispatcher.set_filters(f);
                        self.tickets = tickets::View::default();
                        self.notify(what, false);
                        let _ = wake.send(());
                    }
                }
                continue;
            }
            if let Some(p) = &mut self.picker {
                let outcome = p.key(key);
                self.picker_outcome(outcome, wake);
                continue;
            }
            if self.compose.is_some() {
                self.compose_key(key, wake);
                continue;
            }
            if self.preview.is_some() {
                self.preview_key(key);
                continue;
            }
            let (row, page) = match self.mode {
                Mode::Board | Mode::Office => (
                    self.grid_cols as isize,
                    (self.grid_cols * self.grid_rows) as isize,
                ),
                Mode::Lanes | Mode::Timeline => (1, self.page.max(1) as isize),
                Mode::Graph | Mode::Table | Mode::Logs | Mode::Tickets => (1, 10),
            };
            if self.mode == Mode::Tickets {
                if self.tickets_key(key, wake) {
                    return Ok(());
                }
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Char('p') => self.open_compose(),
                KeyCode::Char('e') => self.open_rename(),
                KeyCode::Char('o') => self.jump(),
                KeyCode::Char('m') => self.open_master(),
                KeyCode::Char('w') => self.open_web(),
                KeyCode::Char('!') => self.guard = Some(guardview::Popup::default()),
                KeyCode::Char('t') => {
                    self.before_tickets = self.mode;
                    self.mode = Mode::Tickets;
                    self.dispatcher.active = true;
                }
                KeyCode::Char('z') | KeyCode::Char(' ') => self.open_preview(),
                KeyCode::Char('n') => {
                    let prefer = self.hub().or(self.selected().map(|a| a.kind));
                    self.picker = Some(newagent::Picker::open(self.agents(), prefer));
                }
                KeyCode::Down | KeyCode::Char('j') => self.move_by(row),
                KeyCode::Up | KeyCode::Char('k') => self.move_by(-row),
                KeyCode::Right | KeyCode::Char('l') => self.move_side(1),
                KeyCode::Left | KeyCode::Char('h') => self.move_side(-1),
                KeyCode::Char('?') => {
                    self.help = Some(Help::open(helpview::Context::Dashboard));
                }
                KeyCode::PageDown => self.move_by(page),
                KeyCode::PageUp => self.move_by(-page),
                KeyCode::Home | KeyCode::Char('g') => self.move_by(-FAR),
                KeyCode::End | KeyCode::Char('G') => self.move_by(FAR),
                KeyCode::Enter | KeyCode::Char('d') => self.details = !self.details,
                KeyCode::Tab | KeyCode::Char('v') => self.set_layout(self.mode.step(1)),
                KeyCode::BackTab | KeyCode::Char('V') => self.set_layout(self.mode.step(-1)),
                KeyCode::Char(c @ '1'..='7') => {
                    let i = c as usize - '1' as usize;
                    self.set_layout(Mode::LAYOUTS[i]);
                }
                KeyCode::Char('s') => {
                    self.sort = self.sort.next();
                    self.rebuild();
                }
                KeyCode::Char('f') => {
                    self.cycle_filter();
                    self.rebuild();
                }
                KeyCode::Char('r') => {
                    let _ = wake.send(());
                    self.usage.invalidate();
                }
                KeyCode::Char('a') => self.step_mascots(1),
                KeyCode::Char('A') => self.step_mascots(-1),
                KeyCode::Char('c') => self.step_theme(1),
                KeyCode::Char('C') => self.step_theme(-1),
                _ => {}
            }
        }
    }

    /// `v`, `V` or a digit: shows the agents in another layout, and remembers it.
    fn set_layout(&mut self, mode: Mode) {
        if mode == self.mode {
            return;
        }
        self.mode = mode;
        let mut remembered = Remembered::load();
        remembered.layout = Some(mode.label().to_owned());
        if let Err(e) = remembered.save() {
            let msg = format!("{}, but couldn't remember it: {e:#}", mode.label());
            self.notify(msg, true);
        }
    }

    /// `a` (`A`): draws the agents with the next (previous) set of mascots, and remembers it.
    fn step_mascots(&mut self, delta: isize) {
        let set = sprites::set().step(delta);
        sprites::use_set(set);
        let mut remembered = Remembered::load();
        remembered.mascots = set;
        match remembered.save() {
            Ok(()) => self.notify(format!("mascots: {}", set.label()), false),
            Err(e) => self.notify(
                format!("mascots: {}, but couldn't remember it: {e:#}", set.label()),
                true,
            ),
        }
    }

    /// `c` (`C`): draws the dashboard in the next (previous) theme, and remembers it.
    fn step_theme(&mut self, delta: isize) {
        let theme = themes::current().step(delta);
        themes::use_theme(theme);
        let mut remembered = Remembered::load();
        remembered.theme = theme;
        match remembered.save() {
            Ok(()) => self.notify(format!("theme: {}", theme.label()), false),
            Err(e) => self.notify(
                format!("theme: {}, but couldn't remember it: {e:#}", theme.label()),
                true,
            ),
        }
    }

    /// `p`: start typing a prompt for the selected agent, if it is at its prompt.
    fn open_compose(&mut self) {
        if let Some(kind) = self.hub() {
            let msg = format!("{} is a provider: select one of its sessions", kind.label());
            self.notify(msg, true);
            return;
        }
        let Some(a) = self.selected() else { return };
        let who = format!("{} · {}", a.kind.label(), a.name());
        if let Some(e) = &a.editor {
            let msg = format!(
                "{who} runs in {}'s extension: type into it there (o opens it)",
                e.name
            );
            self.notify(msg, true);
            return;
        }
        if let Some(why) = send::refusal(a.status) {
            self.notify(format!("{who} {why}"), true);
            return;
        }
        self.compose = Some(Compose {
            pid: a.pid,
            who,
            text: String::new(),
            cursor: 0,
            purpose: Purpose::Prompt,
            zoom: false,
        });
    }

    /// `e`: give the selected agent a name, shown instead of its project.
    fn open_rename(&mut self) {
        if let Some(kind) = self.hub() {
            let msg = format!("{} is a provider: select one of its sessions", kind.label());
            self.notify(msg, true);
            return;
        }
        let Some(a) = self.selected() else { return };
        let text = a.label.clone().unwrap_or_default();
        self.compose = Some(Compose {
            pid: a.pid,
            who: format!("{} · {}", a.kind.label(), a.project),
            cursor: text.chars().count(),
            text,
            purpose: Purpose::Rename {
                started: a.started_at.timestamp(),
            },
            zoom: false,
        });
    }

    /// `o`: brings up the terminal tab the selected agent runs in.
    fn jump(&mut self) {
        if self.hub().is_some() {
            self.notify("select a session to go to its tab".into(), true);
            return;
        }
        let Some(a) = self.selected() else { return };
        let who = format!("{} · {}", a.kind.label(), a.name());
        if a.editor.is_some() {
            match editor::open(a) {
                Ok(what) => self.notify(format!("opened {what} for {who}"), false),
                Err(e) => self.notify(format!("could not open {who}: {e:#}"), true),
            }
            return;
        }
        match send::locate(a.pid).and_then(|pane| send::focus(&pane).map(|()| pane)) {
            Ok(pane) => self.notify(format!("went to {who} in {}", pane.describe()), false),
            Err(e) => self.notify(format!("could not go to {who}: {e}"), true),
        }
    }

    /// `w`: serves the web view, and shows the QR code to open it from a phone.
    fn open_web(&mut self) {
        if let Some(w) = &mut self.web {
            w.shown = true;
            return;
        }
        match webview::Web::start(self.snapshot.as_ref()) {
            Ok(w) => self.web = Some(w),
            Err(e) => self.notify(format!("could not serve the web view: {e:#}"), true),
        }
    }

    /// What the web view logged (sign-ins, prompts sent from it), and its tunnel.
    fn web_tick(&mut self) {
        let Some(w) = &mut self.web else { return };
        let said = w.tick();
        // The latest says enough; the footer shows one line at a time.
        if let Some((text, error)) = said.into_iter().last() {
            self.notify(text, error);
        }
    }

    /// Says once when a newer version is out; the header keeps showing it.
    fn update_tick(&mut self) {
        let Some(rx) = &self.updates else { return };
        let got: Vec<update::Update> = rx.try_iter().collect();
        for u in got {
            if update::first_time(&u.version) {
                let msg = format!(
                    "agent-boards {} is out (this is {}): {}",
                    u.version,
                    env!("CARGO_PKG_VERSION"),
                    u.how
                );
                self.notify(msg, false);
            }
            self.update = Some(u);
        }
    }

    /// `m`: the master's chat, as it was left.
    fn open_master(&mut self) {
        if let Some(popup) = &mut self.master {
            popup.show();
            return;
        }
        match master::Settings::load().and_then(|s| master::Master::pick(&s)) {
            Ok(m) => self.master = Some(masterview::Popup::open(m)),
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    /// Takes the master's answer when it comes, and hands prompts to the new agents it
    /// started once they are up.
    fn master_tick(&mut self) {
        if let Some(popup) = &mut self.master
            && let Some(answered) = popup.tick()
            && !popup.shown
        {
            match answered {
                true => self.notify("the master answered: m shows it".into(), false),
                false => self.notify("the master couldn't answer: m shows why".into(), true),
            }
        }
        if self.handoffs.len() > 0 {
            let agents = self.agents().to_vec();
            for done in self.handoffs.poll(&agents) {
                let (text, error) = master::report(&done);
                self.notify(text, error);
            }
        }
    }

    /// Sends what was chosen in the master's answer; says what became of each, in order.
    fn send_steps(&mut self, steps: &[master::Step]) -> Vec<(bool, String)> {
        let agents = self.agents().to_vec();
        let mut results = Vec::new();
        for step in steps {
            results.push(match master::send(step, &agents, &mut self.handoffs) {
                Ok(done) => (true, done),
                Err(e) => (false, format!("{}: {e:#}", step.to.describe())),
            });
        }
        let said: Vec<&str> = results.iter().map(|(_, text)| text.as_str()).collect();
        self.notify(said.join(" · "), results.iter().any(|(ok, _)| !ok));
        results
    }

    fn compose_key(&mut self, key: KeyEvent, wake: &Sender<()>) {
        let Some(c) = &mut self.compose else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.compose = None,
            KeyCode::Char('c') if ctrl => self.compose = None,
            KeyCode::Char('u') if ctrl => {
                c.text.clear();
                c.cursor = 0;
            }
            KeyCode::Enter => {
                let Some(c) = self.compose.take() else { return };
                if let Purpose::Rename { started } = c.purpose {
                    // An empty name takes the name away.
                    match names::set(c.pid, started, &c.text) {
                        Ok(name) => {
                            let said = match &name {
                                Some(n) => format!("{} is now “{n}”", c.who),
                                None => format!("{} has no name now", c.who),
                            };
                            // Shown at once; the next snapshot reads it from the file.
                            if let Some(s) = &mut self.snapshot {
                                for a in s.agents.iter_mut().filter(|a| a.pid == c.pid) {
                                    a.label = name.clone();
                                }
                            }
                            self.notify(said, false);
                        }
                        Err(e) => self.notify(format!("could not name {}: {e:#}", c.who), true),
                    }
                    let _ = wake.send(());
                    return;
                }
                if c.text.trim().is_empty() {
                    self.compose = Some(c);
                    return;
                }
                // It may have started working since the box opened (typing ahead in a
                // zoomed tab, say): what was typed stays for later.
                let status = self
                    .agents()
                    .iter()
                    .find(|a| a.pid == c.pid)
                    .map(|a| a.status);
                if let Some(why) = status.and_then(send::refusal) {
                    self.notify(format!("{} {why}", c.who), true);
                    self.compose = Some(c);
                    return;
                }
                let result = send::locate(c.pid).and_then(|pane| {
                    send::send(&pane, &c.text)?;
                    Ok(pane)
                });
                match result {
                    Ok(pane) => {
                        self.notify(format!("sent to {} via {}", c.who, pane.describe()), false);
                        let _ = wake.send(());
                    }
                    Err(e) => {
                        self.notify(format!("could not send to {}: {e}", c.who), true);
                        self.compose = Some(c);
                    }
                }
            }
            KeyCode::Backspace => {
                c.backspace();
                if c.zoom && c.text.is_empty() {
                    self.compose = None;
                }
            }
            KeyCode::Delete => c.delete(),
            KeyCode::Left => c.cursor = c.cursor.saturating_sub(1),
            KeyCode::Right => c.cursor = (c.cursor + 1).min(c.text.chars().count()),
            KeyCode::Home => c.cursor = 0,
            KeyCode::End => c.cursor = c.text.chars().count(),
            KeyCode::Char(ch) if !ctrl => c.insert(&ch.to_string()),
            _ => {}
        }
    }

    fn notify(&mut self, text: String, error: bool) {
        let tone = if error { Tone::Error } else { Tone::Ok };
        self.toast = Some(Toast {
            text,
            tone,
            at: Instant::now(),
        });
    }

    fn guard_toast(&mut self, text: String, level: Level) {
        self.toast = Some(Toast {
            text,
            tone: Tone::Guard(level),
            at: Instant::now(),
        });
    }

    /// Lets the dispatcher fetch, follow assignments and run autopilot; what it did shows as
    /// toasts.
    fn dispatch_tick(&mut self) {
        let agents = self
            .snapshot
            .as_ref()
            .map(|s| s.agents.as_slice())
            .unwrap_or_default();
        let notes = self.dispatcher.tick(agents);
        // The most important last, so it stays on screen.
        let mut notes = notes;
        notes.sort_by_key(|n| n.error);
        for n in notes {
            self.notify(n.text, n.error);
        }
    }

    /// Keys in the Jira view. Returns true to quit.
    fn tickets_key(&mut self, key: KeyEvent, wake: &Sender<()>) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let d = &self.dispatcher;
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('c') if ctrl => return true,
            KeyCode::Esc | KeyCode::Char('t') => self.mode = self.before_tickets,
            KeyCode::Down | KeyCode::Char('j') => self.tickets.move_ticket(d, 1),
            KeyCode::Up | KeyCode::Char('k') => self.tickets.move_ticket(d, -1),
            KeyCode::Right | KeyCode::Char('l') => self.tickets.move_choice(d, 1),
            KeyCode::Left | KeyCode::Char('h') => self.tickets.move_choice(d, -1),
            KeyCode::Char('?') => {
                self.help = Some(Help::open(helpview::Context::Jira));
            }
            KeyCode::Char('r') => {
                self.dispatcher.refresh();
                let _ = wake.send(());
            }
            KeyCode::Char('f') => self.filtering = Some(filters::Editor::open(&self.dispatcher)),
            KeyCode::Char('o') => {
                if let Some(p) = self.tickets.plan(d)
                    && let Err(e) = crate::jira::open(&p.ticket)
                {
                    self.notify(e.to_string(), true);
                }
            }
            KeyCode::Char('a') => {
                let on = !self.dispatcher.autopilot;
                self.dispatcher.autopilot = on;
                let msg = if on {
                    "autopilot on: a ticket goes to an agent that has been idle in its folder"
                } else {
                    "autopilot off"
                };
                self.notify(msg.into(), false);
            }
            KeyCode::Enter => {
                let (Some(p), Some(who)) = (self.tickets.plan(d), self.tickets.candidate(d)) else {
                    self.notify("no agent to give it to".into(), true);
                    return false;
                };
                let (key, who) = (p.ticket.key.clone(), who.clone());
                let agents = self
                    .snapshot
                    .as_ref()
                    .map(|s| s.agents.as_slice())
                    .unwrap_or_default();
                let note = self.dispatcher.assign(&key, &who, agents, false);
                self.notify(note.text, note.error);
                let _ = wake.send(());
            }
            _ => {}
        }
        false
    }

    /// `z`: the selected agent's tab, enlarged and live.
    fn open_preview(&mut self) {
        if self.hub().is_some() {
            self.notify("select a session to preview its tab".into(), true);
            return;
        }
        let Some(a) = self.selected() else { return };
        if let Some(e) = &a.editor {
            let msg = format!(
                "{} · {} runs in {}'s extension: there is no terminal to zoom into (o opens it)",
                a.kind.label(),
                a.name(),
                e.name
            );
            self.notify(msg, true);
            return;
        }
        self.preview = Some(preview::Preview::open(a.pid));
    }

    /// Keys in a zoomed tab. What types text starts a prompt for the agent there, so the
    /// zoom's own keys are the ones that don't (and `?`, which seldom starts a prompt).
    fn preview_key(&mut self, key: KeyEvent) {
        let Some(p) = &mut self.preview else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // Esc lets go of a selection first.
            KeyCode::Esc if p.unselect() => {}
            KeyCode::Esc => self.preview = None,
            KeyCode::Enter => self.preview_go(),
            KeyCode::Char('o') if ctrl => self.preview_go(),
            KeyCode::Char('e') if ctrl => self.open_rename(),
            KeyCode::Char('y') if ctrl => {
                let text = p.copy_text();
                self.copy(&text);
            }
            KeyCode::Up => p.scroll(1),
            KeyCode::Down => p.scroll(-1),
            KeyCode::PageUp => p.page(true),
            KeyCode::PageDown => p.page(false),
            KeyCode::Home => p.top(),
            KeyCode::End => p.live(),
            KeyCode::Left => self.preview_step(-1),
            KeyCode::Right => self.preview_step(1),
            KeyCode::F(1) | KeyCode::Char('?') if !ctrl && !alt => {
                self.help = Some(Help::open(helpview::Context::Zoom));
            }
            // Space opened the zoom, and closes it again while nothing is typed.
            KeyCode::Char(' ') if !ctrl && !alt => self.preview = None,
            KeyCode::Char(ch) if !ctrl && !alt => self.type_prompt(&ch.to_string()),
            _ => {}
        }
    }

    /// From a zoomed tab to the real one.
    fn preview_go(&mut self) {
        let Some(p) = self.preview.take() else { return };
        if let Some(pane) = p.pane()
            && let Err(e) = send::focus(pane)
        {
            self.notify(format!("could not switch to the tab: {e}"), true);
        }
    }

    /// Typing (or pasting) in a zoomed tab: a prompt for the agent there, sent with Enter.
    fn type_prompt(&mut self, text: &str) {
        let Some(pid) = self.preview.as_ref().map(|p| p.pid) else {
            return;
        };
        let Some(a) = self.agents().iter().find(|a| a.pid == pid) else {
            self.notify("it has exited: there is nothing to prompt".into(), true);
            return;
        };
        let mut c = Compose {
            pid,
            who: format!("{} · {}", a.kind.label(), a.name()),
            text: String::new(),
            cursor: 0,
            purpose: Purpose::Prompt,
            zoom: true,
        };
        c.insert(text);
        if !c.text.is_empty() {
            self.compose = Some(c);
        }
    }

    /// Puts text on the clipboard, and says so.
    fn copy(&mut self, text: &str) {
        if text.trim().is_empty() {
            self.notify("nothing to copy".into(), true);
            return;
        }
        match util::copy(text) {
            Ok(whose) => {
                let n = text.chars().count();
                let lines = text.lines().count();
                let what = match lines {
                    0 | 1 => format!("{n} characters"),
                    l => format!("{l} lines ({n} characters)"),
                };
                self.notify(format!("copied {what} to {whose}"), false);
            }
            Err(e) => self.notify(format!("could not copy: {e:#}"), true),
        }
    }

    /// Previews the agent before or after this one, in the current view's order.
    fn preview_step(&mut self, delta: isize) {
        let len = self.view.len();
        if len == 0 {
            return;
        }
        let cur = self.table.selected().unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        self.select(next);
        if let Some(a) = self.selected() {
            self.preview = Some(preview::Preview::open(a.pid));
        }
    }

    fn picker_mouse(&mut self, m: MouseEvent, wake: &Sender<()>) {
        let Some(p) = &mut self.picker else { return };
        let outcome = match m.kind {
            MouseEventKind::Down(MouseButton::Left) => p.click(m.column, m.row),
            MouseEventKind::ScrollDown => {
                p.scroll(true);
                newagent::Outcome::Stay
            }
            MouseEventKind::ScrollUp => {
                p.scroll(false);
                newagent::Outcome::Stay
            }
            _ => newagent::Outcome::Stay,
        };
        self.picker_outcome(outcome, wake);
    }

    /// Closes the dialog, or starts the agent in a new tab, as it says.
    fn picker_outcome(&mut self, outcome: newagent::Outcome, wake: &Sender<()>) {
        match outcome {
            newagent::Outcome::Stay => {}
            newagent::Outcome::Cancel => self.picker = None,
            newagent::Outcome::Launch { dir, command } => {
                self.picker = None;
                let place = util::short_path(&dir);
                match launch::spawn(&dir, &command) {
                    Ok(l) => {
                        self.notify(
                            format!("started `{command}` in {place} ({})", l.place),
                            false,
                        );
                        let _ = wake.send(());
                    }
                    Err(e) => self.notify(format!("could not start `{command}`: {e}"), true),
                }
            }
        }
    }

    /// Takes a new snapshot: records history, status changes, arrivals and departures.
    fn apply(&mut self, snap: Snapshot) {
        let now = Instant::now();
        let intro = self.snapshot.is_none();
        let mut seen = HashSet::new();
        let mut feed: Vec<(&Agent, (String, Rgb, String))> = Vec::new();
        // Findings the guard didn't have a snapshot ago: (level, when, what to say).
        let mut flagged: Vec<(Level, chrono::DateTime<Utc>, String)> = Vec::new();
        let say = |a: &Agent, f: &crate::guard::Finding| {
            (
                f.level,
                f.at,
                format!("{} · {}: {} · {}", a.kind.label(), a.name(), f.why, f.what),
            )
        };
        for a in &snap.agents {
            seen.insert(a.pid);
            let sample = Sample::of(a, now);
            match self.tracked.get_mut(&a.pid) {
                Some(t) => {
                    if t.status != a.status {
                        t.status = a.status;
                        t.changed = Some(now);
                    }
                    t.history.push_back(sample);
                    while t.history.len() > HISTORY_MAX
                        || t.history
                            .front()
                            .is_some_and(|s| now.duration_since(s.at) > HISTORY_SPAN)
                    {
                        t.history.pop_front();
                    }
                    feed.extend(overview::changes(&t.last, a).into_iter().map(|c| (a, c)));
                    let known: HashSet<&str> = t.last.guard.iter().map(|f| f.id.as_str()).collect();
                    let fresh = a.guard.iter().filter(|f| !known.contains(f.id.as_str()));
                    flagged.extend(fresh.map(|f| say(a, f)));
                    t.last = a.clone();
                }
                None => {
                    if !intro {
                        let line = ("+".into(), theme::agent(a.kind), "started".into());
                        feed.push((a, line));
                        flagged.extend(a.guard.iter().map(|f| say(a, f)));
                    }
                    self.tracked.insert(
                        a.pid,
                        Tracked {
                            first_seen: now,
                            intro,
                            status: a.status,
                            changed: None,
                            history: VecDeque::from([sample]),
                            last: a.clone(),
                        },
                    );
                }
            }
        }
        let at = Local::now();
        if intro {
            // Start the feed with what each agent was last doing.
            let mut seeded: Vec<_> = snap
                .agents
                .iter()
                .filter_map(|a| overview::seed(a).map(|(t, line)| (t, a, line)))
                .collect();
            seeded.sort_by_key(|(t, _, _)| *t);
            for (t, a, (glyph, color, text)) in seeded {
                self.events.push_back(overview::Event {
                    at: t,
                    pid: a.pid,
                    kind: a.kind,
                    project: a.name().to_owned(),
                    glyph,
                    color,
                    text,
                });
            }
        }
        for (a, (glyph, color, text)) in feed {
            // The same line again within a minute adds nothing.
            let repeat = self
                .events
                .iter()
                .rev()
                .take(12)
                .any(|e| e.pid == a.pid && e.text == text && (at - e.at).num_seconds() < 60);
            if repeat {
                continue;
            }
            self.events.push_back(overview::Event {
                at,
                pid: a.pid,
                kind: a.kind,
                project: a.name().to_owned(),
                glyph,
                color,
                text,
            });
        }
        let gone: Vec<u32> = self
            .tracked
            .keys()
            .filter(|pid| !seen.contains(pid))
            .copied()
            .collect();
        let old_order: Vec<u32> = self
            .view
            .iter()
            .filter_map(|&i| self.agents().get(i))
            .map(|a| a.pid)
            .collect();
        for pid in gone {
            if let Some(t) = self.tracked.remove(&pid) {
                self.events.push_back(overview::Event {
                    at: Local::now(),
                    pid,
                    kind: t.last.kind,
                    project: t.last.name().to_owned(),
                    glyph: "⊘".into(),
                    color: theme::DIM,
                    text: "exited".into(),
                });
                self.departed.push(Departed {
                    agent: t.last,
                    history: t.history.into(),
                    gone: now,
                    slot: old_order
                        .iter()
                        .position(|p| *p == pid)
                        .unwrap_or(usize::MAX),
                });
            }
        }
        while self.events.len() > EVENTS {
            self.events.pop_front();
        }
        // What the guard has to say: a broken settings file once, the findings that are
        // there when the dashboard starts, then each new one (the worst, if several came).
        let error = snap.guard_error.clone();
        let changed = error != self.snapshot.as_ref().and_then(|s| s.guard_error.clone());
        let at_start: Vec<Level> = match intro {
            true => snap
                .agents
                .iter()
                .flat_map(|a| a.guard.iter().map(|f| f.level))
                .collect(),
            false => Vec::new(),
        };
        if let Some(w) = &self.web {
            w.publish(&snap);
        }
        self.snapshot = Some(snap);
        self.rebuild();
        if let Some(worst) = at_start.iter().max() {
            let n = at_start.len();
            let things = if n == 1 { "thing" } else { "things" };
            let text =
                format!("the guard flagged {n} {things} in the agents' recent work · ! lists them");
            self.guard_toast(text, *worst);
        }
        flagged.sort_by_key(|(level, at, _)| std::cmp::Reverse((*level, *at)));
        if let Some((level, _, text)) = flagged.first() {
            let more = match flagged.len() {
                1 => String::new(),
                n => format!(" · {} more, ! lists them", n - 1),
            };
            self.guard_toast(format!("{text}{more}"), *level);
        }
        if changed && let Some(e) = error {
            self.notify(
                format!("guard settings: {e} (using the built-in ones)"),
                true,
            );
        }
    }

    fn agents(&self) -> &[Agent] {
        self.snapshot
            .as_ref()
            .map(|s| s.agents.as_slice())
            .unwrap_or_default()
    }

    fn selected(&self) -> Option<&Agent> {
        let idx = *self.view.get(self.table.selected()?)?;
        self.agents().get(idx)
    }

    fn history(&self, pid: u32) -> Vec<Sample> {
        self.tracked
            .get(&pid)
            .map(|t| t.history.iter().copied().collect())
            .unwrap_or_default()
    }

    /// The details pane grows by one line per listed sub-agent, and one for the guard.
    fn details_height(&self) -> u16 {
        if self.hub().is_some() {
            return DETAILS_HEIGHT;
        }
        let selected = self.selected();
        let subs = selected
            .and_then(|a| a.session.as_ref())
            .map_or(0, |s| s.subagents.len());
        let lines = subs.min(DETAILS_SUBAGENTS) + usize::from(subs > DETAILS_SUBAGENTS);
        let guard = selected.is_some_and(|a| !a.guard.is_empty());
        DETAILS_HEIGHT + lines as u16 + u16::from(guard)
    }

    /// Re-applies filter and sort, keeping the same agent selected.
    fn rebuild(&mut self) {
        let agents = self.agents();
        let mut refs: Vec<&Agent> = agents
            .iter()
            .filter(|a| self.filter.is_none_or(|k| a.kind == k))
            .collect();
        view::sort(&mut refs, self.sort);
        let order: Vec<u32> = refs.iter().map(|a| a.pid).collect();
        self.view = order
            .iter()
            .filter_map(|pid| agents.iter().position(|a| a.pid == *pid))
            .collect();

        let keep = self
            .selected_pid
            .and_then(|pid| order.iter().position(|p| *p == pid));
        let idx = match (keep, self.table.selected()) {
            (Some(i), _) => Some(i),
            (None, Some(i)) => Some(i.min(self.view.len().saturating_sub(1))),
            (None, None) => Some(0),
        };
        self.table.select(idx.filter(|_| !self.view.is_empty()));
        self.selected_pid = self.selected().map(|a| a.pid);
    }

    fn select(&mut self, idx: usize) {
        if self.view.is_empty() {
            return;
        }
        self.selected_hub = None;
        self.table.select(Some(idx.min(self.view.len() - 1)));
        self.selected_pid = self.selected().map(|a| a.pid);
    }

    /// The provider selected in the graph, if that is what the graph has selected.
    fn hub(&self) -> Option<AgentKind> {
        self.selected_hub.filter(|_| self.mode == Mode::Graph)
    }

    fn select_hub(&mut self, kind: AgentKind) {
        if self.selected_hub != Some(kind) {
            self.selected_hub = Some(kind);
            self.hub_opened = Instant::now();
        }
    }

    fn select_pid(&mut self, pid: u32) {
        if let Some(i) = self
            .view
            .iter()
            .position(|&idx| self.agents().get(idx).is_some_and(|a| a.pid == pid))
        {
            self.select(i);
        }
    }

    /// A click opens the web link under the pointer, or selects the agent (or graph provider)
    /// there; the wheel moves the selection like the arrow keys.
    fn mouse(&mut self, m: MouseEvent) {
        let step = match self.mode {
            Mode::Board | Mode::Office => self.grid_cols as isize,
            _ => 1,
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.click_link(&m) {
                    return;
                }
                let hit = self
                    .targets
                    .iter()
                    .find(|(r, _)| r.contains((m.column, m.row).into()))
                    .map(|(_, pick)| *pick);
                match hit {
                    Some(Pick::Provider(kind)) => self.select_hub(kind),
                    Some(Pick::Agent(pid)) => self.select_pid(pid),
                    None => {}
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let up = m.kind == MouseEventKind::ScrollUp;
                // In the logs, the wheel goes through the log of the column under the pointer.
                if self.mode == Mode::Logs {
                    let under = self
                        .targets
                        .iter()
                        .find(|(r, _)| r.contains((m.column, m.row).into()))
                        .map(|(_, pick)| *pick);
                    if let Some(Pick::Agent(pid)) = under {
                        self.select_pid(pid);
                    }
                }
                self.move_by(if up { -step } else { step });
            }
            MouseEventKind::ScrollLeft => self.move_side(-1),
            MouseEventKind::ScrollRight => self.move_side(1),
            _ => {}
        }
    }

    /// Opens the web link under the pointer in the browser, if there is one there.
    fn click_link(&mut self, m: &MouseEvent) -> bool {
        let at = (m.column, m.row).into();
        let Some(url) = self
            .links
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, url)| url.clone())
        else {
            return false;
        };
        self.open_link(&url);
        true
    }

    fn open_link(&mut self, url: &str) {
        match util::open_url(url) {
            Ok(()) => self.notify(format!("opened {}", util::one_line(url, 120)), false),
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    fn move_by(&mut self, delta: isize) {
        match self.mode {
            // In the logs, up and down go through the selected agent's log; the first and the
            // last are agents.
            Mode::Logs if delta.abs() < FAR => self.log_step(delta),
            // In the graph, the timeline and the logs, move in on-screen order (the graph's
            // providers included) rather than sort order.
            Mode::Graph | Mode::Timeline | Mode::Logs if !self.order.is_empty() => {
                self.step_order(delta)
            }
            // In lanes, up and down stay in the lane.
            Mode::Lanes if !self.lanes.is_empty() => self.lane_step(delta),
            _ => {
                let cur = self.table.selected().unwrap_or(0) as isize;
                self.select((cur + delta).max(0) as usize);
            }
        }
    }

    /// Right and left: in lanes to the next lane, elsewhere to the next agent.
    fn move_side(&mut self, delta: isize) {
        if self.mode == Mode::Lanes && !self.lanes.is_empty() {
            self.lane_side(delta);
        } else if self.mode == Mode::Logs && !self.order.is_empty() {
            self.step_order(delta);
        } else {
            self.move_by(delta);
        }
    }

    /// The agent (or graph provider) `delta` places along in on-screen order.
    fn step_order(&mut self, delta: isize) {
        let here = match self.hub() {
            Some(k) => Some(Pick::Provider(k)),
            None => self.selected_pid.map(Pick::Agent),
        };
        let cur = here
            .and_then(|h| self.order.iter().position(|p| *p == h))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.order.len() as isize - 1) as usize;
        match self.order[next] {
            Pick::Provider(k) => self.select_hub(k),
            Pick::Agent(pid) => self.select_pid(pid),
        }
    }

    /// In the logs, back through the selected agent's log (`delta` below 0) or forward again;
    /// past the newest it follows new steps as they come.
    fn log_step(&mut self, delta: isize) {
        let Some(a) = self.selected() else { return };
        let pid = a.pid;
        let log = match &a.session {
            Some(s) if !s.log.is_empty() => std::sync::Arc::clone(&s.log),
            _ => return,
        };
        let newest = log.len() - 1;
        let at = match self.log_anchor.get(&pid) {
            Some(seq) => log.iter().rposition(|e| e.seq <= *seq).unwrap_or(0),
            None => newest,
        };
        let next = (at as isize + delta).clamp(0, newest as isize) as usize;
        if next == newest {
            self.log_anchor.remove(&pid);
        } else {
            self.log_anchor.insert(pid, log[next].seq);
        }
    }

    /// Which lane the selected agent is in, and how far down.
    fn lane_spot(&self) -> Option<(usize, usize)> {
        let pid = self.selected_pid?;
        self.lanes
            .iter()
            .enumerate()
            .find_map(|(l, lane)| lane.iter().position(|p| *p == pid).map(|i| (l, i)))
    }

    /// Up or down the selected agent's lane.
    fn lane_step(&mut self, delta: isize) {
        let Some((l, i)) = self.lane_spot() else {
            return self.lane_first();
        };
        let lane = &self.lanes[l];
        let next = (i as isize + delta).clamp(0, lane.len() as isize - 1) as usize;
        let pid = lane[next];
        self.select_pid(pid);
    }

    /// To the next lane with agents in it, about as far down.
    fn lane_side(&mut self, delta: isize) {
        let Some((l, i)) = self.lane_spot() else {
            return self.lane_first();
        };
        let step = delta.signum();
        let mut k = l as isize + step;
        while let Some(lane) = usize::try_from(k).ok().and_then(|k| self.lanes.get(k)) {
            if let Some(&pid) = lane.get(i).or(lane.last()) {
                self.select_pid(pid);
                return;
            }
            k += step;
        }
    }

    fn lane_first(&mut self) {
        if let Some(&pid) = self.lanes.iter().find_map(|lane| lane.first()) {
            self.select_pid(pid);
        }
    }

    fn cycle_filter(&mut self) {
        let mut kinds: Vec<AgentKind> = self.agents().iter().map(|a| a.kind).collect();
        kinds.sort();
        kinds.dedup();
        self.filter = match self.filter {
            None => kinds.first().copied(),
            Some(cur) => kinds.iter().copied().find(|k| *k > cur),
        };
    }

    fn draw(&mut self, f: &mut Frame) {
        let t = self.started.elapsed().as_secs_f64();
        let area = f.area();
        f.render_widget(
            Block::new().style(Style::new().bg(theme::BG.c()).fg(theme::TEXT.c())),
            area,
        );
        self.departed.retain(|d| d.gone.elapsed() < EXIT_FADE);
        self.targets.clear();
        self.links.clear();

        let min_body = match self.mode {
            Mode::Board => board::CARD_HEIGHT,
            Mode::Lanes => lanes::MIN_HEIGHT,
            Mode::Office => office::DESKS.height,
            Mode::Graph => 14,
            Mode::Timeline => timeline::MIN_HEIGHT,
            Mode::Table => (self.view.len() as u16).clamp(1, 5) + 3,
            Mode::Logs => logs::MIN_HEIGHT,
            Mode::Tickets => 0,
        };
        // The Jira view shows its own details.
        let fits =
            self.mode != Mode::Tickets && area.height >= 2 + min_body + self.details_height();
        let details_height = if self.details && fits && self.selected().is_some() {
            self.details_height()
        } else {
            0
        };
        // On the board, cards take the rows they need and the overview fills the space down
        // to the details pane, which sits right above the footer.
        let avail = area.height.saturating_sub(2 + details_height);
        let cards = self.view.len() + self.departed.len();
        let body_height = match self.mode {
            Mode::Board if cards > 0 => {
                let needed =
                    cards.div_ceil(board::CARDS.columns(area.width.saturating_sub(2))) as u16;
                let rows = needed.min((avail / board::CARD_HEIGHT).max(1));
                // One extra line for the "more" marker when not every card fits.
                (rows * board::CARD_HEIGHT + u16::from(needed > rows)).min(avail)
            }
            _ => avail,
        };
        let [header, body, middle, details, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(body_height),
            Constraint::Min(0),
            Constraint::Length(details_height),
            Constraint::Length(1),
        ])
        .areas(area);

        let mode = self.mode.label();
        let clock = self
            .snapshot
            .as_ref()
            .map(|s| {
                s.taken_at
                    .with_timezone(&Local)
                    .format("%H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        let autopilot = if self.dispatcher.autopilot {
            "◉ autopilot · "
        } else {
            ""
        };
        let web = self
            .web
            .as_ref()
            .map(|w| format!("{} · ", w.label()))
            .unwrap_or_default();
        let newer = self
            .update
            .as_ref()
            .map(|u| format!("↑ {} out · ", u.version))
            .unwrap_or_default();
        board::draw_header(
            f.buffer_mut(),
            header,
            self.snapshot.as_ref().map(|s| s.agents.as_slice()),
            &format!("{newer}{web}{autopilot}{mode} · {clock}"),
            t,
        );
        match self.mode {
            Mode::Board => {
                self.draw_tiles(f, body, t);
                self.draw_overview(f, middle, t);
            }
            Mode::Lanes => self.draw_lanes(f, body, t),
            Mode::Office => self.draw_tiles(f, body, t),
            Mode::Graph => self.draw_graph(f, body, t),
            Mode::Timeline => self.draw_timeline(f, body, t),
            Mode::Table => self.draw_table(f, body, t),
            Mode::Logs => self.draw_logs(f, body, t),
            Mode::Tickets => {
                tickets::draw(f.buffer_mut(), body, &self.dispatcher, &self.tickets, t)
            }
        }
        if details_height > 0 {
            match self.hub() {
                Some(kind) => self.draw_usage(f, details, kind, t),
                None => {
                    let links = self.draw_details(f, details);
                    self.links.extend(links);
                }
            }
        }
        self.draw_footer(f, footer);
        // What the theme has drift through the empty space, behind what is on top of it.
        themes::decorate(f.buffer_mut(), header, &[body, middle], t);
        let mut keep = None;
        if let Some(p) = &mut self.preview {
            p.tick();
            let pid = p.pid;
            // Everything between the header and the footer.
            // A prompt being typed docks under it rather than over its last rows.
            let docked = if self.compose.is_some() { 3 } else { 0 };
            let zoom = Rect {
                y: area.y + 1,
                height: area.height.saturating_sub(2 + docked),
                ..area
            };
            let agent = self
                .snapshot
                .as_ref()
                .and_then(|s| s.agents.iter().find(|a| a.pid == pid));
            // It covers the details pane, whose links can't be clicked then.
            p.draw(f.buffer_mut(), zoom, agent, docked == 0, t);
            self.links.clear();
            // The agent's own colors stay as its tab has them.
            keep = Some(zoom.inner(Margin::new(1, 1)));
        }
        if let Some(c) = &self.compose {
            draw_compose(f, area, c, t);
        }
        if let Some(popup) = self.master.as_mut().filter(|m| m.shown) {
            let agents = self
                .snapshot
                .as_ref()
                .map(|s| s.agents.as_slice())
                .unwrap_or_default();
            popup.draw(f.buffer_mut(), area, agents, t);
        }
        if let Some(popup) = &self.guard {
            let error = self
                .snapshot
                .as_ref()
                .and_then(|s| s.guard_error.as_deref());
            popup.draw(f.buffer_mut(), area, self.agents(), error);
        }
        if let Some(e) = &self.filtering {
            e.draw(f.buffer_mut(), area, t);
        }
        if let Some(p) = &mut self.picker {
            p.tick();
            p.draw(f.buffer_mut(), area, t);
        }
        if let Some(w) = self.web.as_ref().filter(|w| w.shown) {
            w.draw(f.buffer_mut(), area, t);
        }
        if let Some(h) = &mut self.help {
            h.draw(f.buffer_mut(), area);
        }
        theme::finish_frame(f.buffer_mut(), keep);
    }

    fn fx(&self, pid: u32, index: usize) -> Fx {
        let Some(tr) = self.tracked.get(&pid) else {
            return Fx {
                appear: 1.0,
                flash: None,
                exited: None,
            };
        };
        let delay = if tr.intro { index as f32 * 0.07 } else { 0.0 };
        let appear = ((tr.first_seen.elapsed().as_secs_f32() - delay) / APPEAR).clamp(0.0, 1.0);
        let flash = tr
            .changed
            .map(|c| c.elapsed().as_secs_f32() / FLASH)
            .filter(|p| *p < 1.0);
        Fx {
            appear,
            flash,
            exited: None,
        }
    }

    /// The board's cards or the office's desks: a tile per agent in sort order, with agents
    /// that exited fading out where they were.
    fn draw_tiles(&mut self, f: &mut Frame, area: Rect, t: f64) {
        let Some(snapshot) = &self.snapshot else {
            scanning(f, area, t);
            return;
        };
        if self.view.is_empty() && self.departed.is_empty() {
            board::draw_empty(f.buffer_mut(), area, t);
            return;
        }
        type Draw = fn(&mut ratatui::buffer::Buffer, Rect, &Card, f64, chrono::DateTime<Utc>);
        let (tiles, draw): (board::Grid, Draw) = match self.mode {
            Mode::Office => (office::DESKS, office::draw_desk),
            _ => (board::CARDS, board::draw_card),
        };

        let grid = area.inner(Margin::new(1, 0));
        let cols = tiles.columns(grid.width);
        let rows = tiles.visible_rows(grid);
        self.grid_cols = cols;
        self.grid_rows = rows;

        // Live cards in display order, with exited agents fading out where they used to be.
        let mut order: Vec<Slot> = (0..self.view.len()).map(Slot::Live).collect();
        let mut departed: Vec<usize> = (0..self.departed.len()).collect();
        departed.sort_by_key(|&j| self.departed[j].slot);
        for j in departed {
            let at = self.departed[j].slot.min(order.len());
            order.insert(at, Slot::Gone(j));
        }
        let position = |live: usize| order.iter().position(|s| *s == Slot::Live(live));

        let total_rows = order.len().div_ceil(cols);
        if let Some(sel) = self.table.selected().and_then(position) {
            let r = sel / cols;
            if r < self.scroll {
                self.scroll = r;
            } else if r >= self.scroll + rows {
                self.scroll = r + 1 - rows;
            }
        }
        self.scroll = self.scroll.min(total_rows.saturating_sub(rows));

        let now = snapshot.taken_at.max(Utc::now());
        let selected = self.table.selected();
        for (pos, slot) in order.iter().enumerate() {
            let Some(rect) = tiles.rect(grid, cols, pos, self.scroll) else {
                continue;
            };
            match *slot {
                Slot::Live(i) => {
                    let a = &snapshot.agents[self.view[i]];
                    self.targets.push((rect, Pick::Agent(a.pid)));
                    let history = self.history(a.pid);
                    let card = Card {
                        agent: a,
                        history: &history,
                        selected: selected == Some(i),
                        fx: self.fx(a.pid, i),
                    };
                    draw(f.buffer_mut(), rect, &card, t, now);
                }
                Slot::Gone(j) => {
                    let d = &self.departed[j];
                    let progress = d.gone.elapsed().as_secs_f32() / EXIT_FADE.as_secs_f32();
                    let card = Card {
                        agent: &d.agent,
                        history: &d.history,
                        selected: false,
                        fx: Fx {
                            appear: 1.0,
                            flash: None,
                            exited: Some(progress),
                        },
                    };
                    draw(f.buffer_mut(), rect, &card, t, now);
                }
            }
        }

        let more = |up: bool| {
            Span::styled(
                if up { " ▲ more " } else { " ▼ more " },
                Style::new().fg(theme::MUTED.c()).bg(theme::FAINT.c()),
            )
        };
        if self.scroll > 0 {
            f.render_widget(
                Paragraph::new(more(true)).alignment(Alignment::Right),
                Rect { height: 1, ..area },
            );
        }
        if self.scroll + rows < total_rows {
            let y = grid.y + (rows as u16) * tiles.height;
            if y < area.bottom() {
                f.render_widget(
                    Paragraph::new(more(false)).alignment(Alignment::Right),
                    Rect {
                        y,
                        height: 1,
                        ..area
                    },
                );
            }
        }
    }

    /// The agents in view in sort order, for the layouts that draw them from nodes.
    fn nodes(&self) -> Vec<graph::Node<'_>> {
        let selected = self.selected_pid.filter(|_| self.hub().is_none());
        self.view
            .iter()
            .enumerate()
            .filter_map(|(i, &idx)| {
                let a = self.agents().get(idx)?;
                Some(graph::Node {
                    agent: a,
                    selected: selected == Some(a.pid),
                    fx: self.fx(a.pid, i),
                })
            })
            .collect()
    }

    fn draw_graph(&mut self, f: &mut Frame, area: Rect, t: f64) {
        if self.snapshot.is_none() {
            scanning(f, area, t);
            return;
        }
        if self.view.is_empty() {
            board::draw_empty(f.buffer_mut(), area, t);
            return;
        }
        let hub = self.hub();
        let nodes = self.nodes();
        let order = graph::draw(f.buffer_mut(), area, &nodes, hub, t);
        // The selected provider has no sessions left (or is filtered out).
        if hub.is_some_and(|k| {
            !order.is_empty() && !order.iter().any(|g| g.pick == Pick::Provider(k))
        }) {
            self.selected_hub = None;
        }
        self.targets = order.iter().map(|g| (g.area, g.pick)).collect();
        self.order = order.into_iter().map(|g| g.pick).collect();
    }

    fn draw_lanes(&mut self, f: &mut Frame, area: Rect, t: f64) {
        self.lanes.clear();
        let Some(snapshot) = &self.snapshot else {
            scanning(f, area, t);
            return;
        };
        if self.view.is_empty() {
            board::draw_empty(f.buffer_mut(), area, t);
            return;
        }
        let now = snapshot.taken_at.max(Utc::now());
        let mut scroll = self.lane_scroll;
        let drawn = lanes::draw(f.buffer_mut(), area, &self.nodes(), &mut scroll, t, now);
        self.lane_scroll = scroll;
        self.targets = drawn.targets;
        self.lanes = drawn.lanes;
        self.page = drawn.page;
    }

    fn draw_timeline(&mut self, f: &mut Frame, area: Rect, t: f64) {
        self.order.clear();
        let Some(snapshot) = &self.snapshot else {
            scanning(f, area, t);
            return;
        };
        if self.view.is_empty() {
            board::draw_empty(f.buffer_mut(), area, t);
            return;
        }
        let now = snapshot.taken_at.max(Utc::now());
        let mut scroll = self.timeline_scroll;
        let drawn = timeline::draw(f.buffer_mut(), area, &self.nodes(), &mut scroll, t, now);
        self.timeline_scroll = scroll;
        self.targets = drawn.targets;
        self.order = drawn.order.into_iter().map(Pick::Agent).collect();
        self.page = drawn.page;
    }

    fn draw_logs(&mut self, f: &mut Frame, area: Rect, t: f64) {
        self.order.clear();
        let Some(snapshot) = &self.snapshot else {
            scanning(f, area, t);
            return;
        };
        if self.view.is_empty() {
            board::draw_empty(f.buffer_mut(), area, t);
            return;
        }
        let now = snapshot.taken_at.max(Utc::now());
        // Agents that are gone don't keep where they were scrolled to.
        let here: HashSet<u32> = snapshot.agents.iter().map(|a| a.pid).collect();
        self.log_anchor.retain(|pid, _| here.contains(pid));
        let mut scroll = self.logs_scroll;
        let nodes = self.nodes();
        let drawn = logs::draw(
            f.buffer_mut(),
            area,
            &nodes,
            &self.log_anchor,
            &mut scroll,
            t,
            now,
        );
        self.logs_scroll = scroll;
        self.targets = drawn.targets;
        self.order = drawn.order.into_iter().map(Pick::Agent).collect();
    }

    /// Under the board: a lane of recent activity per agent, a feed of changes, and today's
    /// usage with totals.
    fn draw_overview(&mut self, f: &mut Frame, area: Rect, t: f64) {
        if area.height < 5 || self.view.is_empty() {
            return;
        }
        self.usage.poll();
        let targets = {
            let agents = self.agents();
            let lanes = self
                .view
                .iter()
                .filter_map(|&i| agents.get(i))
                .map(|a| overview::Lane {
                    agent: a,
                    history: self.history(a.pid),
                    selected: self.selected_pid == Some(a.pid),
                })
                .collect();
            let o = overview::Overview {
                lanes,
                events: &self.events,
                usage: self.usage.report(),
                reading: self.usage.busy(),
                agents,
                uptime: self.started.elapsed(),
            };
            overview::draw(f.buffer_mut(), area, &o, t)
        };
        self.targets.extend(targets);
    }

    fn draw_usage(&mut self, f: &mut Frame, area: Rect, kind: AgentKind, t: f64) {
        self.usage.poll();
        let report = self.usage.report();
        let pane = charts::Pane {
            kind,
            usage: report.and_then(|r| r.providers.get(&kind)),
            updated: report.map(|r| r.at),
            reading: self.usage.busy(),
            busy: self
                .agents()
                .iter()
                .any(|a| a.kind == kind && a.status == Status::Working),
            opened: self.hub_opened.elapsed().as_secs_f32(),
        };
        charts::draw(f.buffer_mut(), area, &pane, t);
    }

    fn draw_table(&mut self, f: &mut Frame, area: Rect, t: f64) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(theme::BORDER.c()));
        let Some(snapshot) = &self.snapshot else {
            f.render_widget(
                Paragraph::new("Scanning processes…")
                    .alignment(Alignment::Center)
                    .block(block),
                area,
            );
            return;
        };
        if self.view.is_empty() {
            f.render_widget(block, area);
            board::draw_empty(f.buffer_mut(), area.inner(Margin::new(1, 1)), t);
            return;
        }

        let now = snapshot.taken_at.max(Utc::now());
        // Inner width: borders and the highlight symbol take three columns.
        let layout = columns(area.width.saturating_sub(3));
        let header = Row::new(layout.cols.iter().map(|c| Cell::from(c.title()))).style(
            Style::new()
                .fg(theme::MUTED.c())
                .add_modifier(Modifier::BOLD),
        );
        let spinner = SPINNER[(t * 12.0) as usize % SPINNER.len()];
        let rows: Vec<Row> = self
            .view
            .iter()
            .map(|&i| {
                let a = &snapshot.agents[i];
                Row::new(
                    layout
                        .cols
                        .iter()
                        .map(|c| c.cell(a, now, spinner, layout.project)),
                )
            })
            .collect();
        let widths: Vec<Constraint> = layout
            .cols
            .iter()
            .map(|c| c.width(layout.project))
            .collect();
        let table = Table::new(rows, widths)
            .header(header)
            .block(block)
            .column_spacing(1)
            .row_highlight_style(
                Style::new()
                    .bg(theme::CARD_SELECTED.c())
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▌");
        f.render_stateful_widget(table, area, &mut self.table);
        // Rows start under the top border and the header line.
        let offset = self.table.offset();
        let rows = usize::from(area.height.saturating_sub(3));
        for (n, &idx) in self.view.iter().enumerate().skip(offset).take(rows) {
            let y = area.y + 2 + (n - offset) as u16;
            let row = Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
            self.targets
                .push((row, Pick::Agent(snapshot.agents[idx].pid)));
        }
    }

    /// Draws the selected agent's details, and gives where the web links in them are.
    /// The selected agent's details: in two columns where there is room, else as a list.
    fn draw_details(&self, f: &mut Frame, area: Rect) -> Vec<(Rect, String)> {
        let Some(a) = self.selected() else {
            return Vec::new();
        };
        if area.width >= DETAILS_COLUMNS {
            return self.draw_details_columns(f, area, a);
        }
        self.draw_details_list(f, area, a)
    }

    /// The details pane in two columns, each in sections under a heading: what the agent is
    /// doing and what was said last on the left; where it works, its model and its processes
    /// on the right.
    fn draw_details_columns(&self, f: &mut Frame, area: Rect, a: &Agent) -> Vec<(Rect, String)> {
        let now = Utc::now();
        let s = a.session.as_ref();
        let sc = theme::status(a.status);
        let ac = theme::agent(a.kind);
        let fg = |c: Rgb| Style::new().fg(c.c());

        // Its status, name and agent along the top; its pid and how long it has run, right.
        let version = s
            .and_then(|s| s.version.as_deref())
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        let (agent, host) = match &a.editor {
            Some(e) => (
                a.kind.display_name().trim_end_matches(" CLI"),
                format!(" in {}", e.name),
            ),
            None => (a.kind.display_name(), String::new()),
        };
        let mut title = vec![
            Span::raw(" "),
            Span::styled(
                format!(
                    " {} {} ",
                    a.status.symbol(),
                    a.status.label().to_uppercase()
                ),
                Style::new()
                    .fg(theme::INK.c())
                    .bg(sc.c())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} ", a.name()),
                fg(theme::TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("· {agent}{version}{host} "),
                fg(ac).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(since) = s.and_then(|s| s.turn_since) {
            title.push(Span::styled(
                format!(
                    "· {} for {} ",
                    a.status.label(),
                    util::fmt_duration(now - since)
                ),
                fg(theme::DIM),
            ));
        }
        let up = format!(
            " pid {} · up {} ",
            a.pid,
            util::fmt_duration(now - a.started_at)
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(Line::from(title))
            .title_top(Line::styled(up, fg(theme::DIM)).right_aligned())
            .border_style(fg(theme::BORDER.mix(ac, 0.4)));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let side = (inner.width * 2 / 5).clamp(40, 64);
        let [left, _, right] = Layout::horizontal([
            Constraint::Min(30),
            Constraint::Length(3),
            Constraint::Length(side),
        ])
        .areas(inner);
        let left = Rect {
            x: left.x + 1,
            width: left.width.saturating_sub(1),
            ..left
        };
        // A rule between the two.
        let x = left.right() + 1;
        for y in inner.top()..inner.bottom() {
            f.buffer_mut()[(x, y)]
                .set_char('│')
                .set_fg(rule_color(ac).c());
        }
        let story = self.details_story(a, left);
        let facts = self.details_facts(a, right);
        let known = known_urls(a);
        let mut links = line_links(&story, left, &known);
        links.extend(line_links(&facts, right, &known));
        f.render_widget(Paragraph::new(story), left);
        f.render_widget(Paragraph::new(facts), right);
        for (rect, _) in &links {
            preview::underline(f.buffer_mut(), *rect);
        }
        links
    }

    /// The left of the details pane: what it is on and what the guard flagged, the
    /// conversation's title with the last prompt and reply, and the sub-agents at work.
    fn details_story(&self, a: &Agent, area: Rect) -> Vec<Line<'static>> {
        let now = Utc::now();
        let width = usize::from(area.width);
        let s = a.session.as_ref();
        let sc = theme::status(a.status);
        let fg = |c: Rgb| Style::new().fg(c.c());
        let mut lines = vec![heading("NOW", area.width, theme::agent(a.kind))];
        // What it is on, or waits for; the title has a line of its own below.
        let told = a
            .detail
            .as_deref()
            .map(|d| util::one_line(d, 400))
            .filter(|d| !d.is_empty());
        let busy =
            Some(view::activity_cell(a)).filter(|t| !t.is_empty() && Some(t.as_str()) != a.title());
        let doing = match a.status {
            Status::Working => busy.or(told).unwrap_or_else(|| "working".into()),
            Status::Input => told.unwrap_or_else(|| "waits for your answer".into()),
            Status::Failed => told.unwrap_or_else(|| "its last turn failed".into()),
            Status::Waiting => busy.unwrap_or_else(|| "done: waits for your next prompt".into()),
            Status::Idle => busy.unwrap_or_else(|| "idle".into()),
            Status::Running => told.unwrap_or_else(|| "running".into()),
        };
        lines.push(Line::from(vec![
            Span::styled("▸ ", fg(sc)),
            Span::styled(
                util::truncate(&doing, width.saturating_sub(2)),
                fg(theme::TEXT.mix(sc, 0.3)),
            ),
        ]));
        if let (Some((worst, n)), Some(last)) = (guardview::summary(a), a.guard.last()) {
            let pill = format!(" ▲ {n} ");
            let ago = format!(" · {} ago", util::fmt_duration(now - last.at));
            let room = width.saturating_sub(pill.width() + ago.width() + 1);
            let what = util::truncate(
                &format!("{} · {}", last.why, util::one_line(&last.what, 300)),
                room,
            );
            lines.push(Line::from(vec![
                Span::styled(
                    pill,
                    Style::new()
                        .fg(theme::INK.c())
                        .bg(guardview::color(worst).c())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {what}"), fg(guardview::color(last.level))),
                Span::styled(ago, fg(theme::DIM)),
            ]));
        }

        // The sub-agents take their rows at the bottom; the conversation gets the rest.
        let subs = s.map(|s| s.subagents.as_slice()).unwrap_or_default();
        let sub_rows = if subs.is_empty() {
            0
        } else {
            1 + subs.len().min(DETAILS_SUBAGENTS) + usize::from(subs.len() > DETAILS_SUBAGENTS)
        };
        lines.push(heading("CONVERSATION", area.width, theme::agent(a.kind)));
        match s {
            Some(s) => {
                let title = s.title.as_deref().filter(|t| !t.trim().is_empty());
                lines.push(Line::from(Span::styled(
                    util::truncate(&util::one_line(title.unwrap_or("untitled"), 300), width),
                    match title {
                        Some(_) => fg(theme::TEXT).add_modifier(Modifier::BOLD),
                        None => fg(theme::DIM),
                    },
                )));
                let room = usize::from(area.height).saturating_sub(lines.len() + sub_rows);
                let asked = room.min(2).min(room.div_ceil(2));
                said(
                    &mut lines,
                    "you",
                    s.last_prompt.as_deref(),
                    width,
                    asked,
                    theme::TEXT,
                );
                said(
                    &mut lines,
                    a.kind.label(),
                    s.last_reply.as_deref(),
                    width,
                    room.saturating_sub(asked),
                    theme::MUTED,
                );
            }
            None => lines.push(Line::from(Span::styled(
                "no session data for this agent",
                fg(theme::DIM),
            ))),
        }
        if !subs.is_empty() {
            lines.push(heading("SUB-AGENTS", area.width, theme::agent(a.kind)));
            for (i, sub) in subs.iter().take(DETAILS_SUBAGENTS).enumerate() {
                let t = self.started.elapsed().as_secs_f64() + i as f64 * 0.37;
                let (symbol, color) = board::sub_icon(sub, theme::agent(a.kind), t);
                let mut spans = vec![
                    Span::styled(format!("{symbol} "), fg(color)),
                    Span::styled(
                        sub.name.clone(),
                        fg(theme::agent(a.kind)).add_modifier(Modifier::BOLD),
                    ),
                ];
                if let Some(task) = &sub.task {
                    spans.push(Span::styled(
                        format!("  {}", util::one_line(task, 50)),
                        fg(theme::MUTED),
                    ));
                }
                if let Some(act) = &sub.activity {
                    spans.push(Span::styled(
                        format!("  · {}", util::one_line(act, 90)),
                        fg(theme::TEXT.mix(color, 0.3)),
                    ));
                }
                if let Some(last) = sub.last_activity {
                    spans.push(Span::styled(
                        format!("  {} ago", util::fmt_duration(now - last)),
                        fg(theme::DIM),
                    ));
                }
                lines.push(Line::from(spans));
            }
            if subs.len() > DETAILS_SUBAGENTS {
                lines.push(Line::from(Span::styled(
                    format!("+{} more", subs.len() - DETAILS_SUBAGENTS),
                    fg(theme::DIM),
                )));
            }
        }
        lines
    }

    /// The right of the details pane: its folder, branch and session; its model and how full
    /// the context is; its CPU over time (in the colors of its status then), its processes
    /// and command. What doesn't fit is left out, the least needed first.
    fn details_facts(&self, a: &Agent, area: Rect) -> Vec<Line<'static>> {
        let now = Utc::now();
        let width = usize::from(area.width);
        let s = a.session.as_ref();
        let fg = |c: Rgb| Style::new().fg(c.c());
        let label = |l: &str| Span::styled(format!("{l:<8}"), fg(theme::DIM));
        let room = width.saturating_sub(8);
        // Each line with how much it is needed: 0 always stays, higher goes first.
        let mut rows: Vec<(u8, Line<'static>)> = Vec::new();

        rows.push((0, heading("WORKSPACE", area.width, theme::agent(a.kind))));
        let cwd = a
            .cwd
            .as_deref()
            .map(util::short_path)
            .unwrap_or_else(|| "?".into());
        rows.push((
            0,
            Line::from(vec![
                label("folder"),
                Span::styled(tail(&cwd, room), fg(theme::TEXT)),
            ]),
        ));
        let branch = s.and_then(|s| s.git_branch.as_deref());
        if branch.is_some() || a.editor.is_some() {
            let mut parts = Vec::new();
            if let Some(b) = branch {
                parts.push(Span::styled(
                    util::truncate(&format!("⌥ {b}"), room),
                    fg(theme::BRANCH),
                ));
            }
            if let Some(e) = &a.editor {
                parts.push(Span::styled(format!("  in {}", e.name), fg(theme::MUTED)));
            }
            let mut line = vec![label("branch")];
            line.extend(parts);
            rows.push((1, Line::from(line)));
        }
        if let Some(id) = s.and_then(|s| s.id.as_deref()) {
            rows.push((
                2,
                Line::from(vec![
                    label("session"),
                    Span::styled(util::truncate(id, room), fg(theme::MUTED)),
                ]),
            ));
        }

        rows.push((0, heading("MODEL", area.width, theme::agent(a.kind))));
        let mut model = vec![
            label("model"),
            Span::styled(
                util::truncate(
                    s.and_then(|s| s.model.as_deref()).unwrap_or("-"),
                    room.saturating_sub(12),
                ),
                fg(theme::TEXT),
            ),
        ];
        if !a.modes.is_empty() {
            model.push(Span::styled(
                format!(" · {}", a.modes.join(" · ")),
                fg(theme::MUTED),
            ));
        }
        rows.push((0, Line::from(model)));
        if let Some(s) = s {
            let mut context = vec![label("context")];
            if let Some(p) = s.context_percent() {
                context.extend(gauge(p, room.saturating_sub(14).clamp(6, 20)));
                context.push(Span::styled(format!(" {p:.0}%"), fg(theme::MUTED)));
            }
            if let Some(tok) = s.context_tokens {
                let lead = if context.len() > 1 { " · " } else { "" };
                context.push(Span::styled(
                    format!("{lead}{} tokens", util::fmt_tokens(tok)),
                    fg(theme::MUTED),
                ));
            }
            if context.len() > 1 {
                rows.push((1, Line::from(context)));
            }
            let mut spent = Vec::new();
            if let Some(tok) = s.total_tokens {
                spent.push(format!("{} total", util::fmt_tokens(tok)));
            }
            if let Some(c) = s.credits {
                spent.push(format!("{c:.2} credits"));
            }
            if !spent.is_empty() {
                rows.push((
                    3,
                    Line::from(vec![
                        label("tokens"),
                        Span::styled(spent.join(" · "), fg(theme::DIM)),
                    ]),
                ));
            }
        }

        rows.push((0, heading("PROCESS", area.width, theme::agent(a.kind))));
        // The CPU over the history kept, each bar in the color of the status it had then.
        let history = self.history(a.pid);
        let cpu_now = view::cpu_cell(a.cpu);
        let bars = room.saturating_sub(cpu_now.width() + 1).max(4);
        let recent: Vec<&Sample> = history
            .iter()
            .skip(history.len().saturating_sub(bars))
            .collect();
        let max = recent.iter().map(|smp| smp.cpu).fold(10.0_f32, f32::max);
        let mut cpu = vec![label("cpu")];
        cpu.extend(recent.iter().map(|smp| {
            let level = (smp.cpu / max).clamp(0.0, 1.0);
            Span::styled(
                SPARK[((level * 7.0).round() as usize).min(7)],
                fg(theme::status(smp.status).mix(theme::FAINT, 0.45 - level * 0.45)),
            )
        }));
        cpu.push(Span::styled(format!(" {cpu_now}"), fg(theme::MUTED)));
        rows.push((0, Line::from(cpu)));
        let mut procs = format!("{} · mem {}", a.process_count, util::fmt_bytes(a.memory));
        if let Some(c) = a.children.first() {
            procs.push_str(&format!(
                " · newest {} ({} ago)",
                util::one_line(&c.command, 80),
                util::fmt_duration(now - c.started_at)
            ));
        }
        rows.push((
            1,
            Line::from(vec![
                label("procs"),
                Span::styled(util::truncate(&procs, room), fg(theme::TEXT)),
            ]),
        ));
        rows.push((
            2,
            Line::from(vec![
                label("cmd"),
                Span::styled(util::truncate(&a.command, room), fg(theme::DIM)),
            ]),
        ));

        // Leaves out the least needed lines until the rest fit.
        let height = usize::from(area.height);
        while rows.len() > height {
            let Some(worst) = rows.iter().map(|(need, _)| *need).max().filter(|w| *w > 0) else {
                break;
            };
            let at = rows
                .iter()
                .rposition(|(need, _)| *need == worst)
                .unwrap_or(0);
            rows.remove(at);
        }
        rows.into_iter().map(|(_, line)| line).collect()
    }

    /// The details pane as one list, for a narrow screen.
    fn draw_details_list(&self, f: &mut Frame, area: Rect, a: &Agent) -> Vec<(Rect, String)> {
        let now = Utc::now();
        let s = a.session.as_ref();
        let sc = theme::status(a.status);
        let fg = |c: Rgb| Style::new().fg(c.c());
        let label = |l: &str| Span::styled(format!("{l:<10}"), fg(theme::DIM));
        let mut lines: Vec<Line> = Vec::new();

        let cwd = a
            .cwd
            .as_deref()
            .map(util::short_path)
            .unwrap_or_else(|| "?".into());
        let mut first = vec![label("cwd"), Span::styled(cwd, fg(theme::TEXT))];
        if let Some(branch) = s.and_then(|s| s.git_branch.as_deref()) {
            first.push(Span::styled(format!("   ⌥ {branch}"), fg(theme::BRANCH)));
        }
        lines.push(Line::from(first));

        let mut status = vec![
            label("status"),
            Span::styled(
                format!(" {} {} ", a.status.symbol(), a.status.label()),
                Style::new()
                    .fg(theme::INK.c())
                    .bg(sc.c())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(d) = &a.detail {
            status.push(Span::styled(
                format!("  {}", util::one_line(d, 200)),
                fg(theme::TEXT.mix(sc, 0.3)),
            ));
        }
        if let Some(since) = s.and_then(|s| s.turn_since) {
            status.push(Span::styled(
                format!("  for {}", util::fmt_duration(now - since)),
                fg(theme::DIM),
            ));
        }
        lines.push(Line::from(status));

        // The guard: how many findings, and the latest.
        if let (Some((worst, n)), Some(last)) = (guardview::summary(a), a.guard.last()) {
            let c = guardview::color(worst);
            let mut row = vec![
                label("guard"),
                Span::styled(
                    format!(" ▲ {n} "),
                    Style::new()
                        .fg(theme::INK.c())
                        .bg(c.c())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", last.why),
                    fg(guardview::color(last.level)).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" · {}", util::one_line(&last.what, 160)),
                    fg(theme::TEXT),
                ),
                Span::styled(
                    format!("  {} ago", util::fmt_duration(now - last.at)),
                    fg(theme::DIM),
                ),
            ];
            if n > 1 {
                row.push(Span::styled("   ! lists them all", fg(theme::DIM)));
            }
            lines.push(Line::from(row));
        }

        if let Some(s) = s {
            let mut session = vec![
                label("session"),
                Span::styled(s.id.clone().unwrap_or_else(|| "-".into()), fg(theme::MUTED)),
            ];
            if let Some(p) = &s.log_path {
                session.push(Span::styled(
                    format!("   {}", util::short_path(p)),
                    fg(theme::DIM),
                ));
            }
            lines.push(Line::from(session));
            let text = |l: &str, v: Option<&str>, c: Rgb, bold: bool| {
                let style = if bold {
                    fg(c).add_modifier(Modifier::BOLD)
                } else {
                    fg(c)
                };
                Line::from(vec![
                    label(l),
                    Span::styled(
                        v.map(|v| util::one_line(v, 300))
                            .unwrap_or_else(|| "-".into()),
                        style,
                    ),
                ])
            };
            lines.push(text(
                "title",
                s.title.as_deref().filter(|t| !t.trim().is_empty()),
                theme::TEXT,
                true,
            ));
            lines.push(text("prompt", s.last_prompt.as_deref(), theme::TEXT, false));
            lines.push(text("reply", s.last_reply.as_deref(), theme::MUTED, false));

            let mut usage = vec![
                label("model"),
                Span::styled(
                    s.model.clone().unwrap_or_else(|| "-".into()),
                    fg(theme::TEXT),
                ),
            ];
            if let Some(p) = s.context_percent() {
                usage.push(Span::styled("   context ", fg(theme::DIM)));
                usage.extend(gauge(p, 20));
                usage.push(Span::styled(format!(" {p:.0}%"), fg(theme::MUTED)));
            }
            if let Some(tok) = s.context_tokens {
                usage.push(Span::styled(
                    format!("   {} tokens in context", util::fmt_tokens(tok)),
                    fg(theme::MUTED),
                ));
            }
            if let Some(tok) = s.total_tokens {
                usage.push(Span::styled(
                    format!("   {} total", util::fmt_tokens(tok)),
                    fg(theme::DIM),
                ));
            }
            if let Some(c) = s.credits {
                usage.push(Span::styled(format!("   {c:.2} credits"), fg(theme::DIM)));
            }
            if !a.modes.is_empty() {
                usage.push(Span::styled("   mode ", fg(theme::DIM)));
                usage.push(Span::styled(a.modes.join(" · "), fg(theme::MUTED)));
            }
            lines.push(Line::from(usage));
        } else {
            lines.push(Line::from(vec![
                label("session"),
                Span::styled("no session data for this agent", fg(theme::DIM)),
            ]));
        }

        // Sub-agents: what each helper is doing.
        let subs = s.map(|s| s.subagents.as_slice()).unwrap_or_default();
        for (i, sub) in subs.iter().take(DETAILS_SUBAGENTS).enumerate() {
            let t = self.started.elapsed().as_secs_f64() + i as f64 * 0.37;
            let (symbol, color) = board::sub_icon(sub, theme::agent(a.kind), t);
            let mut spans = vec![
                label(if i == 0 { "subagents" } else { "" }),
                Span::styled(format!("{symbol} "), fg(color)),
                Span::styled(
                    sub.name.clone(),
                    fg(theme::agent(a.kind)).add_modifier(Modifier::BOLD),
                ),
            ];
            if let Some(task) = &sub.task {
                spans.push(Span::styled(
                    format!("  {}", util::one_line(task, 50)),
                    fg(theme::MUTED),
                ));
            }
            if let Some(act) = &sub.activity {
                spans.push(Span::styled(
                    format!("  · {}", util::one_line(act, 90)),
                    fg(theme::TEXT.mix(color, 0.3)),
                ));
            }
            if let Some(last) = sub.last_activity {
                spans.push(Span::styled(
                    format!("  {} ago", util::fmt_duration(now - last)),
                    fg(theme::DIM),
                ));
            }
            lines.push(Line::from(spans));
        }
        if subs.len() > DETAILS_SUBAGENTS {
            lines.push(Line::from(vec![
                label(""),
                Span::styled(
                    format!("+{} more", subs.len() - DETAILS_SUBAGENTS),
                    fg(theme::DIM),
                ),
            ]));
        }

        // CPU sparkline and status timeline over the recorded history.
        let history = self.history(a.pid);
        let width = usize::from(area.width.saturating_sub(40)).clamp(10, 60);
        let recent: Vec<&Sample> = history
            .iter()
            .rev()
            .take(width)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let max = recent.iter().map(|s| s.cpu).fold(10.0_f32, f32::max);
        let mut trend = vec![label("history")];
        trend.extend(recent.iter().map(|smp| {
            let level = (smp.cpu / max).clamp(0.0, 1.0);
            Span::styled(
                SPARK[((level * 7.0).round() as usize).min(7)],
                fg(theme::FAINT.mix(sc, 0.35 + level * 0.65)),
            )
        }));
        trend.push(Span::styled("  cpu   ", fg(theme::DIM)));
        trend.extend(
            recent
                .iter()
                .map(|smp| Span::styled("▮", fg(theme::status(smp.status)))),
        );
        trend.push(Span::styled("  status", fg(theme::DIM)));
        lines.push(Line::from(trend));

        let mut procs = vec![
            label("procs"),
            Span::styled(
                format!(
                    "{} · cpu {} · mem {}",
                    a.process_count,
                    view::cpu_cell(a.cpu),
                    util::fmt_bytes(a.memory)
                ),
                fg(theme::TEXT),
            ),
        ];
        if let Some(c) = a.children.first() {
            procs.push(Span::styled(
                format!(
                    "   newest: {} ({} ago, pid {})",
                    util::one_line(&c.command, 120),
                    util::fmt_duration(now - c.started_at),
                    c.pid
                ),
                fg(theme::DIM),
            ));
        }
        lines.push(Line::from(procs));
        lines.push(Line::from(vec![
            label("cmd"),
            Span::styled(a.command.clone(), fg(theme::DIM)),
        ]));

        let version = s
            .and_then(|s| s.version.as_deref())
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        let named = a
            .label
            .as_deref()
            .map(|n| format!(" {n} ·"))
            .unwrap_or_default();
        // In an editor it isn't the CLI that runs: "Codex in VS Code".
        let (agent, host) = match &a.editor {
            Some(e) => (
                a.kind.display_name().trim_end_matches(" CLI"),
                format!(" in {}", e.name),
            ),
            None => (a.kind.display_name(), String::new()),
        };
        let title = Span::styled(
            format!(
                "{named} {agent}{version}{host} · pid {} · up {} ",
                a.pid,
                util::fmt_duration(now - a.started_at)
            ),
            fg(theme::agent(a.kind)).add_modifier(Modifier::BOLD),
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(title)
            .border_style(fg(theme::BORDER.mix(theme::agent(a.kind), 0.4)));
        let links = line_links(&lines, block.inner(area), &known_urls(a));
        f.render_widget(Paragraph::new(lines).block(block), area);
        for (rect, _) in &links {
            preview::underline(f.buffer_mut(), *rect);
        }
        links
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        if let Some(t) = self.toast.as_ref().filter(|t| t.at.elapsed() < TOAST) {
            let (symbol, color) = match t.tone {
                Tone::Error => ("✕", theme::status(Status::Failed)),
                Tone::Ok => ("✓", theme::status(Status::Working)),
                Tone::Guard(level) => ("▲", guardview::color(level)),
            };
            let line = Line::from(vec![
                Span::styled(
                    format!(" {symbol} "),
                    Style::new().fg(theme::INK.c()).bg(color.c()),
                ),
                Span::styled(format!(" {}", t.text), Style::new().fg(color.c())),
            ]);
            f.render_widget(Paragraph::new(line), area);
            return;
        }
        let key = |k: &str| {
            Span::styled(
                format!(" {k} "),
                Style::new().fg(theme::TEXT.c()).bg(theme::FAINT.c()),
            )
        };
        let text = |t: &str| Span::styled(format!(" {t}  "), Style::new().fg(theme::MUTED.c()));
        if self.mode == Mode::Tickets {
            let spans = vec![
                key("q"),
                text("quit"),
                key("?"),
                text("help"),
                key("↑↓"),
                text("ticket"),
                key("←→"),
                text("agent"),
                key("enter"),
                text("assign"),
                key("f"),
                text("filter"),
                key("a"),
                text("autopilot"),
                key("o"),
                text("open in Jira"),
                key("r"),
                text("refresh"),
                key("t"),
                text("back"),
            ];
            f.render_widget(Paragraph::new(Line::from(spans)), area);
            return;
        }
        let filter = self.filter.map(|k| k.label()).unwrap_or("all");
        let other = self.mode.step(1).label();
        // In the logs, left and right go to another agent, up and down through its log.
        let (arrows, moves) = if self.mode == Mode::Logs {
            ("←→ ↑↓", "agent, its log")
        } else {
            ("←↑↓→", "select")
        };
        let spans = vec![
            key("q"),
            text("quit"),
            key("?"),
            text("help"),
            key(arrows),
            text(moves),
            key("p"),
            text("prompt"),
            key("m"),
            text("master"),
            key("!"),
            text("guard"),
            key("z"),
            text("zoom"),
            key("o"),
            text("go to tab"),
            key("e"),
            text("rename"),
            key("w"),
            text(if self.web.is_some() { "web: on" } else { "web" }),
            key("n"),
            text("new"),
            key("t"),
            text("jira"),
            key("enter"),
            text(if self.hub().is_some() {
                "usage"
            } else {
                "details"
            }),
            key("v"),
            text(other),
            key("s"),
            text(&format!("sort: {}", self.sort.label())),
            key("f"),
            text(&format!("filter: {filter}")),
            key("a"),
            text(&format!("mascots: {}", sprites::set().label())),
            key("c"),
            text(&format!("theme: {}", themes::current().label())),
            key("r"),
            text("refresh"),
        ];
        let line = Line::from(spans);
        let used = line.width();
        f.render_widget(Paragraph::new(line), area);
        let hint = format!("idle after {} ", util::fmt_duration(self.opts.idle_after));
        if used + hint.len() + 2 <= area.width as usize {
            f.render_widget(
                Paragraph::new(hint)
                    .alignment(Alignment::Right)
                    .style(Style::new().fg(theme::DIM.c())),
                area,
            );
        }
    }
}

/// Where the web links in some lines land on screen, drawn one line per row from the top of
/// `inner`. A link cut short in the text (`…`, or masked) opens whole when one of the
/// texts it came from (`known`) has it.
fn line_links(lines: &[Line], inner: Rect, known: &[String]) -> Vec<(Rect, String)> {
    let mut out = Vec::new();
    for (row, line) in lines.iter().enumerate().take(usize::from(inner.height)) {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        for r in util::find_urls(&text) {
            let x = inner.x.saturating_add(text[..r.start].width() as u16);
            if x >= inner.right() {
                continue;
            }
            let width = (text[r.clone()].width() as u16).min(inner.right() - x);
            let shown = &text[r.clone()];
            let cut = text[r.end..].starts_with('…') || shown.contains("***");
            let prefix = shown.split("***").next().unwrap_or(shown);
            let url = known
                .iter()
                .filter(|_| cut)
                .find(|k| k.starts_with(prefix))
                .cloned()
                .unwrap_or_else(|| shown.to_owned());
            out.push((Rect::new(x, inner.y + row as u16, width, 1), url));
        }
    }
    out
}

/// A section's heading in the details pane, in the agent's color, with a rule to the end of
/// its column.
fn heading(name: &str, width: u16, accent: Rgb) -> Line<'static> {
    let rule = usize::from(width).saturating_sub(name.width() + 1);
    Line::from(vec![
        Span::styled(
            name.to_owned(),
            Style::new()
                .fg(accent.mix(theme::MUTED, 0.35).c())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", "─".repeat(rule)),
            Style::new().fg(rule_color(accent).c()),
        ),
    ])
}

/// The rules between the details pane's sections and columns.
fn rule_color(accent: Rgb) -> Rgb {
    theme::BORDER.mix(accent, 0.3)
}

/// What one side said last, after a label, wrapped onto at most `rows` lines (the last one
/// marked when it is cut).
fn said(
    lines: &mut Vec<Line<'static>>,
    who: &str,
    text: Option<&str>,
    width: usize,
    rows: usize,
    color: Rgb,
) {
    if rows == 0 {
        return;
    }
    let label = |l: &str| {
        Span::styled(
            format!("{:<8}", util::truncate(l, 7)),
            Style::new().fg(theme::DIM.c()),
        )
    };
    let text = text
        .map(|t| util::one_line(t, 1200))
        .filter(|t| !t.is_empty());
    let Some(text) = text else {
        lines.push(Line::from(vec![
            label(who),
            Span::styled("-", Style::new().fg(theme::DIM.c())),
        ]));
        return;
    };
    let wrapped = util::wrap(&text, width.saturating_sub(8));
    let cut = wrapped.len() > rows;
    for (i, l) in wrapped.into_iter().take(rows).enumerate() {
        let l = if cut && i == rows - 1 {
            util::truncate(&format!("{l} …"), width.saturating_sub(8))
        } else {
            l
        };
        lines.push(Line::from(vec![
            label(if i == 0 { who } else { "" }),
            Span::styled(l, Style::new().fg(color.c())),
        ]));
    }
}

/// The end of `text` that fits in `width` columns, marked when the start is left off: what
/// tells one folder from another is at its end.
fn tail(text: &str, width: usize) -> String {
    if text.width() <= width || width == 0 {
        return text.to_owned();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for c in text.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > width {
            break;
        }
        kept.push(c);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// The web links in what the details pane shows of an agent, whole.
fn known_urls(a: &Agent) -> Vec<String> {
    let mut texts: Vec<&str> = vec![a.command.as_str()];
    texts.extend(a.detail.as_deref());
    if let Some(s) = &a.session {
        texts.extend(
            [&s.title, &s.last_prompt, &s.last_reply]
                .into_iter()
                .filter_map(|t| t.as_deref()),
        );
        for sub in &s.subagents {
            texts.extend(sub.task.as_deref());
            texts.extend(sub.activity.as_deref());
        }
    }
    texts.extend(a.children.iter().map(|c| c.command.as_str()));
    texts.extend(a.guard.iter().map(|f| f.what.as_str()));
    texts
        .iter()
        .flat_map(|t| util::find_urls(t).into_iter().map(|r| t[r].to_owned()))
        .collect()
}

/// Before the first snapshot: a line in the middle of the layout.
fn scanning(f: &mut Frame, area: Rect, t: f64) {
    let msg = format!("{} scanning processes…", board::spinner(t));
    let p = Paragraph::new(msg)
        .alignment(Alignment::Center)
        .style(Style::new().fg(theme::MUTED.c()));
    let line = Rect {
        y: area.y + area.height / 2,
        height: 1,
        ..area
    };
    f.render_widget(p, line);
}

/// The prompt box, docked above the footer.
fn draw_compose(f: &mut Frame, screen: Rect, c: &Compose, t: f64) {
    if screen.height < 5 || screen.width < 20 {
        return;
    }
    let area = Rect {
        x: screen.x,
        y: screen.bottom() - 4,
        width: screen.width,
        height: 3,
    };
    let accent = theme::status(Status::Waiting);
    let (title, hints) = match c.purpose {
        Purpose::Prompt => (
            format!(" ✎ prompt for {} ", c.who),
            " enter send · esc cancel · ctrl-u clear ",
        ),
        Purpose::Rename { .. } => (
            format!(" ✎ name for {} ", c.who),
            " enter save · empty: no name · esc cancel · ctrl-u clear ",
        ),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(accent.c()).bg(theme::CARD_SELECTED.c()))
        .style(Style::new().bg(theme::CARD_SELECTED.c()))
        .title(Span::styled(
            title,
            Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::from(Span::styled(hints, Style::new().fg(theme::DIM.c()))).right_aligned(),
        );
    f.render_widget(Clear, area);
    let inner = block.inner(area);
    f.render_widget(block, area);

    // Keep the cursor in view: show the tail of long prompts.
    let before: String = c.text.chars().take(c.cursor).collect();
    let after: String = c.text.chars().skip(c.cursor).collect();
    let room = usize::from(inner.width.saturating_sub(4));
    let mut head = before.clone();
    while head.width() > room {
        head.remove(0);
    }
    let blink = (t * 2.0) as i64 % 2 == 0;
    let cursor_char = after
        .chars()
        .next()
        .map(String::from)
        .unwrap_or_else(|| " ".into());
    let rest: String = after.chars().skip(1).collect();
    let cursor_style = if blink {
        Style::new().fg(theme::INK.c()).bg(accent.c())
    } else {
        Style::new().fg(theme::TEXT.c())
    };
    let line = Line::from(vec![
        Span::styled(
            " › ",
            Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(head, Style::new().fg(theme::TEXT.c())),
        Span::styled(cursor_char, cursor_style),
        Span::styled(rest, Style::new().fg(theme::TEXT.c())),
    ]);
    f.render_widget(Paragraph::new(line), inner);
}

/// `━━━━────` colored from green to red as it fills.
fn gauge(pct: f64, segments: usize) -> Vec<Span<'static>> {
    let filled = ((pct / 100.0 * segments as f64).round() as usize).min(segments);
    (0..segments)
        .map(|i| {
            if i < filled {
                let x = i as f32 / segments as f32;
                let color = Rgb(74, 222, 128)
                    .mix(Rgb(250, 204, 21), (x / 0.6).min(1.0))
                    .mix(Rgb(248, 113, 113), ((x - 0.6) / 0.3).clamp(0.0, 1.0));
                Span::styled("━", Style::new().fg(color.c()))
            } else {
                Span::styled("─", Style::new().fg(theme::FAINT.c()))
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Status,
    Agent,
    Project,
    Last,
    Model,
    Ctx,
    Uptime,
    Cpu,
    Mem,
    Pid,
    Activity,
}

struct Columns {
    cols: Vec<Col>,
    project: u16,
}

/// Columns that fit `width`; the least useful are dropped first.
fn columns(width: u16) -> Columns {
    use Col::*;
    let project = if width >= 140 { 24 } else { 18 };
    let mut cols = vec![
        Status, Agent, Project, Last, Model, Ctx, Uptime, Cpu, Mem, Pid, Activity,
    ];
    let fixed = |cols: &[Col]| -> u16 {
        cols.iter()
            .map(|c| match c.width(project) {
                Constraint::Length(n) => n + 1,
                _ => 0,
            })
            .sum()
    };
    for victim in [Mem, Pid, Uptime, Cpu, Model, Ctx, Last] {
        if fixed(&cols) + 28 <= width {
            break;
        }
        cols.retain(|c| *c != victim);
    }
    Columns { cols, project }
}

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Status => "  STATUS",
            Col::Agent => "AGENT",
            Col::Project => "NAME",
            Col::Last => "LAST",
            Col::Model => "MODEL",
            Col::Ctx => "CTX",
            Col::Uptime => "UP",
            Col::Cpu => "CPU",
            Col::Mem => "MEM",
            Col::Pid => "PID",
            Col::Activity => "ACTIVITY",
        }
    }

    fn width(self, project: u16) -> Constraint {
        match self {
            Col::Status => Constraint::Length(10),
            Col::Agent => Constraint::Length(7),
            Col::Project => Constraint::Length(project),
            Col::Last => Constraint::Length(6),
            Col::Model => Constraint::Length(16),
            Col::Ctx => Constraint::Length(5),
            Col::Uptime => Constraint::Length(6),
            Col::Cpu => Constraint::Length(5),
            Col::Mem => Constraint::Length(5),
            Col::Pid => Constraint::Length(6),
            Col::Activity => Constraint::Min(20),
        }
    }

    fn cell<'a>(
        self,
        a: &'a Agent,
        now: chrono::DateTime<Utc>,
        spinner: &'a str,
        project: u16,
    ) -> Cell<'a> {
        let fg = |c: Rgb| Style::new().fg(c.c());
        match self {
            Col::Status => {
                let symbol = if a.status == Status::Working {
                    spinner
                } else {
                    a.status.symbol()
                };
                Cell::from(format!(" {symbol} {}", a.status.label())).style(status_style(a.status))
            }
            Col::Agent => Cell::from(a.kind.label()).style(fg(theme::agent(a.kind))),
            Col::Project => {
                Cell::from(util::truncate(a.name(), project as usize)).style(fg(theme::TEXT))
            }
            Col::Last => Cell::from(view::last_cell(a, now)).style(fg(theme::TEXT)),
            Col::Model => {
                Cell::from(util::truncate(&view::model_cell(a), 16)).style(fg(theme::MUTED))
            }
            Col::Ctx => Cell::from(view::ctx_cell(a)).style(fg(theme::TEXT)),
            Col::Uptime => Cell::from(view::uptime_cell(a, now)).style(fg(theme::MUTED)),
            Col::Cpu => Cell::from(view::cpu_cell(a.cpu)).style(fg(theme::MUTED)),
            Col::Mem => Cell::from(util::fmt_bytes(a.memory)).style(fg(theme::MUTED)),
            Col::Pid => Cell::from(a.pid.to_string()).style(fg(theme::DIM)),
            Col::Activity => {
                let color = match a.status {
                    Status::Input | Status::Failed => theme::status(a.status),
                    Status::Working => theme::TEXT,
                    _ => theme::MUTED,
                };
                let mut spans = Vec::new();
                if let Some((level, n)) = guardview::summary(a) {
                    spans.push(Span::styled(
                        format!("▲{n} "),
                        fg(guardview::color(level)).add_modifier(Modifier::BOLD),
                    ));
                }
                spans.push(Span::styled(view::activity_cell(a), fg(color)));
                Cell::from(Line::from(spans))
            }
        }
    }
}

fn status_style(s: Status) -> Style {
    let style = Style::new().fg(theme::status(s).c());
    match s {
        Status::Input | Status::Waiting | Status::Failed => style.add_modifier(Modifier::BOLD),
        _ => style,
    }
}
