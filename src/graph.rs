//! Graph view. Each provider is a group with its mascot in the middle; every session in the
//! group is a mini mascot that moves with its own status (working, waiting, idle, blocked) next
//! to what it is doing, and its link to the provider carries traffic while it works. Dotted
//! links join agents that started one another or work in the same folder.
//!
//! Links are drawn with braille dots (2×4 per cell) so curves and moving packets are smooth.

use std::collections::HashMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use crate::board::{self, Fx, hash, put};
use crate::model::{Agent, AgentKind, Status};
use crate::sprites;
use crate::theme::{self, Rgb};
use crate::util;
use crate::view::{self, Doing};

pub struct Node<'a> {
    pub agent: &'a Agent,
    pub selected: bool,
    pub fx: Fx,
}

/// Something that can be selected in the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Provider(AgentKind),
    Agent(u32),
}

type Pt = (f64, f64);

/// Braille dot bits by (row, column) inside a cell.
const BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/// A braille layer; every cell keeps the color of its most important dot.
struct Dots {
    area: Rect,
    bits: Vec<u8>,
    color: Vec<Rgb>,
    prio: Vec<u8>,
}

impl Dots {
    fn new(area: Rect) -> Self {
        let n = usize::from(area.width) * usize::from(area.height);
        Self {
            area,
            bits: vec![0; n],
            color: vec![theme::BG; n],
            prio: vec![0; n],
        }
    }

    fn dot(&mut self, (x, y): Pt, color: Rgb, prio: u8) {
        let px = ((x - f64::from(self.area.x)) * 2.0).floor();
        let py = ((y - f64::from(self.area.y)) * 4.0).floor();
        if px < 0.0 || py < 0.0 {
            return;
        }
        let (px, py) = (px as usize, py as usize);
        let (cx, cy) = (px / 2, py / 4);
        let w = usize::from(self.area.width);
        if cx >= w || cy >= usize::from(self.area.height) {
            return;
        }
        let i = cy * w + cx;
        self.bits[i] |= BITS[py % 4][px % 2];
        if prio >= self.prio[i] {
            self.prio[i] = prio;
            self.color[i] = color;
        }
    }

    fn render(&self, buf: &mut Buffer) {
        let w = usize::from(self.area.width);
        for (i, &b) in self.bits.iter().enumerate() {
            if b == 0 {
                continue;
            }
            let pos = (self.area.x + (i % w) as u16, self.area.y + (i / w) as u16);
            if let (Some(cell), Some(ch)) =
                (buf.cell_mut(pos), char::from_u32(0x2800 + u32::from(b)))
            {
                cell.set_char(ch).set_fg(self.color[i].c());
            }
        }
    }
}

fn bezier(p: &[Pt; 4], u: f64) -> Pt {
    let v = 1.0 - u;
    let (a, b, c, d) = (v * v * v, 3.0 * v * v * u, 3.0 * v * u * u, u * u * u);
    (
        a * p[0].0 + b * p[1].0 + c * p[2].0 + d * p[3].0,
        a * p[0].1 + b * p[1].1 + c * p[2].1 + d * p[3].1,
    )
}

/// Leaves `from` and arrives at `to` horizontally, like a mind-map branch.
fn branch(from: Pt, to: Pt) -> [Pt; 4] {
    let dx = (to.0 - from.0) * 0.55;
    [from, (from.0 + dx, from.1), (to.0 - dx, to.1), to]
}

/// Visual length in columns (a row is about two columns tall).
fn length(c: &[Pt; 4]) -> f64 {
    let mut len = 0.0;
    let mut prev = c[0];
    for i in 1..=16 {
        let p = bezier(c, f64::from(i) / 16.0);
        len += ((p.0 - prev.0).powi(2) + ((p.1 - prev.1) * 2.0).powi(2)).sqrt();
        prev = p;
    }
    len
}

/// Draws a curve; dashed for quiet links.
fn stroke(dots: &mut Dots, c: &[Pt; 4], color: Rgb, prio: u8, dashed: bool) {
    let n = (length(c) * 4.0).max(8.0) as usize;
    for i in 0..=n {
        if dashed && (i / 3) % 2 == 1 {
            continue;
        }
        dots.dot(bezier(c, i as f64 / n as f64), color, prio);
    }
}

/// A bright streak at `u` (0..1) along a curve, its tail pointing back along `dir`.
fn packet(dots: &mut Dots, c: &[Pt; 4], u: f64, dir: f64, color: Rgb) {
    let step = 0.35 / length(c).max(1.0);
    for k in 0..4u8 {
        let v = u - dir * f64::from(k) * step;
        if (0.0..=1.0).contains(&v) {
            dots.dot(
                bezier(c, v),
                color.mix(theme::BG, f32::from(k) * 0.22),
                9 - k,
            );
        }
    }
}

/// Where an agent's animations start, so agents don't move in step.
pub fn phase_of(pid: u32) -> f64 {
    f64::from(pid % 97) * 0.731
}

/// How much fits on screen, from roomiest to tightest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Density {
    /// Boxed groups, big provider mascots, mini mascots with three lines of text.
    Full,
    /// No boxes, one-line provider labels.
    Medium,
    /// Like `Medium` with no blank row between sessions.
    Tight,
    /// One line per session.
    Compact,
}

impl Density {
    fn item_rows(self) -> u16 {
        if self == Density::Compact { 1 } else { 3 }
    }

    fn item_gap(self) -> u16 {
        u16::from(matches!(self, Density::Full | Density::Medium))
    }

    fn hub_rows(self) -> u16 {
        if self == Density::Full { 6 } else { 1 }
    }

    fn frame(self) -> u16 {
        if self == Density::Full { 2 } else { 0 }
    }
}

struct Group {
    kind: AgentKind,
    rect: Rect,
    cx: f64,
    cy: f64,
    members: Vec<usize>,
    /// Sessions that didn't fit on screen.
    hidden: usize,
    selected: bool,
}

/// A session on screen: where its icon sits, which side of the provider it hangs on, and the
/// curve linking it to the provider.
struct Item {
    node: usize,
    group: usize,
    x: u16,
    y: u16,
    right: bool,
    curve: [Pt; 4],
    /// Rows below the session for its sub-agents.
    subs: u16,
}

struct Graph {
    groups: Vec<Group>,
    items: Vec<Item>,
    density: Density,
}

/// Something on screen that can be clicked, and where.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub pick: Pick,
    pub area: Rect,
}

const MINI_W: u16 = 6;
/// Half the width of a provider mascot, in columns.
const HUB_HALF: f64 = 4.0;
/// Sub-agent rows under a session; more are counted on the last row.
const SUB_ROWS: usize = 3;

fn sub_rows(a: &Agent) -> u16 {
    a.session
        .as_ref()
        .map_or(0, |s| s.subagents.len().min(SUB_ROWS) as u16)
}

/// One way to lay the graph out: how dense, with or without sub-agent rows, and how many
/// sessions per side at most.
#[derive(Clone, Copy)]
struct Fit {
    density: Density,
    subs: bool,
    cap: usize,
}

fn hub_label(kind: AgentKind, n: usize) -> String {
    format!("{} ×{n}", kind.label())
}

fn hub_half(density: Density, kind: AgentKind, n: usize) -> f64 {
    if density == Density::Full {
        HUB_HALF
    } else {
        (hub_label(kind, n).width() + 2) as f64 / 2.0
    }
}

/// Provider groups stacked top to bottom, sessions split to both sides of the provider.
/// Related sessions (same folder, started-by) go on the same side so their links stay short.
fn layout(area: Rect, nodes: &[Node]) -> Graph {
    let mut kinds: Vec<AgentKind> = nodes.iter().map(|n| n.agent.kind).collect();
    kinds.sort();
    kinds.dedup();
    let related = |i: usize, j: usize| {
        let (a, b) = (nodes[i].agent, nodes[j].agent);
        a.parent_agent == Some(b.pid)
            || b.parent_agent == Some(a.pid)
            || (a.cwd.is_some() && a.cwd == b.cwd)
    };
    let mut side_of: HashMap<usize, bool> = HashMap::new();
    let sides: Vec<(AgentKind, Vec<usize>, Vec<usize>)> = kinds
        .iter()
        .map(|&k| {
            let mut members: Vec<usize> = (0..nodes.len())
                .filter(|&i| nodes[i].agent.kind == k)
                .collect();
            // Stable positions: oldest session first, so icons don't jump when statuses change.
            members.sort_by_key(|&i| (nodes[i].agent.started_at, nodes[i].agent.pid));
            let (mut rights, mut lefts) = (Vec::new(), Vec::new());
            for node in members {
                let partner = side_of
                    .iter()
                    .find(|(j, _)| related(node, **j))
                    .map(|(_, r)| *r);
                let right = partner.unwrap_or(rights.len() <= lefts.len());
                side_of.insert(node, right);
                if right {
                    rights.push(node)
                } else {
                    lefts.push(node)
                }
            }
            (k, rights, lefts)
        })
        .collect();

    let height = area.height.saturating_sub(1);
    let item_h = |node: usize, f: Fit| -> u16 {
        let subs = if f.subs {
            sub_rows(nodes[node].agent)
        } else {
            0
        };
        f.density.item_rows() + subs
    };
    let column_h = |column: &[usize], f: Fit| -> u16 {
        let shown = visible(column, f.cap, nodes);
        let n = shown.len() as u16;
        shown.iter().map(|&i| item_h(i, f)).sum::<u16>()
            + n.saturating_sub(1) * f.density.item_gap()
    };
    let group_height = |r: &[usize], l: &[usize], f: Fit| -> u16 {
        column_h(r, f).max(column_h(l, f)).max(f.density.hub_rows()) + f.density.frame()
    };
    let total = |f: Fit| -> u16 {
        sides
            .iter()
            .map(|(_, r, l)| group_height(r, l, f))
            .sum::<u16>()
            + sides.len().saturating_sub(1) as u16
    };
    let fit = |density: Density, subs: bool| Fit {
        density,
        subs,
        cap: usize::MAX,
    };
    // Sub-agent rows matter more than frames, and both more than blank rows.
    let fit = [
        fit(Density::Full, true),
        fit(Density::Medium, true),
        fit(Density::Tight, true),
        fit(Density::Tight, false),
        fit(Density::Compact, false),
    ]
    .into_iter()
    .find(|f| total(*f) <= height)
    .unwrap_or_else(|| {
        // Show as many sessions per side as fit; the rest become a "+N more" count.
        let most = sides
            .iter()
            .map(|(_, r, l)| r.len().max(l.len()))
            .max()
            .unwrap_or(1);
        let capped = |cap| Fit {
            cap,
            ..fit(Density::Compact, false)
        };
        let cap = (1..most)
            .rev()
            .find(|&c| total(capped(c)) <= height)
            .unwrap_or(1);
        capped(cap)
    });
    let density = fit.density;

    let spare = height.saturating_sub(total(fit));
    let gap = spare / (sides.len() as u16 + 1);
    let cx = f64::from(area.x) + f64::from(area.width) / 2.0;
    let reach = (f64::from(area.width) * 0.16).clamp(12.0, 26.0);

    let mut groups = Vec::new();
    let mut items = Vec::new();
    let mut y = area.y + gap;
    for (g, (kind, rights, lefts)) in sides.into_iter().enumerate() {
        let h = group_height(&rights, &lefts, fit);
        let rect = Rect::new(area.x, y, area.width, h);
        let inner_top = y + density.frame() / 2;
        let inner_h = h - density.frame();
        let cy = f64::from(inner_top) + f64::from(inner_h) / 2.0;
        let n = rights.len() + lefts.len();
        let half = hub_half(density, kind, n);
        let mut shown = 0;
        for (column, right) in [(&rights, true), (&lefts, false)] {
            let used = column_h(column, fit);
            let mut iy = inner_top + (inner_h.saturating_sub(used)) / 2;
            for node in visible(column, fit.cap, nodes) {
                let rows = density.item_rows();
                // Links attach to the mascot, not to the sub-agent rows under it.
                let mid = f64::from(iy) + f64::from(rows) / 2.0;
                let (x, curve) = if right {
                    let x = (cx + reach).round() as u16;
                    (x, branch((cx + half + 0.5, cy), (f64::from(x) - 0.3, mid)))
                } else {
                    let w = if density == Density::Compact {
                        1
                    } else {
                        MINI_W
                    };
                    let x = (cx - reach).round() as u16 - w;
                    (
                        x,
                        branch((cx - half - 0.5, cy), (f64::from(x + w) + 0.3, mid)),
                    )
                };
                let item_rows = item_h(node, fit);
                items.push(Item {
                    node,
                    group: g,
                    x,
                    y: iy,
                    right,
                    curve,
                    subs: item_rows - rows,
                });
                shown += 1;
                iy += item_rows + density.item_gap();
            }
        }
        let mut members = rights;
        members.extend(lefts);
        groups.push(Group {
            kind,
            rect,
            cx,
            cy,
            hidden: n - shown,
            members,
            selected: false,
        });
        y += h + 1 + gap;
    }
    Graph {
        groups,
        items,
        density,
    }
}

/// The sessions shown when a column holds more than `cap`: the selected one and those needing
/// attention first. They keep their usual oldest-first order on screen.
fn visible(column: &[usize], cap: usize, nodes: &[Node]) -> Vec<usize> {
    if column.len() <= cap {
        return column.to_vec();
    }
    let mut pick = column.to_vec();
    pick.sort_by_key(|&i| (!nodes[i].selected, nodes[i].agent.status.rank()));
    pick.truncate(cap);
    column
        .iter()
        .copied()
        .filter(|i| pick.contains(i))
        .collect()
}

/// Where links attach to an item: the middle of its icon.
fn anchor(it: &Item, d: Density) -> Pt {
    let w = if d == Density::Compact {
        1.0
    } else {
        f64::from(MINI_W)
    };
    (
        f64::from(it.x) + w / 2.0,
        f64::from(it.y) + f64::from(d.item_rows()) / 2.0,
    )
}

/// A relationship between two sessions. Same-side pairs bow inward like a bracket; pairs on
/// opposite sides dip under the providers instead of cutting through the mascots.
fn link(a: &Item, b: &Item, d: Density, floor: f64) -> [Pt; 4] {
    let (pa, pb) = (anchor(a, d), anchor(b, d));
    if a.right == b.right {
        let pull = if a.right { -8.0 } else { 8.0 };
        return [pa, (pa.0 + pull, pa.1), (pb.0 + pull, pb.1), pb];
    }
    let low = floor.max(pa.1.max(pb.1) + 1.0);
    [pa, (pa.0, low + 2.0), (pb.0, low + 2.0), pb]
}

fn edge_style(a: &Agent, t: f64) -> (Rgb, bool) {
    let sc = theme::status(a.status);
    match a.status {
        Status::Working => (
            sc.mix(theme::agent(a.kind), 0.35).mix(theme::BG, 0.25),
            false,
        ),
        Status::Input => (sc.mix(theme::BG, 0.65 * theme::pulse(t, 1.2)), false),
        Status::Waiting => (sc.mix(theme::BG, 0.45), false),
        Status::Failed => (sc.mix(theme::BG, 0.4), false),
        Status::Idle => (theme::FAINT, true),
        Status::Running => (theme::DIM.mix(theme::BG, 0.45), true),
    }
}

/// The status a provider shows: the most urgent among its sessions.
fn group_status(agents: &[&Agent]) -> Status {
    [
        Status::Input,
        Status::Working,
        Status::Waiting,
        Status::Failed,
        Status::Idle,
    ]
    .into_iter()
    .find(|s| agents.iter().any(|a| a.status == *s))
    .unwrap_or(Status::Running)
}

/// Faint twinkling stars behind everything.
fn stars(area: Rect, t: f64) -> Dots {
    let mut dots = Dots::new(area);
    let count = usize::from(area.width) * usize::from(area.height) / 70;
    for i in 0..count as u64 {
        let h = hash(i * 7919 + 17);
        let x = f64::from(area.x) + (h % 1000) as f64 / 1000.0 * f64::from(area.width);
        let y = f64::from(area.y) + ((h >> 10) % 1000) as f64 / 1000.0 * f64::from(area.height);
        let twinkle = theme::pulse(
            t + ((h >> 20) % 70) as f64 / 10.0,
            3.0 + ((h >> 28) % 4) as f64,
        );
        if twinkle > 0.3 {
            dots.dot((x, y), theme::FAINT.mix(theme::BG, 1.0 - twinkle * 0.7), 1);
        }
    }
    dots
}

/// Draws the graph and returns what can be selected, in on-screen order (each provider
/// followed by its sessions) with where it is, for the keyboard and the mouse.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    nodes: &[Node],
    hub: Option<AgentKind>,
    t: f64,
) -> Vec<Target> {
    if nodes.is_empty() || area.width < 60 || area.height < 8 {
        return Vec::new();
    }
    let mut g = layout(area, nodes);
    for group in &mut g.groups {
        group.selected = hub == Some(group.kind);
    }
    let d = g.density;
    // The last row is the legend; links and rings stay above it.
    let canvas = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let mut dots = Dots::new(canvas);
    let by_pid: HashMap<u32, &Item> = g
        .items
        .iter()
        .map(|it| (nodes[it.node].agent.pid, it))
        .collect();
    let floor = f64::from(canvas.bottom().saturating_sub(2));

    // Agents started by other agents.
    for it in &g.items {
        if let Some(parent) = nodes[it.node]
            .agent
            .parent_agent
            .and_then(|pp| by_pid.get(&pp))
        {
            let lit = nodes[it.node].selected || nodes[parent.node].selected;
            let color = Rgb(226, 232, 240).mix(theme::BG, if lit { 0.15 } else { 0.55 });
            stroke(
                &mut dots,
                &link(parent, it, d, floor),
                color,
                if lit { 5 } else { 3 },
                true,
            );
        }
    }
    // Agents working in the same folder may step on each other's changes.
    for (i, a) in g.items.iter().enumerate() {
        for b in &g.items[i + 1..] {
            let (na, nb) = (&nodes[a.node], &nodes[b.node]);
            if na.agent.cwd.is_none() || na.agent.cwd != nb.agent.cwd {
                continue;
            }
            let lit = na.selected || nb.selected;
            let color = theme::BRANCH.mix(theme::BG, if lit { 0.2 } else { 0.65 });
            stroke(
                &mut dots,
                &link(a, b, d, floor),
                color,
                if lit { 5 } else { 3 },
                true,
            );
        }
    }

    for (gi, group) in g.groups.iter().enumerate() {
        let agents: Vec<&Agent> = group.members.iter().map(|&i| nodes[i].agent).collect();
        let status = group_status(&agents);
        // A ring breathes around a provider whose sessions are busy or blocked, kept inside
        // its group's frame.
        if d == Density::Full && matches!(status, Status::Working | Status::Input) {
            let p = f64::from(theme::pulse(t + gi as f64, 1.6));
            let (rx, ry) = (7.2 + 0.9 * p, 3.4 + 0.4 * p);
            let color = if status == Status::Input {
                theme::status(Status::Input).mix(theme::BG, 0.25 + 0.4 * p as f32)
            } else {
                theme::agent(group.kind).mix(theme::BG, 0.5)
            };
            let (top, bottom) = (
                f64::from(group.rect.y) + 1.0,
                f64::from(group.rect.bottom()) - 1.0,
            );
            for i in (0..96).step_by(2) {
                let a = f64::from(i) / 96.0 * std::f64::consts::TAU + t * 0.3;
                let pt = (group.cx + rx * a.cos(), group.cy + ry * a.sin());
                if (top..bottom).contains(&pt.1) {
                    dots.dot(pt, color, 2);
                }
            }
        }
        for it in g.items.iter().filter(|it| it.group == gi) {
            let n = &nodes[it.node];
            let a = n.agent;
            let (color, dashed) = edge_style(a, t);
            let color = color.mix(theme::BG, 1.0 - theme::ease_out(n.fx.appear));
            let prio = if n.selected { 6 } else { 4 };
            stroke(&mut dots, &it.curve, color, prio, dashed);
            // Traffic while the model works: requests travel to the provider, responses come
            // back. A running tool is local work, so its link stays quiet.
            let tool = matches!(view::doing(a), Some(Doing::Tool { .. }));
            if a.status == Status::Working && !tool {
                let ph = phase_of(a.pid);
                let up = 1.0 - (t * 0.55 + ph).fract();
                let down = (t * 0.55 + ph + 0.5).fract();
                packet(
                    &mut dots,
                    &it.curve,
                    up,
                    -1.0,
                    theme::agent(a.kind).mix(theme::WHITE, 0.55),
                );
                packet(
                    &mut dots,
                    &it.curve,
                    down,
                    1.0,
                    theme::status(Status::Working).mix(theme::WHITE, 0.45),
                );
            }
        }
    }

    if d == Density::Full {
        for group in &g.groups {
            group_box(buf, group, nodes, t);
        }
    }
    stars(canvas, t).render(buf);
    dots.render(buf);
    for (gi, group) in g.groups.iter().enumerate() {
        draw_hub(buf, canvas, group, nodes, t, gi, d);
    }
    for it in &g.items {
        draw_item(buf, canvas, it, &nodes[it.node], t, d);
    }
    legend(buf, area);

    // Clickable areas in on-screen order: each provider, then its sessions.
    let mut targets = Vec::new();
    for (gi, group) in g.groups.iter().enumerate() {
        let hub = if d == Density::Full {
            let x = (group.cx - HUB_HALF).round().max(0.0) as u16;
            let y = (group.cy - 3.0).round().max(f64::from(canvas.y)) as u16;
            Rect::new(x.saturating_sub(1), y, sprites::WIDTH + 2, 6)
        } else {
            let w = hub_label(group.kind, group.members.len()).width() as u16 + 2;
            let x = (group.cx - f64::from(w) / 2.0).round().max(0.0) as u16;
            Rect::new(x, group.cy.floor() as u16, w, 1)
        };
        targets.push(Target {
            pick: Pick::Provider(group.kind),
            area: hub.intersection(canvas),
        });
        let mut items: Vec<&Item> = g.items.iter().filter(|it| it.group == gi).collect();
        items.sort_by_key(|it| (it.y, it.right));
        for it in items {
            let rows = d.item_rows() + it.subs;
            let icon = if d == Density::Compact { 1 } else { MINI_W };
            let (x0, x1) = if it.right {
                (it.x.saturating_sub(1), canvas.right())
            } else {
                (canvas.x, it.x + icon + 1)
            };
            targets.push(Target {
                pick: Pick::Agent(nodes[it.node].agent.pid),
                area: Rect::new(x0, it.y, x1.saturating_sub(x0), rows).intersection(canvas),
            });
        }
    }
    targets
}

/// The faint frame that makes a provider and its sessions one group.
fn group_box(buf: &mut Buffer, group: &Group, nodes: &[Node], t: f64) {
    let agents: Vec<&Agent> = group.members.iter().map(|&i| nodes[i].agent).collect();
    let mut color = theme::agent(group.kind).mix(theme::BG, 0.72);
    if group_status(&agents) == Status::Input {
        color = color.mix(theme::status(Status::Input), 0.35 * theme::pulse(t, 1.2));
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color.c()))
        .render(group.rect, buf);
}

fn draw_hub(
    buf: &mut Buffer,
    area: Rect,
    group: &Group,
    nodes: &[Node],
    t: f64,
    index: usize,
    d: Density,
) {
    let agents: Vec<&Agent> = group.members.iter().map(|&i| nodes[i].agent).collect();
    let status = group_status(&agents);
    let ac = theme::agent(group.kind);
    let name = hub_label(group.kind, agents.len());
    let center = |w: usize| (group.cx - w as f64 / 2.0).round().max(0.0) as u16;
    let inside = |y: u16| y < area.bottom();

    if d != Density::Full {
        let y = group.cy.floor() as u16;
        if !inside(y) {
            return;
        }
        let mut bg = ac.mix(theme::BG, 0.55);
        if status == Status::Input {
            bg = bg.mix(theme::status(Status::Input), 0.5 * theme::pulse(t, 1.2));
        }
        let fg = if group.selected {
            bg = ac.mix(theme::WHITE, 0.15);
            theme::INK
        } else {
            theme::WHITE
        };
        let pill = format!(" {name} ");
        let style = Style::new()
            .fg(fg.c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD);
        put(
            buf,
            center(pill.width()),
            y,
            &pill,
            pill.width() as u16,
            style,
        );
        if group.hidden > 0 && inside(y + 1) {
            let more = format!("+{} more", group.hidden);
            put(
                buf,
                center(more.width()),
                y + 1,
                &more,
                more.width() as u16,
                Style::new().fg(theme::DIM.c()),
            );
        }
        return;
    }

    let sprite = sprites::for_kind(group.kind);
    let (pose, dx) = board::pose(status, group.kind, sprite, t, index as f64 * 1.7, false);
    let left = (group.cx - HUB_HALF).round().max(0.0) as u16;
    let x = (i32::from(left) + i32::from(dx)).max(0) as u16;
    let y = (group.cy - 3.0).round().max(f64::from(area.y)) as u16;
    sprite.draw(buf, x, y, area, &pose, theme::BG);
    let label = if group.selected {
        // Corner brackets around the selected provider, and its name lit up.
        let c = Style::new().fg(ac.mix(theme::WHITE, 0.3).c());
        let (l, r, bottom) = (left.saturating_sub(1), left + sprite.width(), y + 3);
        for (cx, cy, g) in [(l, y, "╭"), (r, y, "╮"), (l, bottom, "╰"), (r, bottom, "╯")] {
            if inside(cy) {
                put(buf, cx, cy, g, 1, c);
            }
        }
        Style::new()
            .fg(theme::INK.c())
            .bg(ac.c())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(ac.c()).add_modifier(Modifier::BOLD)
    };
    if inside(y + 4) {
        let name = if group.selected {
            format!(" {name} ")
        } else {
            name
        };
        put(
            buf,
            center(name.width()),
            y + 4,
            &name,
            name.width() as u16,
            label,
        );
    }
    if inside(y + 5) {
        // How many sessions are in each state, most urgent first.
        let mut parts: Vec<(String, Rgb)> = Vec::new();
        for s in Status::ALL {
            let n = agents.iter().filter(|a| a.status == s).count();
            if n > 0 {
                parts.push((format!("{}{n}", s.symbol()), theme::status(s)));
            }
        }
        let width: usize = parts
            .iter()
            .map(|(p, _)| p.width() + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let mut tx = center(width);
        for (p, c) in parts {
            tx = put(buf, tx, y + 5, &p, p.width() as u16, Style::new().fg(c.c())) + 1;
        }
    }
}

/// Sub-agents as a little chain: `╌●╌●` (running) or `·` (done).
fn chain(a: &Agent, t: f64) -> Vec<(String, Rgb)> {
    let Some(s) = &a.session else {
        return Vec::new();
    };
    let ac = theme::agent(a.kind);
    s.subagents
        .iter()
        .take(5)
        .enumerate()
        .flat_map(|(i, sub)| {
            let bright = theme::pulse(t * 1.5 - i as f64 * 0.4, 1.0);
            let wire = if sub.running {
                ac.mix(theme::BG, 0.6 - 0.4 * bright)
            } else {
                theme::FAINT
            };
            let (glyph, color) = if sub.running {
                ("●", ac.mix(theme::WHITE, 0.5 * bright))
            } else if sub.failed {
                ("✕", theme::status(Status::Failed))
            } else {
                ("·", theme::DIM)
            };
            [("╌".to_owned(), wire), (glyph.to_owned(), color)]
        })
        .collect()
}

/// A run of styled text, laid out left to right or right-aligned against `x`.
fn line(buf: &mut Buffer, x: u16, y: u16, right: bool, parts: &[(String, Style)]) {
    let width: u16 = parts.iter().map(|(s, _)| s.width() as u16).sum();
    let mut cx = if right { x } else { x.saturating_sub(width) };
    for (s, style) in parts {
        cx = put(buf, cx, y, s, s.width() as u16, *style);
    }
}

fn status_line_symbol(a: &Agent, t: f64) -> String {
    match a.status {
        Status::Working => board::spinner(t + phase_of(a.pid)).to_string(),
        s => s.symbol().to_owned(),
    }
}

fn draw_item(buf: &mut Buffer, area: Rect, it: &Item, n: &Node, t: f64, d: Density) {
    let a = n.agent;
    if it.y >= area.bottom() {
        return;
    }
    let vis = theme::ease_out(n.fx.appear);
    let fade = |c: Rgb| c.mix(theme::BG, 1.0 - vis).c();
    let sc = theme::status(a.status);
    let mut sc_flash = sc;
    if let Some(f) = n.fx.flash {
        sc_flash = theme::WHITE.mix(sc, theme::ease_out(f));
    }
    let bg = if n.selected {
        theme::CARD_SELECTED
    } else {
        theme::BG
    };
    let ph = phase_of(a.pid);

    // Room for text between the icon and the edge of the screen (or the group's frame).
    let icon_w = if d == Density::Compact { 1 } else { MINI_W };
    let text_x = if it.right {
        it.x + icon_w + 2
    } else {
        it.x.saturating_sub(2)
    };
    let pad = 1 + d.frame() / 2;
    let room = if it.right {
        area.right().saturating_sub(text_x + pad)
    } else {
        text_x.saturating_sub(area.x + pad)
    } as usize;

    let doing = view::doing(a);
    // With its sub-agents listed underneath, a session's own line says what it works on.
    let activity = if it.subs > 0 && !matches!(a.status, Status::Input | Status::Failed) {
        a.title()
            .map(|t| util::one_line(t, 300))
            .unwrap_or_default()
    } else {
        view::activity_cell(a)
    };
    let detail_color = match a.status {
        Status::Working => theme::TEXT.mix(sc, 0.3),
        Status::Input | Status::Failed => sc,
        _ => theme::MUTED,
    };
    // The chain of sub-agents after the name gives way to the tree when there is room for it.
    let subs = if it.subs > 0 { Vec::new() } else { chain(a, t) };
    let subs_w: usize = subs.iter().map(|(s, _)| s.width()).sum();
    let style = |c: Rgb| Style::new().fg(fade(c)).bg(bg.c());

    if d == Density::Compact {
        let glyph = match (a.status, &doing) {
            (Status::Working, Some(Doing::Thinking)) => board::bubble(t + ph).0.to_owned(),
            (Status::Working, Some(Doing::Tool { kind, .. })) => kind.icon().to_owned(),
            (Status::Working, None) => "●".to_owned(),
            (Status::Input, _) if (t * 2.5) as i64 % 2 == 1 => "◇".to_owned(),
            (s, _) => s.symbol().to_owned(),
        };
        put(
            buf,
            it.x,
            it.y,
            &glyph,
            1,
            style(sc_flash).add_modifier(Modifier::BOLD),
        );
        let project = util::truncate(a.name(), room.saturating_sub(subs_w).max(4));
        let detail = fit(&activity, room.saturating_sub(project.width() + subs_w + 2));
        let mut parts = vec![(project, style(theme::TEXT).add_modifier(Modifier::BOLD))];
        if let Some(detail) = detail {
            parts.push(("  ".into(), style(theme::TEXT)));
            parts.push((detail, style(detail_color)));
        }
        parts.extend(subs.into_iter().map(|(s, c)| (s, style(c))));
        if !it.right {
            parts.reverse();
        }
        line(buf, text_x, it.y, it.right, &parts);
        return;
    }

    // The session's own mini mascot, moving with its status.
    let sprite = sprites::mini_for_kind(a.kind);
    let (mut pose, dx) = board::pose(a.status, a.kind, sprite, t, ph, false);
    pose.gray = pose.gray.max(1.0 - vis);
    let x = (i32::from(it.x) + i32::from(dx)).max(0) as u16;
    sprite.draw(buf, x, it.y, area, &pose, theme::BG);
    let mark_x = if it.right {
        it.x + MINI_W
    } else {
        it.x.saturating_sub(1)
    };
    mark(buf, mark_x, it.y, a, t, ph);
    if n.selected {
        // Corner brackets around the selected mascot.
        let c = Style::new().fg(theme::agent(a.kind).mix(theme::WHITE, 0.3).c());
        let (l, r) = (it.x.saturating_sub(1), it.x + MINI_W);
        let bottom = it.y + 2;
        let (top_l, top_r) = if it.right { ("╭", "") } else { ("", "╮") };
        if it.right {
            put(buf, l, it.y, top_l, 1, c);
            put(buf, l, bottom, "╰", 1, c);
        } else {
            put(buf, r, it.y, top_r, 1, c);
            put(buf, r, bottom, "╯", 1, c);
        }
    }

    // Line 1: its name and sub-agents.
    let project = util::truncate(a.name(), room.saturating_sub(subs_w + 1).max(4));
    let mut first = vec![(project, style(theme::TEXT).add_modifier(Modifier::BOLD))];
    if !subs.is_empty() {
        first.push((" ".into(), style(theme::TEXT)));
        first.extend(subs.into_iter().map(|(s, c)| (s, style(c))));
    }

    // Line 2: status and what it is doing: thinking, or which tool with what, and for how long.
    let elapsed = a
        .session
        .as_ref()
        .and_then(|s| s.turn_since)
        .map(|since| chrono::Utc::now() - since)
        .filter(|d| d.num_seconds() >= 3)
        .map(util::fmt_duration);
    let (badge, detail) = match &doing {
        Some(Doing::Thinking) => (format!("{} thinking", board::spinner(t + ph)), {
            let title = a.title().map(|t| util::one_line(t, 300));
            title.unwrap_or_default()
        }),
        Some(Doing::Tool { kind, name, arg }) => (
            format!("{} {name}", kind.icon()),
            arg.as_deref()
                .map(|a| util::one_line(a, 300))
                .unwrap_or_default(),
        ),
        None => (
            format!("{} {}", status_line_symbol(a, t), a.status.label()),
            activity,
        ),
    };
    let mut used = badge.width();
    let mut second = vec![(badge, style(sc_flash).add_modifier(Modifier::BOLD))];
    if let Some(e) = elapsed.filter(|e| doing.is_some() && used + e.width() < room) {
        used += e.width() + 1;
        second.push((" ".into(), style(theme::DIM)));
        second.push((e, style(theme::DIM)));
    }
    if let Some(detail) = fit(&detail, room.saturating_sub(used + 2)) {
        second.push(("  ".into(), style(theme::TEXT)));
        second.push((detail, style(detail_color)));
    }

    // Line 3: model, last activity and branch, as many as fit.
    let s = a.session.as_ref();
    let facts = [
        s.and_then(|s| s.model.clone()),
        a.last_activity()
            .map(|at| format!("{} ago", util::fmt_ago(Some(at), chrono::Utc::now()))),
        s.and_then(|s| s.git_branch.as_deref())
            .map(|b| format!("⌥ {b}")),
    ];
    let mut meta = String::new();
    for fact in facts.into_iter().flatten() {
        let sep = if meta.is_empty() { "" } else { " · " };
        let Some(fact) = fit(&fact, room.saturating_sub(meta.width() + sep.width())) else {
            break;
        };
        meta = format!("{meta}{sep}{fact}");
    }
    let third = vec![(meta, style(theme::DIM))];

    let mut lines = [first, second, third];
    if !it.right {
        for parts in &mut lines {
            parts.reverse();
        }
    }
    if n.selected {
        // Highlight behind the text, one column wider on each side.
        let widest = lines
            .iter()
            .map(|parts| parts.iter().map(|(s, _)| s.width()).sum::<usize>())
            .max()
            .unwrap_or(0) as u16;
        let x0 = if it.right {
            text_x - 1
        } else {
            text_x.saturating_sub(widest + 1)
        };
        let rect = Rect::new(x0, it.y, widest + 2, 3).intersection(area);
        buf.set_style(rect, Style::new().bg(theme::CARD_SELECTED.c()));
    }
    for (dy, parts) in (0..).zip(&lines) {
        line(buf, text_x, it.y + dy, it.right, parts);
    }
    if it.subs > 0 {
        sub_tree(buf, area, it, a, t, (text_x, room), vis);
    }
}

/// A session's sub-agents on the rows under it, each on a branch that leaves the session's
/// mascot. A spark runs down the branch of a sub-agent that is still at work; its icon shows
/// whether it is thinking, running a tool or waiting for approval.
fn sub_tree(
    buf: &mut Buffer,
    area: Rect,
    it: &Item,
    a: &Agent,
    t: f64,
    (text_x, room): (u16, usize),
    vis: f32,
) {
    let Some(s) = &a.session else { return };
    let ac = theme::agent(a.kind);
    let fg = |c: Rgb| Style::new().fg(c.mix(theme::BG, 1.0 - vis).c());
    let rows = usize::from(it.subs);
    let more = s.subagents.len().saturating_sub(rows - 1);
    // Columns: the trunk under the mascot, three of wire, then the sub-agent's icon.
    let trunk = if it.right { it.x + 2 } else { it.x + 3 };
    let wire: [u16; 3] = if it.right {
        [it.x + 3, it.x + 4, it.x + 5]
    } else {
        [it.x + 2, it.x + 1, it.x]
    };
    let icon_x = if it.right {
        it.x + MINI_W
    } else {
        it.x.saturating_sub(1)
    };
    for k in 0..rows {
        let y = it.y + 3 + k as u16;
        if y >= area.bottom() {
            break;
        }
        let last = k + 1 == rows;
        let sub = if last && more > 1 {
            None
        } else {
            s.subagents.get(k)
        };
        let live = sub.is_some_and(|s| s.running);
        let wire_color = if live {
            ac.mix(theme::BG, 0.35)
        } else {
            theme::FAINT
        };
        let joint = match (it.right, last) {
            (true, false) => "├",
            (true, true) => "╰",
            (false, false) => "┤",
            (false, true) => "╯",
        };
        put(buf, trunk, y, joint, 1, fg(wire_color));
        let spark = ((t * 5.0 + k as f64 * 0.6) as usize) % 4;
        for (i, &x) in wire.iter().enumerate() {
            let color = if live && i == spark {
                ac.mix(theme::WHITE, 0.55)
            } else {
                wire_color
            };
            put(buf, x, y, "─", 1, fg(color));
        }

        let mut parts: Vec<(String, Style)> = Vec::new();
        match sub {
            Some(sub) => {
                let (glyph, color) = board::sub_icon(sub, ac, t + k as f64 * 0.37);
                put(
                    buf,
                    icon_x,
                    y,
                    glyph,
                    1,
                    fg(color).add_modifier(Modifier::BOLD),
                );
                let name = util::truncate(&sub.name, 16);
                let (name_color, text_color) = match (sub.running, sub.failed) {
                    (_, true) => (theme::status(Status::Failed), theme::status(Status::Failed)),
                    (true, _) => (ac, theme::MUTED),
                    (false, _) => (theme::DIM, theme::DIM),
                };
                let what = sub
                    .activity
                    .as_deref()
                    .or(sub.task.as_deref())
                    .map(|w| util::one_line(w, 200))
                    .unwrap_or_default();
                let what = fit(&what, room.saturating_sub(name.width() + 2));
                parts.push((name, fg(name_color).add_modifier(Modifier::BOLD)));
                if let Some(what) = what {
                    parts.push(("  ".into(), fg(text_color)));
                    parts.push((what, fg(text_color)));
                }
            }
            None => parts.push((format!("+{more} more"), fg(theme::DIM))),
        }
        if !it.right {
            parts.reverse();
        }
        line(buf, text_x, y, it.right, &parts);
    }
}

/// `s` cut to `room` columns, or nothing when too little of it would show. Short text such as
/// "3m ago" is all or nothing.
fn fit(s: &str, room: usize) -> Option<String> {
    let w = s.width();
    let needed = if w <= 12 { w } else { 6 };
    (w > 0 && room >= needed).then(|| util::truncate(s, room))
}

/// One status mark beside a mini mascot: thought bubbles, a turning wheel for a tool,
/// sparkles, `!`, `✓`, rising `z`.
pub fn mark(buf: &mut Buffer, x: u16, y: u16, a: &Agent, t: f64, ph: f64) {
    let sc = theme::status(a.status);
    let ac = theme::agent(a.kind);
    let bold = Modifier::BOLD;
    let (glyph, dy, color) = match (a.status, view::doing(a)) {
        (Status::Working, Some(Doing::Thinking)) => {
            let (glyph, up) = board::bubble(t + ph);
            (glyph, 2 - up, theme::WHITE.mix(ac, 0.4))
        }
        (Status::Working, Some(Doing::Tool { .. })) => {
            (board::wheel(t + ph), 1, ac.mix(theme::WHITE, 0.4))
        }
        (Status::Working, None) => {
            let h = hash((t * 3.0 + ph) as u64 + u64::from(a.pid));
            let g = ["✶", "⋆", "·", "∘"][(h % 4) as usize];
            (g, ((h >> 3) % 3) as u16, ac.mix(theme::WHITE, 0.5))
        }
        (Status::Input, _) if (t * 2.5) as i64 % 2 == 0 => ("!", 0, sc),
        (Status::Waiting, _) => ("✓", 0, sc.mix(theme::BG, 0.4 * theme::pulse(t + ph, 2.0))),
        (Status::Idle, _) => match ((t + ph) / 0.9) as i64 % 3 {
            0 => ("z", 2, theme::DIM),
            1 => ("z", 1, theme::DIM),
            _ => ("Z", 0, theme::DIM),
        },
        (Status::Failed, _) => ("✕", 0, sc),
        _ => return,
    };
    put(
        buf,
        x,
        y + dy,
        glyph,
        1,
        Style::new().fg(color.c()).add_modifier(bold),
    );
}

fn legend(buf: &mut Buffer, area: Rect) {
    let y = area.bottom().saturating_sub(1);
    let dim = Style::new().fg(theme::DIM.c());
    let items: [(&str, Rgb, &str); 5] = [
        ("⠒⠒", theme::status(Status::Working), "active"),
        ("⠒ ⠒", theme::FAINT, "quiet"),
        ("╌●", theme::MUTED, "sub-agents"),
        ("⠉⠉", Rgb(226, 232, 240), "started by"),
        ("⠉⠉", theme::BRANCH, "same folder"),
    ];
    let mut x = area.x + 1;
    for (m, color, text) in items {
        x = put(
            buf,
            x,
            y,
            m,
            4,
            Style::new().fg(color.mix(theme::BG, 0.3).c()),
        );
        x = put(buf, x + 1, y, text, 30, dim) + 3;
    }
    let hint = "select a provider for usage ";
    let w = hint.width() as u16;
    if x + w <= area.right() {
        put(buf, area.right() - w, y, hint, w, dim);
    }
}
