//! The dashboard's themes. Each recolors the neutrals of the default look (backgrounds,
//! borders, text) along a ramp of its own, gives the accents another gradient, and may have
//! something drift through the empty space and lights strung along the header. The colors of
//! the statuses and of the agents stay what they are: they mean something.

use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};

use crate::theme::{self, Rgb};

/// A theme; `c` in the dashboard goes to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// The dashboard's own look.
    #[default]
    Default,
    /// Christmas: pine green, snow falling, lights along the header.
    Xmas,
    /// Tết, the Lunar New Year: lacquer red and gold, apricot and peach blossoms falling,
    /// lanterns along the header.
    Tet,
    /// Cherry blossom: plum and pink, petals drifting down.
    Sakura,
    /// The deep sea: navy and cyan, bubbles rising.
    Ocean,
}

impl Theme {
    /// In the order of the enum, which `use_theme` stores.
    const ALL: [Theme; 5] = [
        Theme::Default,
        Theme::Xmas,
        Theme::Tet,
        Theme::Sakura,
        Theme::Ocean,
    ];

    /// The theme after this one (`delta` 1) or before it (-1).
    pub fn step(self, delta: isize) -> Theme {
        let n = Theme::ALL.len() as isize;
        Theme::ALL[(self as isize + delta).rem_euclid(n) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::Default => "default",
            Theme::Xmas => "xmas",
            Theme::Tet => "tết",
            Theme::Sakura => "sakura",
            Theme::Ocean => "ocean",
        }
    }

    fn look(self) -> &'static Look {
        match self {
            Theme::Default => &DEFAULT,
            Theme::Xmas => &XMAS,
            Theme::Tet => &TET,
            Theme::Sakura => &SAKURA,
            Theme::Ocean => &OCEAN,
        }
    }
}

static THEME: AtomicU8 = AtomicU8::new(0);

/// The theme the dashboard draws with.
pub fn current() -> Theme {
    Theme::ALL[usize::from(THEME.load(Ordering::Relaxed)) % Theme::ALL.len()]
}

pub fn use_theme(t: Theme) {
    THEME.store(t as u8, Ordering::Relaxed);
}

/// What a theme changes.
struct Look {
    /// What the neutrals become, by how light they are: (lightness, color), darkest first.
    /// Empty: they stay.
    ramp: &'static [(u8, Rgb)],
    /// The accents, for titles and highlights.
    accents: [Rgb; 3],
    /// What drifts through the empty space, if anything.
    drift: Option<Drift>,
    /// The lights strung along the header, in turn, and what they look like.
    lights: (&'static [Rgb], &'static str),
}

/// Things drifting down (or up) through the empty space.
struct Drift {
    glyphs: &'static [&'static str],
    colors: &'static [Rgb],
    /// Rows a second; below 0 they rise.
    speed: f64,
    /// How many columns in a hundred have one at a time.
    density: u64,
    /// How far they sway from side to side, in columns.
    sway: f64,
}

const DEFAULT: Look = Look {
    ramp: &[],
    accents: [Rgb(45, 212, 191), Rgb(167, 139, 250), Rgb(244, 114, 182)],
    drift: None,
    lights: (&[], ""),
};

const XMAS: Look = Look {
    ramp: &[
        (13, Rgb(6, 20, 14)),
        (23, Rgb(11, 32, 22)),
        (34, Rgb(17, 46, 32)),
        (51, Rgb(30, 68, 48)),
        (63, Rgb(42, 84, 60)),
        (106, Rgb(104, 140, 114)),
        (160, Rgb(178, 198, 180)),
        (231, Rgb(248, 245, 236)),
    ],
    accents: [Rgb(239, 68, 68), Rgb(250, 204, 21), Rgb(34, 197, 94)],
    drift: Some(Drift {
        glyphs: &["·", "∙", "*", "❄"],
        colors: &[Rgb(241, 245, 249), Rgb(186, 230, 253), Rgb(226, 232, 240)],
        speed: 2.2,
        density: 22,
        sway: 0.6,
    }),
    lights: (
        &[
            Rgb(239, 68, 68),
            Rgb(34, 197, 94),
            Rgb(250, 204, 21),
            Rgb(96, 165, 250),
        ],
        "•",
    ),
};

const TET: Look = Look {
    ramp: &[
        (13, Rgb(26, 6, 8)),
        (23, Rgb(40, 10, 12)),
        (34, Rgb(56, 15, 17)),
        (51, Rgb(86, 28, 26)),
        (63, Rgb(108, 40, 34)),
        (106, Rgb(170, 112, 78)),
        (160, Rgb(222, 186, 132)),
        (231, Rgb(255, 240, 208)),
    ],
    accents: [Rgb(251, 191, 36), Rgb(249, 115, 22), Rgb(239, 68, 68)],
    drift: Some(Drift {
        glyphs: &["✿", "❀", "·"],
        colors: &[Rgb(250, 204, 21), Rgb(251, 191, 36), Rgb(244, 114, 182)],
        speed: 1.3,
        density: 12,
        sway: 1.4,
    }),
    lights: (&[Rgb(239, 68, 68), Rgb(251, 191, 36)], "◆"),
};

const SAKURA: Look = Look {
    ramp: &[
        (13, Rgb(20, 11, 19)),
        (23, Rgb(32, 18, 30)),
        (34, Rgb(45, 26, 42)),
        (51, Rgb(70, 44, 64)),
        (63, Rgb(88, 58, 80)),
        (106, Rgb(152, 114, 140)),
        (160, Rgb(212, 178, 200)),
        (231, Rgb(253, 238, 245)),
    ],
    accents: [Rgb(244, 114, 182), Rgb(251, 113, 133), Rgb(253, 186, 203)],
    drift: Some(Drift {
        glyphs: &["❀", "·", "✿", "∙"],
        colors: &[Rgb(249, 168, 212), Rgb(251, 207, 232), Rgb(244, 114, 182)],
        speed: 1.1,
        density: 12,
        sway: 2.0,
    }),
    lights: (&[], ""),
};

const OCEAN: Look = Look {
    ramp: &[
        (13, Rgb(3, 14, 28)),
        (23, Rgb(6, 24, 44)),
        (34, Rgb(10, 34, 60)),
        (51, Rgb(20, 54, 88)),
        (63, Rgb(28, 70, 108)),
        (106, Rgb(84, 132, 170)),
        (160, Rgb(152, 192, 216)),
        (231, Rgb(226, 243, 252)),
    ],
    accents: [Rgb(34, 211, 238), Rgb(59, 130, 246), Rgb(129, 140, 248)],
    drift: Some(Drift {
        glyphs: &["°", "∘", "·", "○"],
        colors: &[Rgb(103, 232, 249), Rgb(165, 243, 252), Rgb(125, 211, 252)],
        speed: -1.0,
        density: 10,
        sway: 0.5,
    }),
    lights: (&[], ""),
};

/// The accents of the theme in use.
pub fn accents() -> [Rgb; 3] {
    current().look().accents
}

/// What a color of the default look becomes in the theme in use: a neutral one (little
/// colored) moves along the theme's ramp by how light it is; the colored ones stay, and so do
/// pure black and white (the QR code's).
pub fn recolor(c: Color) -> Color {
    let ramp = current().look().ramp;
    let Color::Rgb(r, g, b) = c else { return c };
    if ramp.is_empty() || (r, g, b) == (0, 0, 0) || (r, g, b) == (255, 255, 255) {
        return c;
    }
    let chroma = f32::from(r.max(g).max(b) - r.min(g).min(b));
    let neutral = ((60.0 - chroma) / 30.0).clamp(0.0, 1.0);
    if neutral == 0.0 {
        return c;
    }
    let light = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) as u8;
    let themed = along(ramp, light);
    Rgb(r, g, b).mix(themed, neutral).c()
}

/// The ramp's color for a lightness, between the stops around it.
fn along(ramp: &[(u8, Rgb)], light: u8) -> Rgb {
    let Some(&(first, low)) = ramp.first() else {
        return Rgb(light, light, light);
    };
    if light <= first {
        return low;
    }
    for pair in ramp.windows(2) {
        let ((a, ca), (b, cb)) = (pair[0], pair[1]);
        if light <= b {
            return ca.mix(cb, f32::from(light - a) / f32::from(b - a).max(1.0));
        }
    }
    // Past the lightest stop: on toward white.
    let &(last, high) = ramp.last().unwrap_or(&(first, low));
    high.mix(
        theme::WHITE,
        f32::from(light - last) / f32::from(255 - last).max(1.0),
    )
}

/// Draws what the theme has drift through `areas` (on empty background only, so it passes
/// behind everything drawn there) and the lights along the empty stretches of the header.
pub fn decorate(buf: &mut Buffer, header: Rect, areas: &[Rect], t: f64) {
    let look = current().look();
    let empty = |buf: &Buffer, x: u16, y: u16| {
        buf.cell((x, y))
            .is_some_and(|c| c.symbol() == " " && c.bg == theme::BG.c())
    };
    if let Some(d) = &look.drift {
        for area in areas.iter().filter(|a| a.width > 0 && a.height > 2) {
            let span = f64::from(area.height) + 6.0;
            for col in 0..area.width {
                // Whether this column has one, and its own pace, phase, glyph and color.
                let h = hash(u64::from(area.x + col) * 7919 + u64::from(area.y) * 104_729);
                if h % 100 >= d.density {
                    continue;
                }
                let pace = 0.6 + (h >> 8) as f64 % 80.0 / 100.0;
                let phase = (h >> 16) as f64 % span;
                let travelled = (phase + t * d.speed.abs() * pace).rem_euclid(span);
                let row = if d.speed >= 0.0 {
                    travelled - 3.0
                } else {
                    span - 3.0 - travelled
                };
                if row < 0.0 || row >= f64::from(area.height) {
                    continue;
                }
                let sway = (t * 0.9 + phase).sin() * d.sway;
                let x = i64::from(area.x + col) + sway.round() as i64;
                if x < i64::from(area.x) || x >= i64::from(area.right()) {
                    continue;
                }
                let (x, y) = (x as u16, area.y + row as u16);
                if !empty(buf, x, y) {
                    continue;
                }
                let glyph = d.glyphs[(h >> 24) as usize % d.glyphs.len()];
                let color = d.colors[(h >> 32) as usize % d.colors.len()];
                // Fainter toward the edge they leave by.
                let through = row / f64::from(area.height);
                let fade = if d.speed >= 0.0 {
                    through
                } else {
                    1.0 - through
                };
                let color = color.mix(theme::BG, (fade * 0.55) as f32);
                buf[(x, y)].set_symbol(glyph).set_fg(color.c());
            }
        }
    }
    let (colors, glyph) = look.lights;
    if colors.is_empty() || header.height == 0 {
        return;
    }
    // Every third cell of the header's empty stretches, each light twinkling on its own.
    let y = header.y;
    let mut run = 0;
    for x in header.left()..header.right() {
        if !empty(buf, x, y) {
            run = 0;
            continue;
        }
        run += 1;
        // Not right next to what the header says.
        let gap_ahead = (x + 1..(x + 3).min(header.right())).all(|nx| empty(buf, nx, y));
        if run < 3 || !gap_ahead || x % 3 != 0 {
            continue;
        }
        let i = usize::from(x / 3);
        let twinkle = theme::pulse(t + i as f64 * 0.77, 1.6 + (i % 5) as f64 * 0.3);
        let color = colors[i % colors.len()].mix(theme::BG, 0.65 - twinkle * 0.6);
        buf[(x, y)].set_symbol(glyph).set_fg(color.c());
    }
}

/// A well-mixed number from a seed: the same seed, the same number.
fn hash(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
