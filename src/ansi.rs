//! Terminal text with color escapes (as `wezterm cli get-text --escapes` and
//! `tmux capture-pane -e` print it) turned into styled lines.
//!
//! SGR (`ESC [ … m`) changes the style, and OSC 8 hyperlinks to web pages are kept, with web
//! links written out in the text. Other escapes (charset selection, titles, cursor movement)
//! are dropped.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::util;

/// A web link in the text: its line, the column it starts at, how wide it is, and where it
/// goes.
#[derive(Debug, Clone)]
pub struct Link {
    pub line: usize,
    pub col: usize,
    pub width: usize,
    pub url: String,
}

pub struct Text {
    pub lines: Vec<Line<'static>>,
    pub links: Vec<Link>,
}

pub fn parse(text: &str) -> Text {
    let mut out = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    // What each line shows, and how wide it is, for links written out.
    let mut plains: Vec<String> = Vec::new();
    let mut style = Style::new();
    // The OSC 8 hyperlink being written, and the column it started at on this line.
    let mut open: Option<(String, usize)> = None;
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = out.len();
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut run = String::new();
        let mut plain = String::new();
        let mut col = 0;
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                if c == '\t' {
                    run.push_str("    ");
                    plain.push_str("    ");
                    col += 4;
                } else if !c.is_control() {
                    run.push(c);
                    plain.push(c);
                    col += c.width().unwrap_or(0);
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
                    let mut payload = String::new();
                    while let Some(p) = chars.next() {
                        if p == '\x07' {
                            break;
                        }
                        if p == '\x1b' {
                            chars.next();
                            break;
                        }
                        payload.push(p);
                    }
                    // `8;params;uri` opens a hyperlink, `8;;` closes it.
                    if let Some(rest) = payload.strip_prefix("8;") {
                        let uri = rest.split_once(';').map_or("", |(_, u)| u);
                        if let Some((url, start)) = open.take()
                            && col > start
                        {
                            links.push(Link {
                                line,
                                col: start,
                                width: col - start,
                                url,
                            });
                        }
                        if uri.starts_with("https://") || uri.starts_with("http://") {
                            open = Some((uri.to_owned(), col));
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
        // A hyperlink still open goes on to the next line.
        if let Some((url, start)) = &mut open {
            if col > *start {
                links.push(Link {
                    line,
                    col: *start,
                    width: col - *start,
                    url: url.clone(),
                });
            }
            *start = 0;
        }
        plains.push(plain);
        out.push(Line::from(spans));
    }
    // Web links written out, where no hyperlink covers them already. One that runs to the
    // right edge of a full line went on at the start of the next: the terminal wrapped it.
    let widest = plains.iter().map(|p| p.width()).max().unwrap_or(0);
    let covered = |links: &[Link], line: usize, at: usize, width: usize| {
        links
            .iter()
            .any(|l| l.line == line && l.col < at + width && at < l.col + l.width)
    };
    for (line, plain) in plains.iter().enumerate() {
        for r in util::find_urls(plain) {
            let at = plain[..r.start].width();
            let width = plain[r.clone()].width();
            if covered(&links, line, at, width) {
                continue;
            }
            let mut url = plain[r.clone()].to_owned();
            let mut rest = None;
            let wrapped = r.end == plain.len() && widest >= 40 && plain.width() == widest;
            if wrapped && let Some(next) = plains.get(line + 1) {
                let len = next
                    .find(|c: char| c.is_whitespace() || "<>\"'`{}|\\^…".contains(c))
                    .unwrap_or(next.len());
                let joined = format!("{url}{}", &next[..len]);
                if let Some(whole) = util::find_urls(&joined).into_iter().next()
                    && whole.start == 0
                    && whole.end > url.len()
                {
                    rest = Some((line + 1, joined[url.len()..whole.end].width()));
                    url = joined[whole].to_owned();
                }
            }
            if let Some((next, w)) = rest
                && !covered(&links, next, 0, w)
            {
                links.push(Link {
                    line: next,
                    col: 0,
                    width: w,
                    url: url.clone(),
                });
            }
            links.push(Link {
                line,
                col: at,
                width,
                url,
            });
        }
    }
    // A trailing newline leaves an empty last line.
    if out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    Text { lines: out, links }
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
