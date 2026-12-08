//! The Jira view: tickets, where each belongs, who could take it; assign by hand or let
//! autopilot hand tickets to free agents.

use chrono::Utc;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use crate::board::{self, put};
use crate::dispatch::{Candidate, Dispatcher, Plan};
use crate::jira::{Assignee, Config};
use crate::mcp;
use crate::model::Status;
use crate::theme::{self, Rgb};
use crate::util;

#[derive(Default)]
pub struct View {
    pub selected: usize,
    /// Which candidate of the selected ticket.
    pub choice: usize,
}

impl View {
    pub fn plan<'a>(&self, d: &'a Dispatcher) -> Option<&'a Plan> {
        d.plans.get(self.selected)
    }

    pub fn candidate<'a>(&self, d: &'a Dispatcher) -> Option<&'a Candidate> {
        let p = self.plan(d)?;
        p.candidates
            .get(self.choice.min(p.candidates.len().saturating_sub(1)))
    }

    pub fn move_ticket(&mut self, d: &Dispatcher, delta: isize) {
        let n = d.plans.len();
        if n == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, n as isize - 1) as usize;
        self.choice = 0;
    }

    pub fn move_choice(&mut self, d: &Dispatcher, delta: isize) {
        let n = self.plan(d).map_or(0, |p| p.candidates.len());
        if n == 0 {
            return;
        }
        self.choice = (self.choice as isize + delta).rem_euclid(n as isize) as usize;
    }
}

fn priority_color(p: Option<&str>) -> Rgb {
    match p.map(str::to_lowercase).as_deref() {
        Some("highest" | "blocker" | "critical") => theme::status(Status::Failed),
        Some("high" | "major") => Rgb(251, 146, 60),
        Some("medium") => theme::status(Status::Waiting),
        _ => theme::DIM,
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, d: &Dispatcher, v: &View, t: f64) {
    let accent = theme::accents()[1];
    let ago = d
        .fetched
        .map(|at| format!("checked {} ago", util::fmt_duration(Utc::now() - at)))
        .unwrap_or_default();
    let source = d.source.clone().unwrap_or_default();
    let mut right = vec![Span::styled(
        format!(
            " {} {ago} ",
            if d.loading() {
                board::spinner(t).to_string()
            } else {
                String::new()
            }
        ),
        Style::new().fg(theme::DIM.c()),
    )];
    let (label, bg) = if d.autopilot && !d.autopilot_ok() {
        (" ◉ autopilot waits: assignee me ", theme::FAINT)
    } else if d.autopilot {
        let pulse = theme::pulse(t, 1.6);
        (
            " ◉ AUTOPILOT ON ",
            theme::status(Status::Working).mix(theme::WHITE, 0.25 * pulse),
        )
    } else {
        (" ○ autopilot off ", theme::FAINT)
    };
    let fg = if d.autopilot {
        theme::INK
    } else {
        theme::MUTED
    };
    right.push(Span::styled(
        label,
        Style::new()
            .fg(fg.c())
            .bg(bg.c())
            .add_modifier(Modifier::BOLD),
    ));
    right.push(Span::raw(" "));
    // Jira gives at most 50 at a time: with that many there may be more.
    let count = match d.plans.len() {
        n if n >= 50 => format!("{n}+"),
        n => n.to_string(),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BORDER.mix(accent, 0.4).c()))
        .title(Line::styled(
            format!(
                " Jira · {count} tickets {} ",
                if source.is_empty() {
                    String::new()
                } else {
                    format!("· {source} ")
                }
            ),
            Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
        ))
        .title_top(Line::from(right).right_aligned());
    let inner = block.inner(area);
    block.render(area, buf);
    let x0 = inner.x + 1;
    let right_x = inner.right().saturating_sub(1);
    let dim = Style::new().fg(theme::DIM.c());
    let text = Style::new().fg(theme::TEXT.c());
    // What the tickets are narrowed to (`f` changes it), then the rest below.
    let mut x = x0 + 1;
    let f = &d.filters;
    let project = f.project.clone().unwrap_or_else(|| "all".into());
    for (name, value) in [
        ("assignee", f.assignee.label()),
        ("status", f.status.label()),
        ("project", project),
    ] {
        x = put(
            buf,
            x,
            inner.y,
            &format!("{name} "),
            right_x.saturating_sub(x),
            dim,
        );
        x = put(
            buf,
            x,
            inner.y,
            &value,
            right_x.saturating_sub(x),
            Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
        ) + 3;
    }
    if d.config.as_ref().is_some_and(|c| c.jql.is_some()) {
        // The filters narrow the JQL in the settings.
        x = put(
            buf,
            x,
            inner.y,
            "within your jql",
            right_x.saturating_sub(x),
            dim,
        ) + 3;
    }
    put(
        buf,
        x,
        inner.y,
        "f filter",
        right_x.saturating_sub(x),
        Style::new().fg(theme::FAINT.c()),
    );
    let inner = Rect {
        y: inner.y + 1,
        height: inner.height.saturating_sub(1),
        ..inner
    };
    // Whose a ticket is only says something when they aren't all yours.
    let whose = f.assignee != Assignee::Me;
    let asking = d.loading().then(|| match mcp::signing_in() {
        Some(_) => format!(
            "{} waiting for you to sign in to Atlassian in the browser…",
            board::spinner(t)
        ),
        None => format!("{} asking Jira…", board::spinner(t)),
    });

    if d.config.is_none() || (d.plans.is_empty() && d.error.is_some()) {
        let msg = d.error.clone().unwrap_or_default();
        let path = util::short_path(&Config::path());
        let code = Style::new().fg(theme::BRANCH.c());
        let lines: [(String, Style); 9] = [
            (
                asking
                    .clone()
                    .unwrap_or_else(|| "Jira isn't connected yet.".into()),
                text.add_modifier(Modifier::BOLD),
            ),
            (msg, Style::new().fg(theme::status(Status::Failed).c())),
            (String::new(), dim),
            (
                "Jira is read through Atlassian's MCP server, with Node.js. Sign in in the browser"
                    .into(),
                text,
            ),
            (
                "window it opens, then press r. To sign in from a terminal instead:".into(),
                text,
            ),
            (format!("    npx -y mcp-remote {}", mcp::ATLASSIAN), code),
            (
                format!("Another MCP server goes under \"mcp\" in {path}. Or, for the REST API,"),
                text,
            ),
            (
                "put url and email there, and the API token in JIRA_API_TOKEN or the Keychain:"
                    .into(),
                text,
            ),
            (
                "    security add-generic-password -s agent-boards-jira -a you@… -w".into(),
                code,
            ),
        ];
        for (i, (l, s)) in lines.iter().enumerate() {
            put(
                buf,
                x0 + 1,
                inner.y + 1 + i as u16,
                l,
                right_x.saturating_sub(x0 + 1),
                *s,
            );
        }
        return;
    }
    if d.plans.is_empty() {
        let msg = asking.unwrap_or_else(|| "No tickets match these filters.".to_owned());
        put(
            buf,
            x0 + 1,
            inner.y + 1,
            &msg,
            right_x.saturating_sub(x0 + 1),
            dim,
        );
        return;
    }

    // The list, then the selected ticket's details.
    let detail_h = 9u16.min(inner.height / 2);
    let list = Rect {
        height: inner.height.saturating_sub(detail_h + 1),
        ..inner
    };
    let widths = [10u16, 9, 13];
    let who_w: u16 = if whose { 16 } else { 0 };
    let rest = right_x
        .saturating_sub(x0 + widths.iter().sum::<u16>() + 6 + if whose { who_w + 2 } else { 0 });
    let summary_w = rest * 45 / 100;
    let mut headers = vec![
        ("KEY", widths[0] + 2),
        ("PRIORITY", widths[1] + 2),
        ("STATUS", widths[2] + 2),
    ];
    if whose {
        headers.push(("ASSIGNEE", who_w + 2));
    }
    headers.extend([("SUMMARY", summary_w + 2), ("NEXT", 0)]);
    let mut x = x0;
    for (h, w) in headers {
        put(buf, x, list.y, h, 20, dim.add_modifier(Modifier::BOLD));
        x += w;
    }
    let rows = usize::from(list.height.saturating_sub(1));
    let first = v.selected.saturating_sub(rows.saturating_sub(1));
    for (row, (i, p)) in d
        .plans
        .iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .enumerate()
    {
        let y = list.y + 1 + row as u16;
        let selected = i == v.selected;
        let bg = if selected {
            theme::CARD_SELECTED
        } else {
            theme::BG
        };
        buf.set_style(
            Rect::new(inner.x, y, inner.width, 1),
            Style::new().bg(bg.c()),
        );
        let st = |c: Rgb| Style::new().fg(c.c()).bg(bg.c());
        let mut x = x0;
        x = put(
            buf,
            x,
            y,
            &p.ticket.key,
            widths[0],
            st(accent).add_modifier(Modifier::BOLD),
        )
        .max(x0 + widths[0])
            + 2;
        let pr = p.ticket.priority.clone().unwrap_or_default();
        let px = x;
        put(
            buf,
            x,
            y,
            &util::truncate(&pr, usize::from(widths[1])),
            widths[1],
            st(priority_color(Some(&pr))),
        );
        x = px + widths[1] + 2;
        let sx = x;
        put(
            buf,
            x,
            y,
            &util::truncate(&p.ticket.status, usize::from(widths[2])),
            widths[2],
            st(theme::MUTED),
        );
        x = sx + widths[2] + 2;
        if whose {
            let name = p.ticket.assignee.as_ref().map_or("-", |a| a.name.as_str());
            put(
                buf,
                x,
                y,
                &util::truncate(name, usize::from(who_w)),
                who_w,
                st(theme::MUTED),
            );
            x += who_w + 2;
        }
        let mx = x;
        put(
            buf,
            x,
            y,
            &util::truncate(&p.ticket.summary, usize::from(summary_w)),
            summary_w,
            st(theme::TEXT),
        );
        x = mx + summary_w + 2;
        let (next, color) = next_step(p, d, if selected { v.choice } else { 0 });
        put(
            buf,
            x,
            y,
            &util::truncate(&next, usize::from(right_x.saturating_sub(x))),
            right_x.saturating_sub(x),
            st(color),
        );
    }

    // Details of the selected ticket.
    let Some(p) = v.plan(d) else { return };
    let y0 = list.bottom();
    let rule: String = "─".repeat(usize::from(inner.width));
    put(
        buf,
        inner.x,
        y0,
        &rule,
        inner.width,
        Style::new().fg(theme::BORDER.c()),
    );
    let mut y = y0 + 1;
    let line = |buf: &mut Buffer, y: u16, parts: &[(String, Style)]| {
        let mut x = x0;
        for (s, style) in parts {
            x = put(buf, x, y, s, right_x.saturating_sub(x), *style);
        }
    };
    let t0 = &p.ticket;
    line(
        buf,
        y,
        &[
            (
                format!("{} ", t0.key),
                Style::new().fg(accent.c()).add_modifier(Modifier::BOLD),
            ),
            (t0.summary.clone(), text.add_modifier(Modifier::BOLD)),
        ],
    );
    y += 1;
    let mut facts = vec![t0.status.clone()];
    facts.extend(t0.kind.clone());
    facts.extend(t0.priority.clone());
    if whose {
        facts.push(match &t0.assignee {
            Some(a) => format!("assignee {}", a.name),
            None => "unassigned".into(),
        });
    }
    if !t0.labels.is_empty() {
        facts.push(format!("labels {}", t0.labels.join(", ")));
    }
    if !t0.components.is_empty() {
        facts.push(format!("components {}", t0.components.join(", ")));
    }
    line(buf, y, &[(facts.join(" · "), dim)]);
    y += 1;
    let folder = match &p.folder {
        Some((f, why)) => vec![
            ("folder  ".into(), dim),
            (util::short_path(f), Style::new().fg(theme::BRANCH.c())),
            (format!("  ({why})"), dim),
        ],
        None => vec![
            ("folder  ".into(), dim),
            (
                "unknown: map its project, label or component to a folder in jira.json".into(),
                Style::new().fg(theme::MUTED.c()),
            ),
        ],
    };
    line(buf, y, &folder);
    y += 1;
    let mut who: Vec<(String, Style)> = vec![("assign  ".into(), dim)];
    if p.candidates.is_empty() {
        who.push((
            "no free agent right now".into(),
            Style::new().fg(theme::MUTED.c()),
        ));
    }
    for (i, c) in p.candidates.iter().enumerate().take(6) {
        let on = i == v.choice.min(p.candidates.len() - 1);
        let ac = theme::agent(c.kind());
        let style = if on {
            Style::new()
                .fg(theme::INK.c())
                .bg(ac.c())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(ac.c())
        };
        who.push((format!(" {} ", c.describe()), style));
        who.push((" ".into(), text));
    }
    line(buf, y, &who);
    y += 1;
    if let Some((_, w)) = &p.working {
        line(
            buf,
            y,
            &[
                ("now     ".into(), dim),
                (
                    format!("{w} is working on it"),
                    Style::new().fg(theme::status(Status::Working).c()),
                ),
            ],
        );
        y += 1;
    } else if let Some(a) = d.ledger.of(&t0.key) {
        let how = if a.auto { "autopilot" } else { "you" };
        let state = if a.finished {
            "finished its turn"
        } else {
            "on it"
        };
        line(
            buf,
            y,
            &[
                ("given   ".into(), dim),
                (
                    format!(
                        "{how} gave it to {} {} ago · {state}",
                        a.kind.label(),
                        util::fmt_duration(Utc::now() - a.at)
                    ),
                    Style::new().fg(theme::status(Status::Waiting).c()),
                ),
            ],
        );
        y += 1;
    }
    if y < inner.bottom() {
        let desc = util::one_line(&t0.description, 600);
        let desc = if desc.is_empty() {
            "(no description)".into()
        } else {
            desc
        };
        let room = usize::from(right_x.saturating_sub(x0 + 8));
        let mut rest = desc.as_str();
        let mut first = true;
        while y < inner.bottom() && !rest.is_empty() {
            let cut = rest
                .char_indices()
                .scan(0usize, |w, (i, c)| {
                    *w += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    Some((i + c.len_utf8(), *w))
                })
                .take_while(|(_, w)| *w <= room)
                .last()
                .map_or(rest.len(), |(i, _)| i);
            let (head, tail) = rest.split_at(cut);
            let label = if first { "ticket  " } else { "        " };
            line(
                buf,
                y,
                &[
                    (label.into(), dim),
                    (head.to_owned(), Style::new().fg(theme::MUTED.c())),
                ],
            );
            rest = tail;
            first = false;
            y += 1;
        }
    }
}

/// What happens to a ticket next, for its row.
fn next_step(p: &Plan, d: &Dispatcher, choice: usize) -> (String, Rgb) {
    if let Some((_, w)) = &p.working {
        return (format!("● {w} is on it"), theme::status(Status::Working));
    }
    if let Some(a) = d.ledger.of(&p.ticket.key) {
        let state = if a.finished { "done" } else { "on it" };
        return (
            format!("✓ given to {} · {state}", a.kind.label()),
            theme::status(Status::Waiting),
        );
    }
    match p
        .candidates
        .get(choice.min(p.candidates.len().saturating_sub(1)))
    {
        Some(c) if p.folder.is_some() => (format!("→ {}", c.describe()), theme::agent(c.kind())),
        Some(c) => (format!("? {} (no folder match)", c.describe()), theme::DIM),
        None => ("no free agent".into(), theme::DIM),
    }
}
