//! Answering an agent's own prompt (a permission request, or a question with choices) from
//! outside its terminal. The choices are read off its screen; picking one moves the highlight
//! there and presses Enter, as if done by hand, but only once the screen shows the highlight
//! on that choice.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;

use crate::send::{self, Key, Pane};
use crate::util;

/// A choice the prompt offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice {
    /// What picks it: its number in a list, or its letter in a `[y/n]` prompt.
    pub key: String,
    pub label: String,
    /// Highlighted in the list right now.
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    /// A numbered list: move to the choice, then Enter.
    List,
    /// `[y/n]`: type the letter, then Enter.
    Letters,
}

#[derive(Debug, Clone, Serialize)]
pub struct Prompt {
    pub question: Option<String>,
    pub choices: Vec<Choice>,
    pub style: Style,
}

impl Prompt {
    fn same(&self, other: &Prompt) -> bool {
        self.question == other.question
            && self.choices.len() == other.choices.len()
            && self
                .choices
                .iter()
                .zip(&other.choices)
                .all(|(a, b)| a.key == b.key && a.label == b.label)
    }
}

/// Marks of the highlighted line in a list, and of the other lines.
const HIGHLIGHT: [char; 10] = ['❯', '›', '>', '▸', '▶', '►', '●', '◉', '→', '➤'];
const PLAIN: [char; 3] = ['○', '◯', '◦'];
const BORDERS: [char; 6] = ['│', '┃', '║', '|', '╎', '┆'];
/// How many lines may follow the list (hints such as "Esc to cancel").
const BELOW: usize = 8;

fn strip(line: &str) -> &str {
    line.trim().trim_matches(&BORDERS[..]).trim()
}

/// Only box-drawing: a frame around the prompt.
fn frame(line: &str) -> bool {
    line.chars()
        .all(|c| ('\u{2500}'..='\u{257F}').contains(&c) || c == ' ' || c == '-')
}

/// `❯ 1. Yes` → (highlighted, 1, "Yes").
fn item(line: &str) -> Option<(bool, u32, &str)> {
    let s = strip(line);
    let first = s.chars().next()?;
    let (highlighted, s) = if HIGHLIGHT.contains(&first) {
        (true, s[first.len_utf8()..].trim_start())
    } else if PLAIN.contains(&first) {
        (false, s[first.len_utf8()..].trim_start())
    } else {
        (false, s)
    };
    let digit = s.chars().next()?.to_digit(10).filter(|d| *d > 0)?;
    let label = s[1..].strip_prefix(['.', ')'])?.strip_prefix(' ')?.trim();
    (!label.is_empty()).then_some((highlighted, digit, label))
}

/// The prompt at the bottom of the screen, if there is one: a numbered list of two or more
/// choices close to the last line, a `[y/n]` question on one of the last lines, or a menu
/// without numbers above a footer that says how to use it.
pub fn read(screen: &str) -> Option<Prompt> {
    let lines: Vec<&str> = screen.lines().collect();
    let last = lines.iter().rposition(|l| !strip(l).is_empty())?;
    if let Some(p) = letters(&lines, last) {
        return Some(p);
    }
    numbered(&lines, last).or_else(|| menu(&lines, last))
}

/// A numbered list of two or more choices, ending close to the last line.
fn numbered(lines: &[&str], last: usize) -> Option<Prompt> {
    let end = (last.saturating_sub(BELOW)..=last)
        .rev()
        .find(|&i| item(lines[i]).is_some())?;
    // An input box under the list (`> ` or `❯ `) means the list is just text above it.
    if lines[end + 1..=last]
        .iter()
        .any(|l| strip(l).starts_with(HIGHLIGHT))
    {
        return None;
    }
    let (_, count, _) = item(lines[end])?;
    // Up from the last choice: the numbers have to run back down to 1, with at most a few
    // lines (wrapped labels, descriptions) between two choices.
    let mut found = vec![(end, item(lines[end])?)];
    let (mut want, mut i, mut gap) = (count, end, 0);
    while want > 1 && i > 0 {
        i -= 1;
        match item(lines[i]) {
            Some(it) if it.1 == want - 1 => {
                found.push((i, it));
                want -= 1;
                gap = 0;
            }
            Some(_) => return None,
            None => {
                gap += 1;
                if gap > 3 {
                    return None;
                }
            }
        }
    }
    if want != 1 || count < 2 {
        return None;
    }
    found.reverse();
    // A highlight only counts when exactly one line has it.
    let marked = found.iter().filter(|(_, it)| it.0).count() == 1;
    let question = question(&lines[..found[0].0]);
    // Without a highlight it has to at least ask something to count as a prompt.
    if !marked && !question.as_deref().is_some_and(|q| q.ends_with('?')) {
        return None;
    }
    let choices = found
        .iter()
        .map(|(_, (highlighted, n, label))| Choice {
            key: n.to_string(),
            label: util::truncate(label, 120),
            selected: marked && *highlighted,
        })
        .collect();
    Some(Prompt {
        question,
        choices,
        style: Style::List,
    })
}

/// The question above the choices: the nearest line that asks one, else the nearest text.
fn question(above: &[&str]) -> Option<String> {
    let near: Vec<&str> = above
        .iter()
        .rev()
        .take(10)
        .map(|l| strip(l))
        .filter(|l| !l.is_empty() && !frame(l))
        .collect();
    near.iter()
        .find(|l| l.ends_with('?'))
        .or(near.first())
        .map(|l| util::truncate(l, 200))
}

/// Marks of the highlighted line in a menu without numbers.
const POINTER: [char; 4] = ['❯', '›', '>', '▸'];

/// Columns before a line's text; `None` for a blank line.
fn indent(line: &str) -> Option<usize> {
    let text = line.trim_start();
    (!text.is_empty()).then(|| line.chars().count() - text.chars().count())
}

/// The highlighted line of a menu (`  ❯ Allow once`): the column its text starts at, and
/// the text.
fn pointed(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start();
    let first = rest.chars().next().filter(|c| POINTER.contains(c))?;
    let after = &rest[first.len_utf8()..];
    let text = after.trim_start();
    if text.is_empty() || text.len() == after.len() {
        return None;
    }
    let column = indent(line)? + 1 + (after.chars().count() - text.chars().count());
    Some((column, text.trim_end()))
}

/// A menu without numbers, as Kiro CLI asks for approval:
///
/// ```text
///  Run echo test command requires approval
///  shell → echo approval-test-ok
///  ❯ Allow once
///    Deny once
///    Create allow rule to approve future similar actions
///  ──────────────────────────────────────────────────────────
///  esc to close · ↑↓ to navigate · ↵ to select · Tab to edit
/// ```
///
/// It counts with a dialog's footer on one of the last lines (how to close it, move or pick),
/// one line highlighted above it, and the other choices lined up with its text. The choices
/// are numbered from the top.
fn menu<'a>(lines: &[&'a str], last: usize) -> Option<Prompt> {
    // The footer changes with the highlight: on a choice that opens more of them, Kiro says
    // "esc to close · Enter to see more options".
    let hint = (last.saturating_sub(2)..=last).rev().find(|&i| {
        let l = strip(lines[i]).to_lowercase();
        l.starts_with("esc to ") || l.contains("to navigate") || l.contains("to select")
    })?;
    let (at, (column, text)) = (hint.saturating_sub(BELOW + 4)..hint)
        .rev()
        .find_map(|i| pointed(lines[i]).map(|p| (i, p)))?;
    let choice =
        |line: &'a str| (indent(line) == Some(column) && !frame(line)).then(|| line.trim());
    let rule = |line: &str| frame(line) && !line.trim().is_empty();
    let mut rows = vec![(true, text)];
    // Down to the hint, a rule or a blank line between choices allowed.
    for line in &lines[at + 1..hint] {
        match choice(line) {
            Some(text) => rows.push((false, text)),
            None if frame(line) => {}
            None => break,
        }
    }
    // Up to what it asks, a rule between choices allowed.
    let mut first = at;
    while first > 0 {
        let line = lines[first - 1];
        match choice(line) {
            Some(text) => rows.insert(0, (false, text)),
            None if rule(line) => {}
            None => break,
        }
        first -= 1;
    }
    if rows.len() < 2 {
        return None;
    }
    // What it asks: the line that asks something, between the choices and the rule above them
    // or as the dialog's title over that rule; else the first two lines there (a title, what
    // it is about).
    let rule_at = (first.saturating_sub(12)..first)
        .rev()
        .find(|&i| rule(lines[i]));
    let text: Vec<&str> = lines[rule_at.map_or(first.saturating_sub(12), |r| r + 1)..first]
        .iter()
        .map(|l| strip(l))
        .filter(|l| !l.is_empty())
        .collect();
    let title = rule_at.and_then(|r| {
        lines[..r]
            .iter()
            .rev()
            .take(2)
            .map(|l| strip(l))
            .find(|l| !l.is_empty() && !frame(l))
    });
    let asks = text
        .iter()
        .rev()
        .copied()
        .chain(title)
        .find(|l| l.ends_with('?'));
    let question = match asks {
        Some(q) => Some(q.to_owned()),
        None if text.is_empty() => None,
        None => Some(text[..text.len().min(2)].join(" · ")),
    }
    .map(|q| util::truncate(&q, 200));
    let choices = rows
        .iter()
        .enumerate()
        .map(|(i, (selected, label))| Choice {
            key: (i + 1).to_string(),
            label: util::truncate(&columns(label), 120),
            selected: *selected,
        })
        .collect();
    Some(Prompt {
        question,
        choices,
        style: Style::List,
    })
}

/// A menu line laid out in columns (`Trust "x"     exact match · session`) as one line.
fn columns(label: &str) -> String {
    label
        .split("  ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `Allow this action? Use 't' to trust … [y/n/t]:` at the end of one of the last lines.
fn letters(lines: &[&str], last: usize) -> Option<Prompt> {
    (last.saturating_sub(2)..=last).rev().find_map(|i| {
        let line = strip(lines[i]);
        let open = line.rfind(['[', '('])?;
        let close = open + line[open..].find([']', ')'])?;
        if !line[close + 1..]
            .trim()
            .trim_end_matches(':')
            .trim()
            .is_empty()
        {
            return None;
        }
        let keys: Vec<char> = line[open + 1..close]
            .split('/')
            .map(|k| {
                let mut c = k.trim().chars();
                match (c.next(), c.next()) {
                    (Some(ch), None) if ch.is_ascii_alphabetic() => Some(ch.to_ascii_lowercase()),
                    _ => None,
                }
            })
            .collect::<Option<_>>()?;
        if keys.len() < 2 || !keys.contains(&'y') || !keys.contains(&'n') {
            return None;
        }
        let choices = keys
            .iter()
            .map(|k| Choice {
                key: k.to_string(),
                label: match k {
                    'y' => "Yes".to_owned(),
                    'n' => "No".to_owned(),
                    't' => "Trust".to_owned(),
                    'a' => "Always".to_owned(),
                    other => other.to_ascii_uppercase().to_string(),
                },
                selected: false,
            })
            .collect();
        let before = line[..open].trim();
        let question = match before.find('?') {
            Some(q) => Some(util::truncate(&before[..=q], 200)),
            None if !before.is_empty() => Some(util::truncate(before, 200)),
            None => question(&lines[..i]),
        };
        Some(Prompt {
            question,
            choices,
            style: Style::Letters,
        })
    })
}

/// Reads the screen until `done` holds for what it shows, for up to `wait`.
fn watch(pane: &Pane, wait: Duration, done: impl Fn(Option<&Prompt>) -> bool) -> Result<bool> {
    let until = Instant::now() + wait;
    loop {
        thread::sleep(Duration::from_millis(100));
        if done(read(&send::screen(pane)?).as_ref()) {
            return Ok(true);
        }
        if Instant::now() >= until {
            return Ok(false);
        }
    }
}

/// Picks `key` in the prompt the pane shows, and waits for the prompt to go away.
pub fn pick(pane: &Pane, key: &str) -> Result<Choice> {
    let prompt = read(&send::screen(pane)?)
        .ok_or_else(|| anyhow!("no prompt with choices on its screen"))?;
    let choice = prompt
        .choices
        .iter()
        .find(|c| c.key.eq_ignore_ascii_case(key.trim()))
        .cloned()
        .ok_or_else(|| {
            let keys: Vec<String> = prompt
                .choices
                .iter()
                .map(|c| format!("{} ({})", c.key, c.label))
                .collect();
            anyhow!("no choice {key}; the prompt offers {}", keys.join(", "))
        })?;
    let letter = choice.key.chars().next().unwrap_or('?');
    let on_target = |p: Option<&Prompt>| {
        p.is_some_and(|p| {
            p.choices
                .iter()
                .any(|c| c.selected && c.key == choice.key && c.label == choice.label)
        })
    };
    match prompt.style {
        Style::Letters => send::keys(pane, &[Key::Char(letter), Key::Enter])?,
        Style::List => match prompt.choices.iter().position(|c| c.selected) {
            Some(at) => {
                let target: usize = choice.key.parse()?;
                let (key, n) = if target > at + 1 {
                    (Key::Down, target - at - 1)
                } else {
                    (Key::Up, at + 1 - target)
                };
                send::keys(pane, &vec![key; n])?;
                // Enter only once the screen shows the highlight on that choice.
                if !watch(pane, Duration::from_millis(1500), on_target)? {
                    bail!(
                        "the highlight didn't get to “{}”; answer it in its terminal",
                        choice.label
                    );
                }
                send::keys(pane, &[Key::Enter])?;
            }
            // Nothing shows which line is highlighted: lists like Claude Code's take the
            // number itself, and some then want Enter.
            None => {
                send::keys(pane, &[Key::Char(letter)])?;
                let moved = |p: Option<&Prompt>| p.is_none_or(|p| !p.same(&prompt)) || on_target(p);
                if watch(pane, Duration::from_millis(800), moved)?
                    && on_target(read(&send::screen(pane)?).as_ref())
                {
                    send::keys(pane, &[Key::Enter])?;
                }
            }
        },
    }
    if !watch(pane, Duration::from_secs(2), |p| {
        p.is_none_or(|p| !p.same(&prompt))
    })? {
        bail!("the prompt is still up; answer it in its terminal");
    }
    Ok(choice)
}
