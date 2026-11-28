//! Pixel-art mascots. Each terminal cell holds two vertical pixels (`▀`/`▄` with fg and bg),
//! so a sprite moves in half-cell steps. Full mascots are 8×7 pixels (8 columns × 4 rows with
//! one pixel to bob); minis are 6×5 pixels (6 columns × 3 rows).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::model::AgentKind;
use crate::theme::Rgb;

pub const WIDTH: u16 = 8;

pub struct Sprite {
    /// Animation frames, all the same size. `.` is transparent, `e` marks eyes, `A` takes the
    /// agent color.
    frames: &'static [&'static [&'static str]],
    palette: &'static [(char, Rgb)],
    /// Eye color when the eyes are closed.
    lid: Rgb,
    /// Frame shown when the mascot is at rest.
    rest: usize,
}

/// How to draw a sprite this frame.
#[derive(Debug, Clone, Copy)]
pub struct Pose {
    pub frame: usize,
    /// Raised by one pixel (alternate to bob up and down).
    pub lift: bool,
    pub eyes_closed: bool,
    /// Blend every pixel toward a color (e.g. red on failure).
    pub tint: Option<(Rgb, f32)>,
    /// 0 = full color, 1 = grayscale.
    pub gray: f32,
    pub accent: Rgb,
}

impl Sprite {
    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    pub fn rest(&self) -> usize {
        self.rest
    }

    /// Width in columns.
    pub fn width(&self) -> u16 {
        self.frames[0].first().map_or(0, |r| r.len() as u16)
    }

    /// Height in rows, including one spare pixel to bob into.
    pub fn height(&self) -> u16 {
        (self.frames[0].len() as u16 + 2) / 2
    }

    fn pixel(&self, frame: usize, x: usize, y: usize, pose: &Pose) -> Option<Rgb> {
        let row = self.frames[frame % self.frames.len()].get(y)?;
        let ch = row.as_bytes().get(x).copied()? as char;
        let color = match ch {
            '.' => return None,
            'A' => pose.accent,
            'e' if pose.eyes_closed => self.lid,
            c => self
                .palette
                .iter()
                .find(|(k, _)| *k == c)
                .map(|(_, rgb)| *rgb)?,
        };
        let color = match pose.tint {
            Some((tint, amount)) => color.mix(tint, amount),
            None => color,
        };
        Some(color.mix(color.gray(), pose.gray))
    }

    /// Draws the sprite's canvas with its top-left corner at (x, y), clipped to `clip`.
    pub fn draw(&self, buf: &mut Buffer, x: u16, y: u16, clip: Rect, pose: &Pose, bg: Rgb) {
        // The canvas is one pixel taller than the sprite: resting sits on the bottom row.
        let offset = usize::from(!pose.lift);
        for row in 0..self.height() {
            for col in 0..self.width() {
                let (cx, cy) = (x + col, y + row);
                if !clip.contains((cx, cy).into()) {
                    continue;
                }
                let px = |py: usize| {
                    py.checked_sub(offset)
                        .and_then(|sy| self.pixel(pose.frame, usize::from(col), sy, pose))
                };
                let top = px(usize::from(row) * 2);
                let bottom = px(usize::from(row) * 2 + 1);
                let cell = &mut buf[(cx, cy)];
                match (top, bottom) {
                    (Some(t), Some(b)) => {
                        cell.set_char('▀').set_fg(t.c()).set_bg(b.c());
                    }
                    (Some(t), None) => {
                        cell.set_char('▀').set_fg(t.c()).set_bg(bg.c());
                    }
                    (None, Some(b)) => {
                        cell.set_char('▄').set_fg(b.c()).set_bg(bg.c());
                    }
                    (None, None) => {}
                }
            }
        }
    }
}

pub fn for_kind(kind: AgentKind) -> &'static Sprite {
    match kind {
        AgentKind::Claude => &CLAUDE,
        AgentKind::Codex => &CODEX,
        AgentKind::Kiro => &KIRO,
        AgentKind::Gemini => &GEMINI,
        AgentKind::Antigravity => &ROCKET,
        _ => &ROBOT,
    }
}

/// 6×5-pixel versions (6 columns × 3 rows), one per session in the graph.
pub fn mini_for_kind(kind: AgentKind) -> &'static Sprite {
    match kind {
        AgentKind::Claude => &MINI_CLAUDE,
        AgentKind::Codex => &MINI_CODEX,
        AgentKind::Kiro => &MINI_KIRO,
        AgentKind::Gemini => &MINI_GEMINI,
        AgentKind::Antigravity => &MINI_ROCKET,
        _ => &MINI_ROBOT,
    }
}

static MINI_CLAUDE: Sprite = Sprite {
    frames: &[
        &[".oooo.", "oeooeo", "oooooo", ".oooo.", "o.oo.o"],
        &[".oooo.", "oeooeo", "oooooo", ".oooo.", ".o..o."],
    ],
    palette: CLAUDE.palette,
    lid: CLAUDE.lid,
    rest: 0,
};

static MINI_KIRO: Sprite = Sprite {
    frames: &[
        &[".oooo.", "oeooeo", "oooooo", "oooooo", "o.oo.o"],
        &[".oooo.", "oeooeo", "oooooo", "oooooo", ".o..o."],
    ],
    palette: KIRO.palette,
    lid: KIRO.lid,
    rest: 0,
};

static MINI_GEMINI: Sprite = Sprite {
    frames: &[
        &["..b...", ".bbp..", "bbppr.", ".ppr..", "..r..."],
        &["......", "..b...", ".bpp..", "..r...", "......"],
    ],
    palette: GEMINI.palette,
    lid: GEMINI.lid,
    rest: 0,
};

static MINI_CODEX: Sprite = Sprite {
    frames: &[
        &["ffffff", "fgsssf", "fsgssf", "fgsccf", "ffffff"],
        &["ffffff", "fgsssf", "fsgssf", "fgsssf", "ffffff"],
    ],
    palette: CODEX.palette,
    lid: CODEX.lid,
    rest: 0,
};

static MINI_ROCKET: Sprite = Sprite {
    frames: &[
        &["..ww..", ".wbbw.", ".wwww.", "rwwwwr", ".yffy."],
        &["..ww..", ".wbbw.", ".wwww.", "rwwwwr", "..fy.."],
        &["..ww..", ".wbbw.", ".wwww.", "rwwwwr", "r....r"],
    ],
    palette: ROCKET.palette,
    lid: ROCKET.lid,
    rest: 2,
};

static MINI_ROBOT: Sprite = Sprite {
    frames: &[
        &["..y...", "AAAAAA", "AeAAeA", "AAAAAA", "AmmmmA"],
        &["..m...", "AAAAAA", "AeAAeA", "AAAAAA", "AmmmmA"],
    ],
    palette: ROBOT.palette,
    lid: ROBOT.lid,
    rest: 0,
};

/// The Claude Code critter, scuttling on four legs.
static CLAUDE: Sprite = Sprite {
    frames: &[
        &[
            "........", ".oooooo.", ".oeooeo.", "oooooooo", ".oooooo.", "o.o..o.o", "........",
        ],
        &[
            "........", ".oooooo.", ".oeooeo.", "oooooooo", ".oooooo.", ".o.oo.o.", "........",
        ],
    ],
    palette: &[('o', Rgb(217, 119, 87)), ('e', Rgb(38, 18, 12))],
    lid: Rgb(168, 84, 60),
    rest: 0,
};

/// Kiro's ghost, its hem waving.
static KIRO: Sprite = Sprite {
    frames: &[
        &[
            "..oooo..", ".oooooo.", "ooeooeoo", "oooooooo", "oooooooo", "oooooooo", "o.oo.oo.",
        ],
        &[
            "..oooo..", ".oooooo.", "ooeooeoo", "oooooooo", "oooooooo", "oooooooo", ".oo.oo.o",
        ],
    ],
    palette: &[('o', Rgb(226, 218, 255)), ('e', Rgb(76, 29, 149))],
    lid: Rgb(180, 160, 245),
    rest: 0,
};

/// Gemini's four-point sparkle, twinkling between two sizes.
static GEMINI: Sprite = Sprite {
    frames: &[
        &[
            "...b....", "...b....", "..bbp...", "bbbpprr.", "..ppr...", "...r....", "...r....",
        ],
        &[
            "........", "...b....", "..bbp...", ".bbppr..", "..ppr...", "...r....", "........",
        ],
    ],
    palette: &[
        ('b', Rgb(71, 150, 227)),
        ('p', Rgb(145, 119, 199)),
        ('r', Rgb(202, 102, 115)),
        ('e', Rgb(18, 20, 40)),
    ],
    lid: Rgb(145, 119, 199),
    rest: 0,
};

/// A terminal with a blinking `>_` prompt.
static CODEX: Sprite = Sprite {
    frames: &[
        &[
            "ffffffff", "fssssssf", "fsgssssf", "fssgsssf", "fsgsccsf", "fssssssf", "ffffffff",
        ],
        &[
            "ffffffff", "fssssssf", "fsgssssf", "fssgsssf", "fsgssssf", "fssssssf", "ffffffff",
        ],
    ],
    palette: &[
        ('f', Rgb(148, 163, 184)),
        ('s', Rgb(15, 23, 42)),
        ('g', Rgb(45, 212, 191)),
        ('c', Rgb(226, 232, 240)),
    ],
    lid: Rgb(15, 23, 42),
    rest: 0,
};

/// Antigravity: a rocket whose flame flickers; no flame at rest.
static ROCKET: Sprite = Sprite {
    frames: &[
        &[
            "...ww...", "..wwww..", "..wbbw..", "..wwww..", ".rwwwwr.", ".r.yf.r.", "...ff...",
        ],
        &[
            "...ww...", "..wwww..", "..wbbw..", "..wwww..", ".rwwwwr.", ".r.fy.r.", "....y...",
        ],
        &[
            "...ww...", "..wwww..", "..wbbw..", "..wwww..", ".rwwwwr.", ".r....r.", "........",
        ],
    ],
    palette: &[
        ('w', Rgb(241, 245, 249)),
        ('b', Rgb(56, 189, 248)),
        ('r', Rgb(239, 68, 68)),
        ('f', Rgb(249, 115, 22)),
        ('y', Rgb(250, 204, 21)),
    ],
    lid: Rgb(241, 245, 249),
    rest: 2,
};

/// Everyone else: a robot in the agent's color with a blinking antenna.
static ROBOT: Sprite = Sprite {
    frames: &[
        &[
            "...y....", "...A....", ".AAAAAA.", ".AeAAeA.", ".AAAAAA.", ".AmmmmA.", ".AAAAAA.",
        ],
        &[
            "...m....", "...A....", ".AAAAAA.", ".AeAAeA.", ".AAAAAA.", ".AmmmmA.", ".AAAAAA.",
        ],
    ],
    palette: &[
        ('y', Rgb(253, 224, 71)),
        ('m', Rgb(30, 34, 46)),
        ('e', Rgb(15, 17, 25)),
    ],
    lid: Rgb(70, 76, 92),
    rest: 0,
};
