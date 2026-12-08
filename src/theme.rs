//! Colors and color effects.
//!
//! Everything is drawn in RGB so effects (fades, pulses, flashes) can blend colors. On
//! terminals without truecolor the finished frame is mapped to the xterm 256-color palette.

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::model::{AgentKind, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn c(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }

    /// Linear blend: `t = 0` is `self`, `t = 1` is `other`.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }

    pub fn gray(self) -> Rgb {
        let l = (0.299 * f32::from(self.0) + 0.587 * f32::from(self.1) + 0.114 * f32::from(self.2))
            .round() as u8;
        Rgb(l, l, l)
    }

    /// `#rrggbb`, for the web view.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

pub const BG: Rgb = Rgb(11, 13, 19);
pub const CARD: Rgb = Rgb(19, 23, 32);
pub const CARD_SELECTED: Rgb = Rgb(28, 34, 49);
pub const BORDER: Rgb = Rgb(44, 51, 67);
pub const TEXT: Rgb = Rgb(228, 231, 238);
pub const MUTED: Rgb = Rgb(152, 160, 178);
pub const DIM: Rgb = Rgb(98, 106, 122);
pub const FAINT: Rgb = Rgb(56, 63, 78);
pub const WHITE: Rgb = Rgb(255, 255, 255);
/// Text drawn on colored badges.
pub const INK: Rgb = Rgb(10, 12, 18);
pub const BRANCH: Rgb = Rgb(103, 232, 249);

/// The accents for titles and highlights, from the theme in use (by default teal → violet →
/// pink).
pub fn accents() -> [Rgb; 3] {
    crate::themes::accents()
}

pub fn status(s: Status) -> Rgb {
    match s {
        Status::Input => Rgb(244, 114, 182),
        Status::Waiting => Rgb(250, 204, 21),
        Status::Failed => Rgb(248, 113, 113),
        Status::Working => Rgb(74, 222, 128),
        Status::Idle => Rgb(100, 116, 139),
        Status::Running => Rgb(148, 163, 184),
    }
}

pub fn agent(k: AgentKind) -> Rgb {
    match k {
        AgentKind::Claude => Rgb(217, 119, 87),
        AgentKind::Codex => Rgb(45, 212, 191),
        AgentKind::Kiro => Rgb(167, 139, 250),
        AgentKind::Gemini => Rgb(96, 145, 250),
        AgentKind::Antigravity => Rgb(125, 211, 252),
        AgentKind::OpenCode => Rgb(234, 179, 8),
        AgentKind::Copilot => Rgb(212, 212, 216),
        AgentKind::CursorAgent => Rgb(228, 228, 231),
        AgentKind::Aider => Rgb(34, 197, 94),
        AgentKind::Amp => Rgb(249, 115, 22),
        AgentKind::Qwen => Rgb(139, 92, 246),
        AgentKind::Crush => Rgb(236, 72, 153),
        AgentKind::Droid => Rgb(251, 146, 60),
    }
}

/// Color along the accents for `t` in 0..=1.
pub fn gradient(t: f32) -> Rgb {
    let stops = accents();
    let t = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = (t.floor() as usize).min(stops.len() - 2);
    stops[i].mix(stops[i + 1], t - i as f32)
}

/// 0..1 sine wave with the given period in seconds.
pub fn pulse(t: f64, period: f64) -> f32 {
    ((t / period * std::f64::consts::TAU).sin() * 0.5 + 0.5) as f32
}

pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

static TRUECOLOR: AtomicBool = AtomicBool::new(true);

/// Decides once whether the terminal renders 24-bit color (`COLORTERM=truecolor` forces it).
pub fn init() {
    let var = |k: &str| std::env::var(k).unwrap_or_default().to_ascii_lowercase();
    let colorterm = var("COLORTERM");
    let program = var("TERM_PROGRAM");
    let term = var("TERM");
    let known = [
        "iterm.app",
        "wezterm",
        "ghostty",
        "vscode",
        "warpterminal",
        "hyper",
        "tabby",
        "rio",
        "zed",
    ];
    let truecolor = colorterm.contains("truecolor")
        || colorterm.contains("24bit")
        || known.contains(&program.as_str())
        || ["kitty", "alacritty", "ghostty", "wezterm", "direct"]
            .iter()
            .any(|t| term.contains(t));
    TRUECOLOR.store(truecolor, Ordering::Relaxed);
}

/// Last step of every frame: the theme's colors (except in `keep`, a zoomed tab showing an
/// agent's own colors), then RGB mapped to the 256-color palette when needed.
pub fn finish_frame(buf: &mut Buffer, keep: Option<Rect>) {
    let area = buf.area;
    let width = usize::from(area.width.max(1));
    if crate::themes::current() != crate::themes::Theme::Default {
        for (i, cell) in buf.content.iter_mut().enumerate() {
            let (x, y) = (area.x + (i % width) as u16, area.y + (i / width) as u16);
            if keep.is_some_and(|k| k.contains((x, y).into())) {
                continue;
            }
            cell.fg = crate::themes::recolor(cell.fg);
            cell.bg = crate::themes::recolor(cell.bg);
        }
    }
    if TRUECOLOR.load(Ordering::Relaxed) {
        return;
    }
    for cell in &mut buf.content {
        cell.fg = to_256(cell.fg);
        cell.bg = to_256(cell.bg);
    }
}

fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let cube = |v: u8| -> usize {
        match v {
            0..=47 => 0,
            48..=114 => 1,
            _ => usize::from((v - 35) / 40),
        }
    };
    let (cr, cg, cb) = (cube(r), cube(g), cube(b));
    let dist = |x: (u8, u8, u8)| {
        let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        d(x.0, r) + d(x.1, g) + d(x.2, b)
    };
    let cube_rgb = (LEVELS[cr], LEVELS[cg], LEVELS[cb]);
    let avg = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let gray_idx = (avg.saturating_sub(3) / 10).min(23) as u8;
    let gray_v = 8 + 10 * gray_idx;
    if dist((gray_v, gray_v, gray_v)) < dist(cube_rgb) {
        Color::Indexed(232 + gray_idx)
    } else {
        Color::Indexed((16 + 36 * cr + 6 * cg + cb) as u8)
    }
}

fn map_area(buf: &mut Buffer, area: Rect, f: impl Fn(Rgb) -> Rgb) {
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            if let Color::Rgb(r, g, b) = cell.fg {
                cell.fg = f(Rgb(r, g, b)).c();
            }
            if let Color::Rgb(r, g, b) = cell.bg {
                cell.bg = f(Rgb(r, g, b)).c();
            }
        }
    }
}

/// Blends every cell in `area` toward `toward` (0 = unchanged, 1 = fully `toward`).
pub fn fade(buf: &mut Buffer, area: Rect, toward: Rgb, amount: f32) {
    if amount > 0.0 {
        map_area(buf, area, |c| c.mix(toward, amount));
    }
}

/// Drains the color out of `area` (0 = unchanged, 1 = grayscale).
pub fn desaturate(buf: &mut Buffer, area: Rect, amount: f32) {
    if amount > 0.0 {
        map_area(buf, area, |c| c.mix(c.gray(), amount));
    }
}
