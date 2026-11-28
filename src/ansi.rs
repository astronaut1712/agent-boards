//! Terminal text with color escapes (as `wezterm cli get-text --escapes` and
//! `tmux capture-pane -e` print it) turned into styled lines.
//!
//! Only SGR (`ESC [ … m`) changes the style. Other escapes (charset selection, OSC hyperlinks
//! and titles, cursor movement) are dropped.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub fn lines(text: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut style = Style::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut run = String::new();
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                if c == '\t' {
                    run.push_str("    ");
                } else if !c.is_control() {
                    run.push(c);
                }
                continue;
            }
            match chars.next() {
                // CSI: parameters, then a final byte.
                Some('[') => {
                    let mut params = String::new();
                    let mut last = None;
                    for p in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&p) {
                            last = Some(p);
                            break;
                        }
                        params.push(p);
                    }
                    if last == Some('m') {
                        if !run.is_empty() {
                            spans.push(Span::styled(std::mem::take(&mut run), style));
                        }
                        style = sgr(style, &params);
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(p) = chars.next() {
                        if p == '\x07' {
                            break;
                        }
                        if p == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                // Charset designation takes one more character.
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            }
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, style));
        }
        out.push(Line::from(spans));
    }
    // A trailing newline leaves an empty last line.
    if out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    out
}

/// Applies one SGR sequence. Parameters are separated by `;`, and the extended colors may use
/// `:` between their parts (`38:2::r:g:b`, `38:5:n`).
fn sgr(mut style: Style, params: &str) -> Style {
    if params.is_empty() {
        return Style::new();
    }
    let groups: Vec<&str> = params.split(';').collect();
    let mut i = 0;
    while i < groups.len() {
        let group = groups[i];
        let parts: Vec<&str> = group.split(':').collect();
        let code: u16 = parts[0].parse().unwrap_or(0);
        match code {
            38 | 48 | 58 => {
                // Either `38:…` in one group, or `38;5;n` / `38;2;r;g;b` across groups.
                let (color, used) = if parts.len() > 1 {
                    (extended(&parts[1..]), 0)
                } else {
                    let rest: Vec<&str> = groups[i + 1..].to_vec();
                    let used = match rest.first().copied() {
                        Some("5") => 2,
                        Some("2") => 4,
                        _ => 0,
                    };
                    (extended(&rest[..used.min(rest.len())]), used)
                };
                if let Some(color) = color {
                    style = match code {
                        38 => style.fg(color),
                        48 => style.bg(color),
                        _ => style,
                    };
                }
                i += used;
            }
            0 => style = Style::new(),
            1 => style = style.add_modifier(Modifier::BOLD),
            2 => style = style.add_modifier(Modifier::DIM),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINED),
            7 => style = style.add_modifier(Modifier::REVERSED),
            9 => style = style.add_modifier(Modifier::CROSSED_OUT),
            22 => style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINED),
            27 => style = style.remove_modifier(Modifier::REVERSED),
            29 => style = style.remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => style = style.fg(Color::Indexed((code - 30) as u8)),
            39 => style.fg = None,
            40..=47 => style = style.bg(Color::Indexed((code - 40) as u8)),
            49 => style.bg = None,
            90..=97 => style = style.fg(Color::Indexed((code - 90 + 8) as u8)),
            100..=107 => style = style.bg(Color::Indexed((code - 100 + 8) as u8)),
            _ => {}
        }
        i += 1;
    }
    style
}

/// `5:n` or `2:[colorspace:]r:g:b`.
fn extended(parts: &[&str]) -> Option<Color> {
    let num = |s: &str| s.parse::<u8>().ok();
    match parts.first().copied()? {
        "5" => Some(Color::Indexed(num(parts.get(1)?)?)),
        "2" => {
            let rgb: Vec<&str> = parts[1..].to_vec();
            // With a colorspace id (possibly empty) there are four parts left.
            let rgb = if rgb.len() >= 4 { &rgb[1..4] } else { &rgb[..] };
            if rgb.len() < 3 {
                return None;
            }
            Some(Color::Rgb(num(rgb[0])?, num(rgb[1])?, num(rgb[2])?))
        }
        _ => None,
    }
}
