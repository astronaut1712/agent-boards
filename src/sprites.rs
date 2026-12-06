//! Pixel-art mascots. Each terminal cell holds two vertical pixels (`▀`/`▄` with fg and bg),
//! so a sprite moves in half-cell steps. Full mascots are 8×7 pixels (8 columns × 4 rows with
//! one pixel to bob); minis are 6×5 pixels (6 columns × 3 rows).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

use crate::model::AgentKind;
use crate::theme::{self, Rgb};

pub const WIDTH: u16 = 8;

/// A set of mascots to draw the agents with; `a` in the dashboard goes to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Set {
    /// Claude Code's critter, Kiro's ghost, Gemini's sparkle, a terminal for Codex, a rocket for
    /// Antigravity, a robot for the others.
    #[default]
    Classic,
    /// A robot with a screen for a face, in each agent's color.
    Bots,
    /// A jelly slime in each agent's color.
    Blobs,
    /// An animal for each agent: a fox for Claude Code, a cat for Codex, a ghost for Kiro, a
    /// bunny for Gemini, an owl for Antigravity, a bear for the others.
    Critters,
    /// A sea creature for each agent: a crab for Claude Code, an octopus for Codex, a jellyfish
    /// for Kiro, a starfish for Gemini, a whale for Antigravity, a fish for the others.
    Sea,
    /// Arcade invaders for most, a flying saucer for Gemini and an astronaut for Antigravity.
    Space,
    /// A plant for each agent: a sunflower for Claude Code, a cactus for Codex, a mushroom for
    /// Kiro, a tulip for Gemini, a dandelion for Antigravity, a sprout for the others.
    Garden,
    /// A little T. rex in each agent's color.
    Dinos,
    /// A penguin in each agent's color.
    Penguins,
    /// A frog in each agent's color.
    Frogs,
    /// An arcade ghost in each agent's color.
    Ghosts,
}

impl Set {
    /// In the order of the enum, which `use_set` stores.
    const ALL: [Set; 11] = [
        Set::Classic,
        Set::Bots,
        Set::Blobs,
        Set::Critters,
        Set::Sea,
        Set::Space,
        Set::Garden,
        Set::Dinos,
        Set::Penguins,
        Set::Frogs,
        Set::Ghosts,
    ];

    /// The set after this one (`delta` 1) or before it (-1).
    pub fn step(self, delta: isize) -> Set {
        let n = Set::ALL.len() as isize;
        Set::ALL[(self as isize + delta).rem_euclid(n) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Set::Classic => "classic",
            Set::Bots => "bots",
            Set::Blobs => "blobs",
            Set::Critters => "critters",
            Set::Sea => "sea",
            Set::Space => "space",
            Set::Garden => "garden",
            Set::Dinos => "dinos",
            Set::Penguins => "penguins",
            Set::Frogs => "frogs",
            Set::Ghosts => "ghosts",
        }
    }
}

static SET: AtomicU8 = AtomicU8::new(0);

/// The set the dashboard draws with.
pub fn set() -> Set {
    Set::ALL[usize::from(SET.load(Ordering::Relaxed)) % Set::ALL.len()]
}

pub fn use_set(set: Set) {
    SET.store(set as u8, Ordering::Relaxed);
}

/// The agent's color darkened and lightened, for the `D` and `L` pixel codes.
fn shade(accent: Rgb, code: char) -> Rgb {
    match code {
        'D' => accent.mix(theme::INK, 0.4),
        _ => accent.mix(theme::WHITE, 0.55),
    }
}

/// A sprite as plain data, to draw it outside the terminal (the web view).
#[derive(Serialize)]
pub struct Art {
    /// Each frame's rows of pixel codes, as in `Sprite::frames`.
    pub frames: Vec<Vec<&'static str>>,
    /// The color of each pixel code, `#rrggbb`; codes without one are transparent.
    pub colors: BTreeMap<String, String>,
    /// Eye color when the eyes are closed.
    pub lid: String,
    /// The frame shown at rest; the frames before it are the moving ones.
    pub rest: usize,
}

pub struct Sprite {
    /// Animation frames, all the same size. `.` is transparent, `e` marks eyes, `A` takes the
    /// agent color, `D` and `L` a darker and a lighter shade of it; other codes come from the
    /// palette.
    frames: &'static [&'static [&'static str]],
    palette: &'static [(char, Rgb)],
    /// The code eyes take when they are closed.
    lid: char,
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

    /// The sprite as data, with `A` in `accent`.
    pub fn art(&self, accent: Rgb) -> Art {
        let mut colors: BTreeMap<String, String> = self
            .palette
            .iter()
            .map(|(code, rgb)| (code.to_string(), rgb.hex()))
            .collect();
        for code in ['A', 'D', 'L'] {
            if let Some(rgb) = self.paint(code, accent) {
                colors.insert(code.to_string(), rgb.hex());
            }
        }
        Art {
            frames: self.frames.iter().map(|f| f.to_vec()).collect(),
            colors,
            lid: self
                .paint(self.lid, accent)
                .map(Rgb::hex)
                .unwrap_or_default(),
            rest: self.rest,
        }
    }

    /// The color of a pixel code; `None` is transparent.
    fn paint(&self, code: char, accent: Rgb) -> Option<Rgb> {
        match code {
            '.' => None,
            'A' => Some(accent),
            'D' | 'L' => Some(shade(accent, code)),
            c => self
                .palette
                .iter()
                .find(|(k, _)| *k == c)
                .map(|(_, rgb)| *rgb),
        }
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
        let code = if ch == 'e' && pose.eyes_closed {
            self.lid
        } else {
            ch
        };
        let color = self.paint(code, pose.accent)?;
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

/// The agent's mascot in the dashboard's set.
pub fn for_kind(kind: AgentKind) -> &'static Sprite {
    full(set(), kind)
}

/// 6×5-pixel versions (6 columns × 3 rows), one per session in the graph.
pub fn mini_for_kind(kind: AgentKind) -> &'static Sprite {
    mini(set(), kind)
}

/// The agent's mascot in `set`.
pub fn full(set: Set, kind: AgentKind) -> &'static Sprite {
    match set {
        Set::Classic => match kind {
            AgentKind::Claude => &CLAUDE,
            AgentKind::Codex => &CODEX,
            AgentKind::Kiro => &KIRO,
            AgentKind::Gemini => &GEMINI,
            AgentKind::Antigravity => &ROCKET,
            _ => &ROBOT,
        },
        Set::Bots => &BOT,
        Set::Blobs => &BLOB,
        Set::Critters => match kind {
            AgentKind::Claude => &FOX,
            AgentKind::Codex => &CAT,
            AgentKind::Kiro => &GHOST,
            AgentKind::Gemini => &BUNNY,
            AgentKind::Antigravity => &OWL,
            _ => &BEAR,
        },
        Set::Sea => match kind {
            AgentKind::Claude => &CRAB,
            AgentKind::Codex => &OCTOPUS,
            AgentKind::Kiro => &JELLY,
            AgentKind::Gemini => &STAR,
            AgentKind::Antigravity => &WHALE,
            _ => &FISH,
        },
        Set::Space => match kind {
            AgentKind::Codex => &SQUID,
            AgentKind::Kiro => &OCTO,
            AgentKind::Gemini => &UFO,
            AgentKind::Antigravity => &ASTRONAUT,
            _ => &INVADER,
        },
        Set::Garden => match kind {
            AgentKind::Claude => &SUNFLOWER,
            AgentKind::Codex => &CACTUS,
            AgentKind::Kiro => &MUSHROOM,
            AgentKind::Gemini => &TULIP,
            AgentKind::Antigravity => &DANDELION,
            _ => &SPROUT,
        },
        Set::Dinos => &DINO,
        Set::Penguins => &PENGUIN,
        Set::Frogs => &FROG,
        Set::Ghosts => &SPOOK,
    }
}

/// The agent's mini mascot in `set`.
pub fn mini(set: Set, kind: AgentKind) -> &'static Sprite {
    match set {
        Set::Classic => match kind {
            AgentKind::Claude => &MINI_CLAUDE,
            AgentKind::Codex => &MINI_CODEX,
            AgentKind::Kiro => &MINI_KIRO,
            AgentKind::Gemini => &MINI_GEMINI,
            AgentKind::Antigravity => &MINI_ROCKET,
            _ => &MINI_ROBOT,
        },
        Set::Bots => &MINI_BOT,
        Set::Blobs => &MINI_BLOB,
        Set::Critters => match kind {
            AgentKind::Claude => &MINI_FOX,
            AgentKind::Codex => &MINI_CAT,
            AgentKind::Kiro => &MINI_GHOST,
            AgentKind::Gemini => &MINI_BUNNY,
            AgentKind::Antigravity => &MINI_OWL,
            _ => &MINI_BEAR,
        },
        Set::Sea => match kind {
            AgentKind::Claude => &MINI_CRAB,
            AgentKind::Codex => &MINI_OCTOPUS,
            AgentKind::Kiro => &MINI_JELLY,
            AgentKind::Gemini => &MINI_STAR,
            AgentKind::Antigravity => &MINI_WHALE,
            _ => &MINI_FISH,
        },
        Set::Space => match kind {
            AgentKind::Codex => &MINI_SQUID,
            AgentKind::Kiro => &MINI_OCTO,
            AgentKind::Gemini => &MINI_UFO,
            AgentKind::Antigravity => &MINI_ASTRONAUT,
            _ => &MINI_INVADER,
        },
        Set::Garden => match kind {
            AgentKind::Claude => &MINI_SUNFLOWER,
            AgentKind::Codex => &MINI_CACTUS,
            AgentKind::Kiro => &MINI_MUSHROOM,
            AgentKind::Gemini => &MINI_TULIP,
            AgentKind::Antigravity => &MINI_DANDELION,
            _ => &MINI_SPROUT,
        },
        Set::Dinos => &MINI_DINO,
        Set::Penguins => &MINI_PENGUIN,
        Set::Frogs => &MINI_FROG,
        Set::Ghosts => &MINI_SPOOK,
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
    palette: &[
        ('o', Rgb(217, 119, 87)),
        ('e', Rgb(38, 18, 12)),
        ('z', Rgb(168, 84, 60)),
    ],
    lid: 'z',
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
    palette: &[
        ('o', Rgb(226, 218, 255)),
        ('e', Rgb(76, 29, 149)),
        ('z', Rgb(180, 160, 245)),
    ],
    lid: 'z',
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
    lid: 'p',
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
    lid: 's',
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
    lid: 'w',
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
        ('z', Rgb(70, 76, 92)),
    ],
    lid: 'z',
    rest: 0,
};

/// Dark eyes and noses on the drawn sets.
const INK: Rgb = Rgb(27, 31, 42);

/// Bots: a robot whose antenna light blinks and whose mouth moves while it works.
static BOT: Sprite = Sprite {
    frames: &[
        &[
            "...yy...", "...DD...", ".AAAAAA.", "DAesseAD", "DAsnnsAD", ".AAAAAA.", "..DLLD..",
        ],
        &[
            "...LL...", "...DD...", ".AAAAAA.", "DAesseAD", "DAssssAD", ".AAAAAA.", "..DLLD..",
        ],
    ],
    palette: &[
        ('y', Rgb(253, 224, 71)),
        ('s', Rgb(16, 20, 31)),
        ('e', Rgb(186, 245, 255)),
        ('n', Rgb(186, 245, 255)),
    ],
    lid: 's',
    rest: 0,
};

static MINI_BOT: Sprite = Sprite {
    frames: &[
        &["..yy..", ".AAAA.", "AesseA", "AsnnsA", ".AAAA."],
        &["..LL..", ".AAAA.", "AesseA", "AssssA", ".AAAA."],
    ],
    palette: BOT.palette,
    lid: BOT.lid,
    rest: 0,
};

/// Blobs: a jelly slime with a shine and rosy cheeks that squashes as it bounces.
static BLOB: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".ALAAAA.", "ALAAAAAA", "AAeAAeAA", "AcAmmAcA", "AAAAAAAA", "DDDDDDDD",
        ],
        &[
            "........", "..AAAA..", ".ALAAAA.", "AAeAAeAA", "AcAmmAcA", "AAAAAAAA", "DDDDDDDD",
        ],
    ],
    palette: &[('e', INK), ('m', INK), ('c', Rgb(251, 113, 133))],
    lid: 'D',
    rest: 0,
};

static MINI_BLOB: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "ALAAAA", "AeAAeA", "AcmmcA", "DDDDDD"],
        &["......", ".ALAA.", "AeAAeA", "AcmmcA", "DDDDDD"],
    ],
    palette: BLOB.palette,
    lid: BLOB.lid,
    rest: 0,
};

/// Critters, for Claude Code: a fox with a white muzzle, chewing as it works.
static FOX: Sprite = Sprite {
    frames: &[
        &[
            "D......D", "AD....DA", "AAAAAAAA", "AAeAAeAA", "wAAAAAAw", ".wwnnww.", "..wwww..",
        ],
        &[
            "D......D", "AD....DA", "AAAAAAAA", "AAeAAeAA", "wAAAAAAw", ".wwnnww.", "..wDDw..",
        ],
    ],
    palette: &[('e', INK), ('n', INK), ('w', Rgb(255, 247, 239))],
    lid: 'D',
    rest: 0,
};

static MINI_FOX: Sprite = Sprite {
    frames: &[
        &["D....D", "AAAAAA", "AeAAeA", "wwnnww", ".wwww."],
        &["D....D", "AAAAAA", "AeAAeA", "wwnnww", ".wDDw."],
    ],
    palette: FOX.palette,
    lid: FOX.lid,
    rest: 0,
};

/// Critters, for Codex: a cat with pink ears and whiskers, kneading as it works.
static CAT: Sprite = Sprite {
    frames: &[
        &[
            "A......A", "Ap....pA", "AAAAAAAA", "AAeAAeAA", "gAAppAAg", ".AAAAAA.", ".D....D.",
        ],
        &[
            "A......A", "Ap....pA", "AAAAAAAA", "AAeAAeAA", "gAAppAAg", ".AAAAAA.", "..D..D..",
        ],
    ],
    palette: &[
        ('e', INK),
        ('p', Rgb(253, 164, 175)),
        ('g', Rgb(148, 163, 184)),
    ],
    lid: 'D',
    rest: 0,
};

static MINI_CAT: Sprite = Sprite {
    frames: &[
        &["A....A", "AAAAAA", "AeAAeA", "gAppAg", ".AAAA."],
        &["A....A", "AAAAAA", "AeAAeA", "AAppAA", ".AAAA."],
    ],
    palette: CAT.palette,
    lid: CAT.lid,
    rest: 0,
};

/// Critters, for Kiro: a rosy-cheeked ghost, its hem waving.
static GHOST: Sprite = Sprite {
    frames: &[
        &[
            "..oooo..", ".oooooo.", "ooeooeoo", "ocommoco", "oooooooo", "oooooooo", "oo.oo.oo",
        ],
        &[
            "..oooo..", ".oooooo.", "ooeooeoo", "ocommoco", "oooooooo", "oooooooo", ".oo.oo.o",
        ],
    ],
    palette: &[
        ('o', Rgb(238, 233, 255)),
        ('e', Rgb(76, 29, 149)),
        ('m', Rgb(76, 29, 149)),
        ('c', Rgb(249, 168, 212)),
        ('z', Rgb(196, 181, 253)),
    ],
    lid: 'z',
    rest: 0,
};

static MINI_GHOST: Sprite = Sprite {
    frames: &[
        &[".oooo.", "oeooeo", "ocmmco", "oooooo", "o.oo.o"],
        &[".oooo.", "oeooeo", "ocmmco", "oooooo", ".o..o."],
    ],
    palette: GHOST.palette,
    lid: GHOST.lid,
    rest: 0,
};

/// Critters, for Gemini: a bunny with a pink nose, wiggling its ears as it works.
static BUNNY: Sprite = Sprite {
    frames: &[
        &[
            ".AA..AA.", ".Ap..pA.", ".AAAAAA.", "AAeAAeAA", "AAAnnAAA", "AAwwwwAA", ".AAAAAA.",
        ],
        &[
            "AA....AA", ".Ap..pA.", ".AAAAAA.", "AAeAAeAA", "AAAnnAAA", "AAwwwwAA", ".AAAAAA.",
        ],
    ],
    palette: &[
        ('e', INK),
        ('p', Rgb(253, 164, 175)),
        ('n', Rgb(251, 113, 133)),
        ('w', Rgb(255, 255, 255)),
    ],
    lid: 'D',
    rest: 0,
};

static MINI_BUNNY: Sprite = Sprite {
    frames: &[
        &[".A..A.", ".AAAA.", "AeAAeA", "AAnnAA", ".AwwA."],
        &["A....A", ".AAAA.", "AeAAeA", "AAnnAA", ".AwwA."],
    ],
    palette: BUNNY.palette,
    lid: BUNNY.lid,
    rest: 0,
};

/// Critters, for Antigravity: an owl with big eyes, flapping as it works.
static OWL: Sprite = Sprite {
    frames: &[
        &[
            "D......D", "DAAAAAAD", "AwwAAwwA", "AweAAewA", "AAAyyAAA", ".ALLLLA.", "..y..y..",
        ],
        &[
            "D......D", "DAAAAAAD", "AwwAAwwA", "AweAAewA", "DAAyyAAD", ".ALLLLA.", ".y....y.",
        ],
    ],
    palette: &[
        ('e', INK),
        ('w', Rgb(255, 255, 255)),
        ('y', Rgb(245, 158, 11)),
    ],
    lid: 'D',
    rest: 0,
};

static MINI_OWL: Sprite = Sprite {
    frames: &[
        &["D....D", "AAAAAA", "weAAew", "AAyyAA", ".ALLA."],
        &["D....D", "AAAAAA", "weAAew", "AAyyAA", "DALLAD"],
    ],
    palette: OWL.palette,
    lid: OWL.lid,
    rest: 0,
};

/// Critters, for every other agent: a bear in the agent's color, padding along as it works.
static BEAR: Sprite = Sprite {
    frames: &[
        &[
            ".AA..AA.", "AAAAAAAA", "AAeAAeAA", "AALLLLAA", "AALnnLAA", ".AAAAAA.", ".D....D.",
        ],
        &[
            ".AA..AA.", "AAAAAAAA", "AAeAAeAA", "AALLLLAA", "AALnnLAA", ".AAAAAA.", "..D..D..",
        ],
    ],
    palette: &[('e', INK), ('n', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_BEAR: Sprite = Sprite {
    frames: &[
        &["AA..AA", "AAAAAA", "AeAAeA", "ALnnLA", ".AAAA."],
        &[".A..A.", "AAAAAA", "AeAAeA", "ALnnLA", ".AAAA."],
    ],
    palette: BEAR.palette,
    lid: BEAR.lid,
    rest: 0,
};

/// Sea, for Claude Code: a crab, snapping its claws as it scuttles.
static CRAB: Sprite = Sprite {
    frames: &[
        &[
            "A.A..A.A", "AAA..AAA", ".A....A.", ".AeAAeA.", "AAAAAAAA", "ALAAAALA", "A.A..A.A",
        ],
        &[
            ".AA..AA.", "AAA..AAA", ".A....A.", ".AeAAeA.", "AAAAAAAA", "ALAAAALA", ".A.AA.A.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_CRAB: Sprite = Sprite {
    frames: &[
        &["A....A", "AA..AA", "AeAAeA", "ALAALA", "A.AA.A"],
        &[".A..A.", "AA..AA", "AeAAeA", "ALAALA", ".A..A."],
    ],
    palette: CRAB.palette,
    lid: CRAB.lid,
    rest: 0,
};

/// Sea, for Codex: an octopus, its arms curling.
static OCTOPUS: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".ALAAAA.", "AAAAAAAA", "AAeAAeAA", ".AAAAAA.", "A.A..A.A", ".A.AA.A.",
        ],
        &[
            "..AAAA..", ".ALAAAA.", "AAAAAAAA", "AAeAAeAA", ".AAAAAA.", ".A.AA.A.", "A.A..A.A",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_OCTOPUS: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "ALAAAA", "AeAAeA", ".AAAA.", "A.AA.A"],
        &[".AAAA.", "ALAAAA", "AeAAeA", ".AAAA.", ".A..A."],
    ],
    palette: OCTOPUS.palette,
    lid: OCTOPUS.lid,
    rest: 0,
};

/// Sea, for Kiro: a jellyfish, its tentacles drifting.
static JELLY: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".ALLAAA.", "AAeAAeAA", "DDDDDDDD", ".L..L..L", "L..L..L.", ".L..L..L",
        ],
        &[
            "..AAAA..", ".ALLAAA.", "AAeAAeAA", "DDDDDDDD", "L..L..L.", ".L..L..L", "L..L..L.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_JELLY: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "ALAAAA", "AeAAeA", "DDDDDD", ".L.L.L"],
        &[".AAAA.", "ALAAAA", "AeAAeA", "DDDDDD", "L.L.L."],
    ],
    palette: JELLY.palette,
    lid: JELLY.lid,
    rest: 0,
};

/// Sea, for Gemini: a starfish, waving its arms.
static STAR: Sprite = Sprite {
    frames: &[
        &[
            "...AA...", "...AA...", "AAAAAAAA", ".AeLLeA.", "..AAAA..", ".AA..AA.", "AA....AA",
        ],
        &[
            "...AA...", "...AA...", ".AAAAAA.", "AAeLLeAA", "..AAAA..", ".AA..AA.", ".A....A.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_STAR: Sprite = Sprite {
    frames: &[
        &["..AA..", "AAAAAA", ".eAAe.", ".AAAA.", "AA..AA"],
        &["..AA..", ".AAAA.", "AeAAeA", ".AAAA.", ".A..A."],
    ],
    palette: STAR.palette,
    lid: STAR.lid,
    rest: 0,
};

/// Sea, for Antigravity: a whale blowing a spout.
static WHALE: Sprite = Sprite {
    frames: &[
        &[
            "..w.w...", "...w...A", ".AAAA.AA", "AAAAAAA.", "AeAAAA..", "ALLLLA..", ".LLLL...",
        ],
        &[
            "........", "...w...A", ".AAAA.AA", "AAAAAAA.", "AeAAAA..", "ALLLLA..", ".LLLL...",
        ],
    ],
    palette: &[('e', INK), ('w', Rgb(186, 230, 253))],
    lid: 'D',
    rest: 0,
};

static MINI_WHALE: Sprite = Sprite {
    frames: &[
        &[".w.w..", "..w..A", "AAAAAA", "AeAAA.", ".LLL.."],
        &["......", "..w..A", "AAAAAA", "AeAAA.", ".LLL.."],
    ],
    palette: WHALE.palette,
    lid: WHALE.lid,
    rest: 0,
};

/// Sea, for every other agent: a fish, flicking its tail.
static FISH: Sprite = Sprite {
    frames: &[
        &[
            "...AA...", "..AAAA.A", ".AAAAAAA", "AeAAAAA.", "ALLLLAAA", ".LLLL..A", "...A....",
        ],
        &[
            "...AA...", "..AAAAA.", ".AAAAAA.", "AeAAAAAA", "ALLLLAA.", ".LLLLA.A", "...A....",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_FISH: Sprite = Sprite {
    frames: &[
        &["..A...", ".AAA.A", "AeAAAA", "ALLLAA", ".LL..A"],
        &["..A...", ".AAAA.", "AeAAAA", "ALLLA.", ".LL.A."],
    ],
    palette: FISH.palette,
    lid: FISH.lid,
    rest: 0,
};

/// Space, for Claude Code and the agents without one of their own: an
/// invader, marching.
static INVADER: Sprite = Sprite {
    frames: &[
        &[
            ".A....A.", "..A..A..", ".AAAAAA.", "AAeAAeAA", "AAAAAAAA", "A.AAAA.A", "A.A..A.A",
        ],
        &[
            ".A....A.", "A.A..A.A", "A.AAAA.A", "AAeAAeAA", "AAAAAAAA", ".AAAAAA.", ".A....A.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_INVADER: Sprite = Sprite {
    frames: &[
        &["A....A", ".AAAA.", "AeAAeA", "AAAAAA", "A.AA.A"],
        &["A....A", "AAAAAA", "AeAAeA", ".AAAA.", ".A..A."],
    ],
    palette: INVADER.palette,
    lid: INVADER.lid,
    rest: 0,
};

/// Space, for Codex: a squid invader, marching.
static SQUID: Sprite = Sprite {
    frames: &[
        &[
            "...AA...", "..AAAA..", ".AAAAAA.", "AAeAAeAA", "AAAAAAAA", ".A.AA.A.", "A.A..A.A",
        ],
        &[
            "...AA...", "..AAAA..", ".AAAAAA.", "AAeAAeAA", "AAAAAAAA", "..A..A..", ".A.AA.A.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_SQUID: Sprite = Sprite {
    frames: &[
        &["..AA..", ".AAAA.", "AeAAeA", "AAAAAA", "A.AA.A"],
        &["..AA..", ".AAAA.", "AeAAeA", "AAAAAA", ".A..A."],
    ],
    palette: SQUID.palette,
    lid: SQUID.lid,
    rest: 0,
};

/// Space, for Kiro: an octopus invader, marching.
static OCTO: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".AAAAAA.", "AAAAAAAA", "AeeAAeeA", "AAAAAAAA", ".AA..AA.", "AA.AA.AA",
        ],
        &[
            "..AAAA..", ".AAAAAA.", "AAAAAAAA", "AeeAAeeA", "AAAAAAAA", "..AAAA..", ".AA..AA.",
        ],
    ],
    palette: &[('e', INK)],
    lid: 'D',
    rest: 0,
};

static MINI_OCTO: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "AAAAAA", "eeAAee", "AAAAAA", "A.AA.A"],
        &[".AAAA.", "AAAAAA", "eeAAee", "AAAAAA", ".AAAA."],
    ],
    palette: OCTO.palette,
    lid: OCTO.lid,
    rest: 0,
};

/// Space, for Gemini: a flying saucer with its pilot under the dome, its lights
/// chasing round.
static UFO: Sprite = Sprite {
    frames: &[
        &[
            "...gg...", "..gAAg..", "..AeeA..", ".AAAAAA.", "AyAyAyAA", ".DDDDDD.", "..b..b..",
        ],
        &[
            "...gg...", "..gAAg..", "..AeeA..", ".AAAAAA.", "AAyAyAyA", ".DDDDDD.", "........",
        ],
    ],
    palette: &[
        ('e', INK),
        ('g', Rgb(207, 250, 254)),
        ('y', Rgb(250, 204, 21)),
        ('b', Rgb(186, 230, 253)),
    ],
    lid: 'A',
    rest: 0,
};

static MINI_UFO: Sprite = Sprite {
    frames: &[
        &["..gg..", ".gAAg.", ".AeeA.", "AyAyAA", ".DDDD."],
        &["..gg..", ".gAAg.", ".AeeA.", "AAyAyA", ".DDDD."],
    ],
    palette: UFO.palette,
    lid: UFO.lid,
    rest: 0,
};

/// Space, for Antigravity: an astronaut, kicking its legs.
static ASTRONAUT: Sprite = Sprite {
    frames: &[
        &[
            "..wwww..", ".wAAAAw.", "wALeeLAw", "wAAAAAAw", ".wwwwww.", "w.wwww.w", "..w..w..",
        ],
        &[
            "..wwww..", ".wAAAAw.", "wALeeLAw", "wAAAAAAw", ".wwwwww.", ".wwwwww.", ".w....w.",
        ],
    ],
    palette: &[('e', INK), ('w', Rgb(241, 245, 249))],
    lid: 'A',
    rest: 0,
};

static MINI_ASTRONAUT: Sprite = Sprite {
    frames: &[
        &[".wwww.", "wAeeAw", "wAAAAw", ".wwww.", "w.ww.w"],
        &[".wwww.", "wAeeAw", "wAAAAw", ".wwww.", ".w..w."],
    ],
    palette: ASTRONAUT.palette,
    lid: ASTRONAUT.lid,
    rest: 0,
};

/// Garden, for Claude Code: a sunflower, its leaves swaying.
static SUNFLOWER: Sprite = Sprite {
    frames: &[
        &[
            ".A.AA.A.", "AAyyyyAA", "AAeyyeAA", "AAyyyyAA", ".A.AA.A.", "gg.g....", "...g.gg.",
        ],
        &[
            ".A.AA.A.", "AAyyyyAA", "AAeyyeAA", "AAyyyyAA", ".A.AA.A.", "...g.gg.", "gg.g....",
        ],
    ],
    palette: &[('e', INK), ('y', Rgb(161, 98, 7)), ('g', Rgb(74, 222, 128))],
    lid: 'y',
    rest: 0,
};

static MINI_SUNFLOWER: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "AyyyyA", "AeyyeA", ".AAAA.", "gg.g.."],
        &[".AAAA.", "AyyyyA", "AeyyeA", ".AAAA.", "..g.gg"],
    ],
    palette: SUNFLOWER.palette,
    lid: SUNFLOWER.lid,
    rest: 0,
};

/// Garden, for Codex: a potted cactus, waving an arm.
static CACTUS: Sprite = Sprite {
    frames: &[
        &[
            "...AA...", "..ALAA..", "A.AAAA.A", "A.AAAA.A", "AAeAAeAA", "..AAAA..", ".pppppp.",
        ],
        &[
            "...AA...", "..ALAA.A", "A.AAAA.A", "..AAAA.A", "AAeAAeAA", "..AAAA..", ".pppppp.",
        ],
    ],
    palette: &[('e', INK), ('p', Rgb(194, 65, 12))],
    lid: 'D',
    rest: 0,
};

static MINI_CACTUS: Sprite = Sprite {
    frames: &[
        &["..AA..", "A.AA.A", "AeAAeA", "..AA..", ".pppp."],
        &["..AA.A", "..AA.A", "AeAAeA", "..AA..", ".pppp."],
    ],
    palette: CACTUS.palette,
    lid: CACTUS.lid,
    rest: 0,
};

/// Garden, for Kiro: a spotted mushroom.
static MUSHROOM: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".AwAAwA.", "AAAAAwAA", "AAAAAAAA", "..wwww..", "..weew..", "..wwww..",
        ],
        &[
            "..AAAA..", ".AAwAAA.", "AwAAAAwA", "AAAAAAAA", "..wwww..", "..weew..", "..wwww..",
        ],
    ],
    palette: &[
        ('e', INK),
        ('w', Rgb(254, 243, 199)),
        ('z', Rgb(161, 140, 100)),
    ],
    lid: 'z',
    rest: 0,
};

static MINI_MUSHROOM: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "AwAAwA", "AAAAAA", ".weew.", ".wwww."],
        &[".AAAA.", "AAwAAA", "AAAAwA", ".weew.", ".wwww."],
    ],
    palette: MUSHROOM.palette,
    lid: MUSHROOM.lid,
    rest: 0,
};

/// Garden, for Gemini: a tulip, its leaves swaying.
static TULIP: Sprite = Sprite {
    frames: &[
        &[
            "A.A..A.A", "AAAAAAAA", "AAeAAeAA", ".AAAAAA.", "..AAAA..", "g..g..g.", ".ggggg..",
        ],
        &[
            "A.A..A.A", "AAAAAAAA", "AAeAAeAA", ".AAAAAA.", "..AAAA..", ".g.g.g..", ".ggggg..",
        ],
    ],
    palette: &[('e', INK), ('g', Rgb(74, 222, 128))],
    lid: 'D',
    rest: 0,
};

static MINI_TULIP: Sprite = Sprite {
    frames: &[
        &["A.AA.A", "AAAAAA", "AeAAeA", ".AAAA.", "g.gg.g"],
        &["A.AA.A", "AAAAAA", "AeAAeA", ".AAAA.", ".g..g."],
    ],
    palette: TULIP.palette,
    lid: TULIP.lid,
    rest: 0,
};

/// Garden, for Antigravity: a dandelion clock, its seeds floating off.
static DANDELION: Sprite = Sprite {
    frames: &[
        &[
            "L.w..w.L", ".wwwwww.", "wwewwewL", ".wwwwww.", "L.wggw.L", "...g....", "..ggg...",
        ],
        &[
            ".w.LL.w.", "w.wwww.w", "wwewwewL", ".wwwwww.", ".L.gg.L.", "...g....", "..ggg...",
        ],
    ],
    palette: &[
        ('e', INK),
        ('w', Rgb(241, 245, 249)),
        ('g', Rgb(74, 222, 128)),
    ],
    lid: 'w',
    rest: 0,
};

static MINI_DANDELION: Sprite = Sprite {
    frames: &[
        &["L.ww.L", ".wwww.", "wewwew", ".wggw.", "..gg.."],
        &[".LwwL.", "w.ww.w", "wewwew", ".wggw.", "..gg.."],
    ],
    palette: DANDELION.palette,
    lid: DANDELION.lid,
    rest: 0,
};

/// Garden, for every other agent: a sprout in a pot, its leaves flapping.
static SPROUT: Sprite = Sprite {
    frames: &[
        &[
            "AA....AA", "AAA..AAA", ".AAggAA.", "...gg...", "pppppppp", ".peppep.", "..pppp..",
        ],
        &[
            ".AA..AA.", "AAA..AAA", "..AggA..", "...gg...", "pppppppp", ".peppep.", "..pppp..",
        ],
    ],
    palette: &[
        ('e', INK),
        ('g', Rgb(22, 163, 74)),
        ('p', Rgb(194, 65, 12)),
        ('q', Rgb(124, 45, 18)),
    ],
    lid: 'q',
    rest: 0,
};

static MINI_SPROUT: Sprite = Sprite {
    frames: &[
        &["AA..AA", ".AggA.", "..gg..", "pppppp", ".pepe."],
        &[".A..A.", "AAggAA", "..gg..", "pppppp", ".pepe."],
    ],
    palette: SPROUT.palette,
    lid: SPROUT.lid,
    rest: 0,
};

/// Dinos: a little T. rex, stomping.
static DINO: Sprite = Sprite {
    frames: &[
        &[
            "....AAAA", "....AeAA", "....AAAA", "D..AAww.", "DAAAAA..", ".AAAA...", ".A..A...",
        ],
        &[
            "....AAAA", "....AeAA", "....AAAA", "D..AAww.", "DAAAAA..", ".AAAA...", "..AA....",
        ],
    ],
    palette: &[('e', INK), ('w', Rgb(255, 255, 255))],
    lid: 'D',
    rest: 0,
};

static MINI_DINO: Sprite = Sprite {
    frames: &[
        &["...AAA", "...eAA", "D.AAA.", "DAAAA.", ".A.A.."],
        &["...AAA", "...eAA", "D.AAA.", "DAAAA.", "..AA.."],
    ],
    palette: DINO.palette,
    lid: DINO.lid,
    rest: 0,
};

/// Penguins: a penguin, waddling with its flippers out.
static PENGUIN: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".AAwwAA.", ".AewweA.", "AAwoowAA", "AAwwwwAA", ".AwwwwA.", "..o..o..",
        ],
        &[
            "..AAAA..", ".AAwwAA.", ".AewweA.", "AAwoowAA", "A.wwww.A", ".AwwwwA.", ".o....o.",
        ],
    ],
    palette: &[
        ('e', INK),
        ('w', Rgb(255, 255, 255)),
        ('o', Rgb(251, 146, 60)),
        ('z', Rgb(148, 163, 184)),
    ],
    lid: 'z',
    rest: 0,
};

static MINI_PENGUIN: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "AewweA", "AwoowA", "AwwwwA", ".o..o."],
        &[".AAAA.", "AewweA", "AwoowA", ".wwww.", "o....o"],
    ],
    palette: PENGUIN.palette,
    lid: PENGUIN.lid,
    rest: 0,
};

/// Frogs: a frog with rosy cheeks, hopping.
static FROG: Sprite = Sprite {
    frames: &[
        &[
            ".ww..ww.", ".we..ew.", "AAAAAAAA", "AcDAADcA", "AADDDDAA", ".ALLLLA.", "AA....AA",
        ],
        &[
            ".ww..ww.", ".we..ew.", "AAAAAAAA", "AcDAADcA", "AADDDDAA", ".ALLLLA.", ".A.AA.A.",
        ],
    ],
    palette: &[
        ('e', INK),
        ('w', Rgb(255, 255, 255)),
        ('c', Rgb(251, 113, 133)),
        ('z', Rgb(148, 163, 184)),
    ],
    lid: 'z',
    rest: 0,
};

static MINI_FROG: Sprite = Sprite {
    frames: &[
        &["we..ew", "AAAAAA", "cDAADc", "AADDAA", "A.LL.A"],
        &["we..ew", "AAAAAA", "cDAADc", "AADDAA", ".A..A."],
    ],
    palette: FROG.palette,
    lid: FROG.lid,
    rest: 0,
};

/// Ghosts: an arcade ghost, looking from side to side.
static SPOOK: Sprite = Sprite {
    frames: &[
        &[
            "..AAAA..", ".AAAAAA.", "AwwAAwwA", "AweAAweA", "AAAAAAAA", "AAAAAAAA", "A.AA.AA.",
        ],
        &[
            "..AAAA..", ".AAAAAA.", "AwwAAwwA", "AewAAewA", "AAAAAAAA", "AAAAAAAA", ".AA.AA.A",
        ],
    ],
    palette: &[('e', Rgb(37, 99, 235)), ('w', Rgb(255, 255, 255))],
    lid: 'w',
    rest: 0,
};

static MINI_SPOOK: Sprite = Sprite {
    frames: &[
        &[".AAAA.", "AwwAww", "AweAwe", "AAAAAA", "A.AA.A"],
        &[".AAAA.", "wwAwwA", "ewAewA", "AAAAAA", ".A..A."],
    ],
    palette: SPOOK.palette,
    lid: SPOOK.lid,
    rest: 0,
};
