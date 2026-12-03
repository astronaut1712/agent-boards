//! Agents that run in an editor's extension instead of a terminal: Claude Code and Codex in VS
//! Code, and in the editors made from it (Cursor, Windsurf, Antigravity…). Which editor runs
//! them, and the link that opens an agent's session there.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::model::{Agent, AgentKind};

/// The editor whose extension runs an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editor {
    /// What to call it: "VS Code", "Cursor".
    pub name: String,
    /// Its app (macOS), which says what its links start with.
    pub app: Option<PathBuf>,
}

/// As its name, in JSON.
impl serde::Serialize for Editor {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.name)
    }
}

/// The folders the agent extensions install into: `<publisher>.<name>-<version>`.
const EXTENSIONS: [&str; 2] = ["anthropic.claude-code-", "openai.chatgpt-"];

/// The editor that runs an agent from its extension. `program` is the agent's own program,
/// `ancestors` the programs of the processes above it, nearest first, as paths: on macOS one
/// of them is the editor's extension host (`Code Helper (Plugin)` in VS Code's bundle);
/// elsewhere the agent's program is in the editor's extensions folder.
pub fn of(program: &str, ancestors: &[&str]) -> Option<Editor> {
    for p in ancestors.iter().take(4) {
        let name = p.rsplit('/').next().unwrap_or(p);
        if name.ends_with("Helper (Plugin)") {
            let app = bundle(p)?;
            return Some(Editor {
                name: app_name(&app),
                app: Some(app),
            });
        }
    }
    let lower = program.to_lowercase();
    let at = EXTENSIONS
        .iter()
        .find_map(|e| lower.find(&format!("/extensions/{e}")))?;
    let folder = program[..at].rsplit('/').next()?;
    Some(Editor {
        name: folder_name(folder),
        app: None,
    })
}

/// The outermost app bundle in a path: `/Applications/Visual Studio Code.app`.
fn bundle(path: &str) -> Option<PathBuf> {
    let end = path.find(".app/")? + ".app".len();
    Some(PathBuf::from(&path[..end]))
}

fn app_name(app: &Path) -> String {
    let stem = app
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match stem.as_str() {
        "Visual Studio Code" => "VS Code".into(),
        "Visual Studio Code - Insiders" => "VS Code Insiders".into(),
        _ => stem,
    }
}

/// The editor of a settings folder: `.vscode`, `.cursor-server`.
fn folder_name(folder: &str) -> String {
    let base = folder.trim_start_matches('.').trim_end_matches("-server");
    match base {
        "vscode" => "VS Code".into(),
        "vscode-insiders" | "vscode-server-insiders" => "VS Code Insiders".into(),
        "vscode-oss" => "VSCodium".into(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_else(|| "an editor".into())
        }
    }
}

/// What the editor's links start with (`vscode`), from its app or, without one, its name.
fn scheme(editor: &Editor) -> Option<String> {
    let from_app = editor.app.as_ref().and_then(|app| {
        let plist = app.join("Contents/Info.plist");
        let out = Command::new("plutil")
            .args([
                "-extract",
                "CFBundleURLTypes.0.CFBundleURLSchemes.0",
                "raw",
                "-o",
                "-",
            ])
            .arg(&plist)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    });
    let scheme = from_app.or_else(|| {
        let known = match editor.name.as_str() {
            "VS Code" => "vscode",
            "VS Code Insiders" => "vscode-insiders",
            "VSCodium" => "vscodium",
            "Cursor" => "cursor",
            "Windsurf" => "windsurf",
            "Antigravity" => "antigravity",
            "Kiro" => "kiro",
            _ => return None,
        };
        Some(known.to_owned())
    })?;
    let plain = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    plain.then_some(scheme)
}

/// The link that opens the agent's session in its editor, when its extension takes one.
fn link(a: &Agent, editor: &Editor) -> Option<String> {
    let id = a.session.as_ref()?.id.as_deref()?;
    // Session and thread ids are UUIDs.
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    let scheme = scheme(editor)?;
    match a.kind {
        AgentKind::Claude => Some(format!(
            "{scheme}://anthropic.claude-code/open?session={id}"
        )),
        AgentKind::Codex => Some(format!("{scheme}://openai.chatgpt/local/{id}")),
        _ => None,
    }
}

/// Brings up the agent's editor, at its session when the extension takes a link to it, and
/// says what it opened.
pub fn open(a: &Agent) -> Result<String> {
    let editor = a.editor.as_ref().context("it doesn't run in an editor")?;
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let (mut cmd, what) = match (link(a, editor), &editor.app) {
        (Some(link), _) => {
            let mut cmd = Command::new(opener);
            cmd.arg(link);
            (cmd, format!("its session in {}", editor.name))
        }
        (None, Some(app)) => {
            let mut cmd = Command::new(opener);
            cmd.arg("-a").arg(app);
            (cmd, editor.name.clone())
        }
        (None, None) => anyhow::bail!("{} can't be opened from here", editor.name),
    };
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("running {opener}"))?;
    anyhow::ensure!(status.success(), "{opener} couldn't open {what}");
    Ok(what)
}
