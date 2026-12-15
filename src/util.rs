use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// The program to run: a path as given, else the first match on `PATH`, else in the usual
/// places for Node.js and Python tools (a dashboard started outside a shell has a short `PATH`).
pub fn which(command: &str) -> Option<PathBuf> {
    let home = home();
    if command.contains('/') {
        let path = match command.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(command),
        };
        return executable(&path).then_some(path);
    }
    let path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let usual = [
        home.join(".local/share/mise/shims"),
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".volta/bin"),
        home.join(".asdf/shims"),
        home.join(".nix-profile/bin"),
    ];
    path.into_iter()
        .chain(usual)
        .map(|dir| dir.join(command))
        .find(|p| executable(p))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `$VAR` if set and non-empty, otherwise `~/<default>`.
pub fn env_dir(var: &str, default: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(default),
    }
}

pub fn from_epoch_secs(secs: u64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs as i64, 0).unwrap_or_default()
}

pub fn from_epoch_ms(ms: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms)
}

pub fn from_system_time(t: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(t)
}

pub fn mtime(path: &Path) -> Option<DateTime<Utc>> {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .map(from_system_time)
}

/// Parses a timestamp given either as an RFC 3339 string or as epoch milliseconds.
pub fn parse_ts(v: &Value) -> Option<DateTime<Utc>> {
    match v {
        Value::String(s) => DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.with_timezone(&Utc)),
        Value::Number(n) => n.as_i64().and_then(from_epoch_ms),
        _ => None,
    }
}

pub fn later(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

pub fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Text of a message `content` that is either a plain string or a list of `{type: "text", text}` blocks.
pub fn content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()).filter(|s| !s.trim().is_empty()),
        Value::Array(parts) => {
            let text: Vec<&str> = parts
                .iter()
                .filter(|p| {
                    p.get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t == "text" || t == "input_text" || t == "output_text")
                })
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            Some(text.join("\n")).filter(|s| !s.trim().is_empty())
        }
        _ => None,
    }
}

/// Truncates to `max` display columns, ending with `…` when something was cut.
pub fn truncate(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if width + w > max - 1 {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push('…');
    out
}

/// Collapses all whitespace to single spaces, masks credentials, and truncates to `max` columns.
/// Collapses whitespace and truncates to `max` columns, with credentials masked.
pub fn one_line(s: &str, max: usize) -> String {
    // Only look at a prefix: prompts and tool outputs can be huge.
    let prefix: String = s.chars().take(max.saturating_mul(4) + 64).collect();
    let collapsed = prefix.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&redact(&collapsed), max)
}

/// Lines of at most `width` columns, broken at spaces (a longer word is cut); the line
/// breaks in `s` stay.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in s.split('\n') {
        let mut line = String::new();
        let mut used = 0;
        let pieces = paragraph.split_whitespace().flat_map(|word| {
            // A word wider than a line goes in line-sized pieces.
            let mut pieces = vec![String::new()];
            let mut w = 0;
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if w + cw > width && w > 0 {
                    pieces.push(String::new());
                    w = 0;
                }
                if let Some(p) = pieces.last_mut() {
                    p.push(c);
                }
                w += cw;
            }
            pieces
        });
        for piece in pieces {
            let w = piece.width();
            if used > 0 && used + 1 + w > width {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.push(' ');
                used += 1;
            }
            line.push_str(&piece);
            used += w;
        }
        lines.push(line);
    }
    lines
}

pub fn fmt_duration(d: Duration) -> String {
    let secs = d.num_seconds().max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

pub fn fmt_ago(t: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    match t {
        Some(t) => fmt_duration(now - t),
        None => "-".into(),
    }
}

/// Short counts: `950`, `1.2k`, `55k`, `80.8M`, `241M`, `3.9B`.
pub fn fmt_tokens(n: u64) -> String {
    let f = n as f64;
    if n >= 1_000_000_000 {
        format!("{:.1}B", f / 1e9)
    } else if n >= 100_000_000 {
        format!("{:.0}M", f / 1e6)
    } else if n >= 1_000_000 {
        format!("{:.1}M", f / 1e6)
    } else if n >= 10_000 {
        format!("{}k", n / 1_000)
    } else if n >= 1_000 {
        format!("{:.1}k", f / 1e3)
    } else {
        n.to_string()
    }
}

pub fn fmt_bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = n as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1}G", mb / 1024.0)
    } else {
        format!("{mb:.0}M")
    }
}

/// Replaces the home directory prefix with `~`.
pub fn short_path(p: &Path) -> String {
    let home = home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

pub fn project_name(cwd: Option<&Path>) -> String {
    let Some(cwd) = cwd else {
        return "?".into();
    };
    if cwd == home() {
        return "~".into();
    }
    cwd.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.display().to_string())
}

pub fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Lists the immediate entries of `dir`, ignoring errors.
pub fn read_dir(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default()
}

/// The files a process has open, by path: from `/proc` on Linux, from `lsof` elsewhere.
pub fn open_files(pid: u32) -> Vec<PathBuf> {
    if cfg!(target_os = "linux") {
        return read_dir(&PathBuf::from(format!("/proc/{pid}/fd")))
            .into_iter()
            .filter_map(|fd| fs::read_link(fd).ok())
            .collect();
    }
    // An app opened from the Finder has no /usr/sbin on its PATH.
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("lsof");
    let Ok(out) = std::process::Command::new(lsof)
        .args(["-n", "-P", "-p", &pid.to_string(), "-Fn"])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .filter(|l| l.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

const SECRET_NAMES: [&str; 10] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "API_KEY",
    "APIKEY",
    "ACCESS_KEY",
    "PRIVATE_KEY",
    "CREDENTIAL",
    "AUTHORIZATION",
];
const SECRET_PREFIXES: [&str; 10] = [
    "sk-",
    "sk_",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AIza",
];

fn secret_name(name: &str) -> bool {
    let upper = name
        .trim_start_matches('-')
        .to_ascii_uppercase()
        .replace('-', "_");
    SECRET_NAMES.iter().any(|s| upper.contains(s))
}

/// Masks things that look like credentials in a command line, so the board is safe to
/// screen-share: `GITHUB_TOKEN=…`, `--api-key …`, `Bearer …`, `https://user:pass@host`, `sk-…`,
/// `?access_token=…`.
pub fn redact(cmd: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut mask_next = false;
    for tok in cmd.split(' ') {
        if mask_next && !tok.is_empty() {
            out.push("***".into());
            mask_next = false;
            continue;
        }
        if let Some(masked) = redact_query(tok) {
            out.push(masked);
            continue;
        }
        if let Some((name, value)) = tok.split_once('=')
            && !value.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && secret_name(name)
        {
            out.push(format!("{name}=***"));
            continue;
        }
        if (tok.starts_with('-') && secret_name(tok))
            || tok.eq_ignore_ascii_case("bearer")
            || tok.eq_ignore_ascii_case("basic")
        {
            mask_next = true;
            out.push(tok.to_owned());
            continue;
        }
        let bare = tok.trim_matches(|c| c == '"' || c == '\'');
        if bare.len() >= 20 && SECRET_PREFIXES.iter().any(|p| bare.starts_with(p)) {
            out.push("***".into());
            continue;
        }
        // scheme://user:password@host
        if let Some(scheme) = tok.find("://")
            && let Some(at) = tok[scheme + 3..].find('@')
            && let Some(colon) = tok[scheme + 3..scheme + 3 + at].find(':')
        {
            let start = scheme + 3 + colon + 1;
            out.push(format!("{}***{}", &tok[..start], &tok[scheme + 3 + at..]));
            continue;
        }
        out.push(tok.to_owned());
    }
    out.join(" ")
}

/// Masks secret-looking query parameters: `…?login_token=abc&page=2` → `…?login_token=***&page=2`.
fn redact_query(tok: &str) -> Option<String> {
    let (head, query) = match tok.split_once('?') {
        Some((head, query)) => (Some(head), query),
        None if tok.contains('&') => (None, tok),
        None => return None,
    };
    let mut changed = false;
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) if !v.is_empty() && secret_name(k) => {
                changed = true;
                format!("{k}=***")
            }
            _ => pair.to_owned(),
        })
        .collect();
    let query = pairs.join("&");
    changed.then(|| match head {
        Some(head) => format!("{head}?{query}"),
        None => query,
    })
}

/// A tool call rendered as `Name: most-informative-argument`.
pub fn describe_tool(name: &str, input: Option<&Value>) -> String {
    const KEYS: [&str; 10] = [
        "command",
        "cmd",
        "file_path",
        "path",
        "absolute_path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ];
    let arg = input.and_then(|input| {
        // Some agents store arguments as a JSON-encoded string.
        let parsed;
        let input = match input {
            Value::String(s) => match serde_json::from_str::<Value>(s) {
                Ok(v) if v.is_object() => {
                    parsed = v;
                    &parsed
                }
                _ => return Some(s.clone()),
            },
            other => other,
        };
        KEYS.iter().find_map(|k| match input.get(*k)? {
            Value::String(s) => Some(s.clone()),
            Value::Array(items) => Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        })
    });
    match arg.filter(|a| !a.trim().is_empty()) {
        Some(arg) => format!("{name}: {}", one_line(&redact(&arg), 100)),
        None => name.to_string(),
    }
}

/// The web links in a text, as byte ranges: `http://` or `https://` up to a space, without
/// the punctuation that usually follows a link (`.`, `,`, a `)` with no `(` in the link…).
pub fn find_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("http") {
        let start = from + i;
        let rest = &text[start..];
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|s| rest.starts_with(s));
        let glued = text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric());
        let Some(scheme) = scheme.filter(|_| !glued) else {
            from = start + 4;
            continue;
        };
        let len = rest
            .find(|c: char| c.is_whitespace() || c.is_control() || "<>\"'`{}|\\^…".contains(c))
            .unwrap_or(rest.len());
        let mut url = &rest[..len];
        loop {
            let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
            let trimmed = match trimmed.chars().last() {
                Some(c @ (')' | ']')) => {
                    let open = if c == ')' { '(' } else { '[' };
                    let opened = trimmed.matches(open).count();
                    let closed = trimmed.matches(c).count();
                    if closed > opened {
                        &trimmed[..trimmed.len() - 1]
                    } else {
                        trimmed
                    }
                }
                _ => trimmed,
            };
            if trimmed.len() == url.len() {
                break;
            }
            url = trimmed;
        }
        if url.len() > scheme.len() {
            out.push(start..start + url.len());
        }
        from = start + len.max(4);
    }
    out
}

/// Opens a web link in the default browser.
pub fn open_url(url: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        anyhow::bail!("only web links open: {}", one_line(url, 80));
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("running {program}"))?;
    // Don't leave it a zombie, and don't wait for it here.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Puts text on the clipboard and says whose: this machine's (pbcopy, wl-copy, xclip or xsel),
/// else, over SSH or without those, tmux's and the terminal's, or the terminal's alone with an
/// OSC 52 escape (which most terminals take).
pub fn copy(text: &str) -> anyhow::Result<&'static str> {
    use std::io::Write;
    let has = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());
    let remote = has("SSH_CONNECTION") || has("SSH_TTY");
    if !remote {
        let tools: Vec<(&str, &[&str])> = if cfg!(target_os = "macos") {
            vec![("pbcopy", &[])]
        } else {
            let mut t: Vec<(&str, &[&str])> = Vec::new();
            if has("WAYLAND_DISPLAY") {
                t.push(("wl-copy", &[]));
            }
            if has("DISPLAY") {
                t.push(("xclip", &["-selection", "clipboard"]));
                t.push(("xsel", &["--clipboard", "--input"]));
            }
            t
        };
        if tools
            .iter()
            .any(|(program, args)| pipe(program, args, text))
        {
            return Ok("the clipboard");
        }
    }
    // tmux keeps an application's OSC 52 to itself unless told otherwise; `load-buffer -w`
    // passes it on to the terminal.
    if has("TMUX") && pipe("tmux", &["load-buffer", "-w", "-"], text) {
        return Ok("tmux and the terminal's clipboard");
    }
    let mut out = std::io::stdout().lock();
    out.write_all(format!("\x1b]52;c;{}\x07", crate::jira::base64(text.as_bytes())).as_bytes())?;
    out.flush()?;
    Ok("the terminal's clipboard")
}

/// Runs `program` with `text` on its stdin; says whether it worked.
fn pipe(program: &str, args: &[&str], text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

/// Writes a file readable by you only: next to it under a name of its own, then moved over it,
/// so it is never half written and two writers at once don't meet.
pub fn write_private(path: &Path, text: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.{nanos}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let written = (|| -> anyhow::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text)?;
        f.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", short_path(path)))
}

/// URL-safe base64 without padding (RFC 4648 §5), as Web Push and JWTs use it.
pub fn base64url(input: &[u8]) -> String {
    crate::jira::base64(input)
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect()
}

/// Base64 in either alphabet, standard or URL-safe, with or without padding.
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // A lone character left over carries no whole byte.
    (bits < 6).then_some(out)
}
