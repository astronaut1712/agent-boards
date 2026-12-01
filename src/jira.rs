//! Reading Jira tickets: through an MCP server (Atlassian's own by default, reached with
//! `mcp-remote`, which signs in in the browser and keeps the login), or through the REST API
//! with an API token.
//!
//! Settings live in `~/.config/agent-boards/jira.json`; environment variables override them.
//! The token is never read from that file: it comes from `JIRA_API_TOKEN` or the macOS
//! Keychain (`security add-generic-password -s agent-boards-jira -a <email> -w`).

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{mcp, util};

/// The order of tickets unless the JQL in the settings gives one.
const DEFAULT_ORDER: &str = "ORDER BY priority DESC, updated DESC";
const FIELDS: &str =
    "summary,status,priority,issuetype,labels,components,description,updated,assignee";
const KEYCHAIN_SERVICE: &str = "agent-boards-jira";

/// `jira.json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Site such as `https://acme.atlassian.net`: picks the site when the account has several,
    /// and is needed for the REST API.
    pub url: Option<String>,
    pub email: Option<String>,
    pub jql: Option<String>,
    /// Another MCP server to ask instead of Atlassian's (`command`, `args`, `env`).
    pub mcp: Option<mcp::Server>,
    /// Seconds between checks (at least 30).
    pub poll_seconds: Option<u64>,
    /// Which agent to use for a ticket when nothing says otherwise.
    pub agent: Option<String>,
    /// Where tickets belong: a project key (`SHOP`), `component:Name` or `label:name` to a folder.
    pub folders: HashMap<String, String>,
    /// The prompt sent to the agent: `{key}`, `{summary}`, `{description}`, `{url}`.
    pub prompt: Option<String>,
    /// Start the dashboard with autopilot on.
    pub autopilot: bool,
    /// Let autopilot start a new agent in the ticket's folder when none there is free.
    pub autopilot_new_sessions: bool,
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| util::home().join(".config"))
        .join("agent-boards")
}

impl Config {
    pub fn path() -> PathBuf {
        config_dir().join("jira.json")
    }

    /// The file, then `JIRA_URL`, `JIRA_EMAIL` and `JIRA_JQL` on top.
    pub fn load() -> Result<Self> {
        let path = Self::path();
        let mut c: Config = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", util::short_path(&path)))?,
            Err(_) => Config::default(),
        };
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        if let Some(v) = env("JIRA_URL") {
            c.url = Some(v);
        }
        if let Some(v) = env("JIRA_EMAIL") {
            c.email = Some(v);
        }
        if let Some(v) = env("JIRA_JQL") {
            c.jql = Some(v);
        }
        c.url = c.url.map(|u| u.trim_end_matches('/').to_owned());
        Ok(c)
    }

    pub fn poll(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.poll_seconds.unwrap_or(120).max(30))
    }
}

/// Someone tickets are assigned to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Person {
    pub name: String,
    /// Jira's account ID, when the answer has it.
    pub id: Option<String>,
}

/// Whose tickets to ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assignee {
    Me,
    Unassigned,
    Anyone,
    Person(Person),
}

impl Assignee {
    /// `me`, `unassigned`, `anyone`, else a name or an account ID.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "me" | "mine" | "currentuser()" => Assignee::Me,
            "unassigned" | "none" | "nobody" | "empty" => Assignee::Unassigned,
            "anyone" | "any" | "all" | "everyone" => Assignee::Anyone,
            _ => Assignee::Person(Person {
                name: s.trim().to_owned(),
                id: None,
            }),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Assignee::Me => "me".into(),
            Assignee::Unassigned => "unassigned".into(),
            Assignee::Anyone => "anyone".into(),
            Assignee::Person(p) => p.name.clone(),
        }
    }

    fn clause(&self) -> Option<String> {
        match self {
            Assignee::Me => Some("assignee = currentUser()".into()),
            Assignee::Unassigned => Some("assignee is EMPTY".into()),
            Assignee::Anyone => None,
            Assignee::Person(p) => Some(format!(
                "assignee = {}",
                quote(p.id.as_deref().unwrap_or(&p.name))
            )),
        }
    }
}

/// Which statuses: one of Jira's categories, everything but done, a status by name, or any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statuses {
    NotDone,
    ToDo,
    InProgress,
    Done,
    Any,
    Named(String),
}

impl Statuses {
    /// `not done`, `to do`, `in progress`, `done`, `any`, else a status name.
    pub fn parse(s: &str) -> Self {
        let key: String = s
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect();
        match key.as_str() {
            "notdone" | "open" | "active" | "undone" => Statuses::NotDone,
            "todo" | "new" => Statuses::ToDo,
            "inprogress" | "progress" | "doing" | "indeterminate" => Statuses::InProgress,
            "done" | "closed" => Statuses::Done,
            "any" | "all" => Statuses::Any,
            _ => Statuses::Named(s.trim().to_owned()),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Statuses::NotDone => "not done".into(),
            Statuses::ToDo => "to do".into(),
            Statuses::InProgress => "in progress".into(),
            Statuses::Done => "done".into(),
            Statuses::Any => "any".into(),
            Statuses::Named(s) => format!("“{s}”"),
        }
    }

    fn clause(&self) -> Option<String> {
        match self {
            Statuses::NotDone => Some("statusCategory != Done".into()),
            Statuses::ToDo => Some("statusCategory = \"To Do\"".into()),
            Statuses::InProgress => Some("statusCategory = \"In Progress\"".into()),
            Statuses::Done => Some("statusCategory = Done".into()),
            Statuses::Any => None,
            Statuses::Named(s) => Some(format!("status = {}", quote(s))),
        }
    }
}

/// Narrows the tickets asked for: each filter adds a clause to the JQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filters {
    pub assignee: Assignee,
    pub status: Statuses,
    /// A project key (or name); `None` for every project.
    pub project: Option<String>,
}

impl Default for Filters {
    /// Your tickets that aren't done.
    fn default() -> Self {
        Filters {
            assignee: Assignee::Me,
            status: Statuses::NotDone,
            project: None,
        }
    }
}

impl Filters {
    /// Your open tickets; with a JQL in the settings, that JQL as it is.
    pub fn new(c: &Config) -> Self {
        match c.jql {
            Some(_) => Filters {
                assignee: Assignee::Anyone,
                status: Statuses::Any,
                project: None,
            },
            None => Filters::default(),
        }
    }

    /// `all` (or `any`) for every project, else the project.
    pub fn project(s: &str) -> Option<String> {
        let s = s.trim();
        (!s.is_empty() && !["all", "any"].contains(&s.to_lowercase().as_str())).then(|| s.into())
    }

    /// The JQL to send: the one in the settings (if any) and the filters' clauses joined
    /// with AND, ordered as that JQL says or by priority, then last update.
    pub fn jql(&self, base: Option<&str>) -> String {
        let base = base.unwrap_or("").trim();
        // ORDER BY ends a JQL query; the filters go before it.
        let lower = base.to_ascii_lowercase();
        let at = lower
            .rfind("order by")
            .filter(|&i| i == 0 || lower[..i].ends_with([' ', '\t', '\n', ')']));
        let (filter, order) = match at {
            Some(i) => (base[..i].trim(), base[i..].trim()),
            None => (base, DEFAULT_ORDER),
        };
        let mut parts: Vec<String> = Vec::new();
        if !filter.is_empty() {
            parts.push(format!("({filter})"));
        }
        parts.extend(self.assignee.clause());
        parts.extend(self.status.clause());
        if let Some(p) = &self.project {
            parts.push(format!("project = {}", quote(p)));
        }
        if parts.is_empty() {
            return order.to_owned();
        }
        format!("{} {order}", parts.join(" AND "))
    }

    /// `assignee me · status not done · project all`.
    pub fn describe(&self) -> String {
        format!(
            "assignee {} · status {} · project {}",
            self.assignee.label(),
            self.status.label(),
            self.project.as_deref().unwrap_or("all")
        )
    }
}

/// A JQL string literal.
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Debug, Clone, Serialize)]
pub struct Ticket {
    pub key: String,
    pub summary: String,
    pub status: String,
    /// Jira's status category: `new` (to do), `indeterminate` (in progress) or `done`.
    pub category: Option<String>,
    pub priority: Option<String>,
    pub kind: Option<String>,
    pub labels: Vec<String>,
    pub components: Vec<String>,
    pub assignee: Option<Person>,
    /// Plain text, shortened.
    pub description: String,
    pub updated: Option<DateTime<Utc>>,
    pub url: Option<String>,
}

impl Ticket {
    pub fn project(&self) -> &str {
        self.key.split('-').next().unwrap_or("")
    }

    /// Nobody has started it: a to-do status, judged by the name when Jira gives no category.
    pub fn to_do(&self) -> bool {
        match self.category.as_deref() {
            Some(c) => c == "new",
            None => {
                let s = self.status.to_lowercase();
                ![
                    "progress", "review", "done", "closed", "resolved", "testing", "qa",
                ]
                .iter()
                .any(|w| s.contains(w))
            }
        }
    }
}

/// Where tickets come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// An MCP server: the one in the settings, else Atlassian's.
    Mcp(mcp::Server),
    /// Jira's REST API with an API token.
    Rest {
        url: String,
        email: String,
        token: String,
    },
}

fn keychain(account: &str) -> Option<String> {
    let out = Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            account,
            "-w",
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// The MCP server in the settings; else the REST API when a site, email and token are all
/// there; else Atlassian's MCP server.
pub fn source(c: &Config) -> Source {
    if let Some(server) = &c.mcp {
        return Source::Mcp(server.clone());
    }
    if let (Some(url), Some(email)) = (&c.url, &c.email) {
        let token = std::env::var("JIRA_API_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| keychain(email));
        if let Some(token) = token {
            return Source::Rest {
                url: url.clone(),
                email: email.clone(),
                token,
            };
        }
    }
    Source::Mcp(mcp::Server::atlassian())
}

/// Tickets matching `jql` (at most 50), and where they came from.
pub fn search(c: &Config, source: &Source, jql: &str) -> Result<(Vec<Ticket>, String)> {
    let (answer, site) = match source {
        Source::Mcp(server) => search_mcp(c, server, jql)?,
        Source::Rest { url, email, token } => {
            let query = format!(
                "{url}/rest/api/3/search/jql?jql={}&fields={FIELDS}&maxResults=50",
                encode(jql)
            );
            let raw = curl(&query, email, token)?;
            let v: Value = serde_json::from_slice(&raw).context("reading Jira's answer")?;
            (v, Some(url.clone()))
        }
    };
    let issues = list_in(&answer, &|items| has_key(items, "key")).ok_or_else(|| {
        anyhow!(
            "unexpected answer from Jira: {}",
            util::one_line(&answer.to_string(), 160)
        )
    })?;
    let tickets = issues
        .iter()
        .filter_map(|i| ticket(i, site.as_deref()))
        .collect();
    let host = site
        .as_deref()
        .map(|s| s.trim_start_matches("https://").to_owned());
    let from = match source {
        Source::Mcp(_) => match host {
            Some(h) => format!("{h} via MCP"),
            None => "MCP".to_owned(),
        },
        Source::Rest { url, .. } => host.unwrap_or_else(|| url.clone()),
    };
    Ok((tickets, from))
}

/// Asks the MCP server: Atlassian's `searchJiraIssuesUsingJql` on the site in `url` (or the
/// first one with Jira), or mcp-atlassian's `jira_search`. Gives the answer and the site.
fn search_mcp(c: &Config, server: &mcp::Server, jql: &str) -> Result<(Value, Option<String>)> {
    let mut client = mcp::Client::start(server)?;
    let tools = client.tools()?;
    let has = |name: &str| tools.iter().any(|t| t == name);
    if has("searchJiraIssuesUsingJql") {
        let sites = client.call("getAccessibleAtlassianResources", json!({}))?;
        let (cloud, site) = pick_site(&sites, c.url.as_deref())?;
        let found = client.call(
            "searchJiraIssuesUsingJql",
            json!({
                "cloudId": cloud,
                "jql": jql,
                "fields": FIELDS.split(',').collect::<Vec<_>>(),
                "maxResults": 50,
                // The default "compact" view leaves descriptions out, whatever `fields` says.
                "view": "evidence",
            }),
        )?;
        Ok((found, Some(site)))
    } else if has("jira_search") {
        let found = client.call(
            "jira_search",
            json!({"jql": jql, "fields": FIELDS, "limit": 50}),
        )?;
        Ok((found, c.url.clone()))
    } else {
        bail!(
            "{} has no Jira search (searchJiraIssuesUsingJql or jira_search)",
            server.name()
        )
    }
}

/// The first list in an answer that `fits`: the answer itself, or one nested a few objects
/// deep (Atlassian's server answers `{"data": {"resources": […]}}`). An empty list only
/// counts under the names a list of sites or issues goes by.
fn list_in<'a>(v: &'a Value, fits: &dyn Fn(&[Value]) -> bool) -> Option<&'a Vec<Value>> {
    fn walk<'a>(
        v: &'a Value,
        name: &str,
        fits: &dyn Fn(&[Value]) -> bool,
        depth: u8,
    ) -> Option<&'a Vec<Value>> {
        match v {
            Value::Array(items) if items.is_empty() => {
                matches!(name, "" | "issues" | "resources" | "sites").then_some(items)
            }
            Value::Array(items) => fits(items).then_some(items),
            Value::Object(map) if depth > 0 => {
                map.iter().find_map(|(k, x)| walk(x, k, fits, depth - 1))
            }
            _ => None,
        }
    }
    walk(v, "", fits, 3)
}

/// Items are objects with `key` (the first one, at least).
fn has_key(items: &[Value], key: &str) -> bool {
    items.first().is_some_and(|i| i.get(key).is_some())
}

/// The cloud ID and address of the site to read: the one in `url`, else the first with Jira.
fn pick_site(answer: &Value, url: Option<&str>) -> Result<(String, String)> {
    let list = list_in(answer, &|items| has_key(items, "url"));
    let sites: Vec<(String, String, bool)> = list
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s.get("id").or_else(|| s.get("cloudId"))?.as_str()?;
            let site = s.get("url")?.as_str()?.trim_end_matches('/');
            let mentions = |k: &str| {
                s.get(k)
                    .is_some_and(|v| v.to_string().to_lowercase().contains("jira"))
            };
            Some((
                id.to_owned(),
                site.to_owned(),
                mentions("scopes") || mentions("products"),
            ))
        })
        .collect();
    let chosen = match url {
        Some(want) => sites.iter().find(|s| s.1.eq_ignore_ascii_case(want)),
        None => sites.iter().find(|s| s.2).or(sites.first()),
    };
    match (chosen, url) {
        (Some((id, site, _)), _) => Ok((id.clone(), site.clone())),
        (None, Some(want)) => bail!(
            "the Atlassian account can't reach {want}; it has: {}",
            sites
                .iter()
                .map(|s| s.1.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (None, None) => bail!(
            "the Atlassian sign-in gave access to no site: {}",
            util::one_line(&answer.to_string(), 160)
        ),
    }
}

/// The token goes to curl on stdin, so it never shows in the process list.
fn curl(url: &str, email: &str, token: &str) -> Result<Vec<u8>> {
    let auth = base64(format!("{email}:{token}").as_bytes());
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--fail-with-body",
            "--max-time",
            "30",
            "-K",
            "-",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "header = \"Authorization: Basic {auth}\"")?;
        writeln!(stdin, "header = \"Accept: application/json\"")?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let body = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "Jira: {}",
            util::one_line(format!("{err} {body}").trim(), 200)
        );
    }
    Ok(out.stdout)
}

fn ticket(issue: &Value, site: Option<&str>) -> Option<Ticket> {
    let key = issue.get("key")?.as_str()?.to_owned();
    let f = issue.get("fields").unwrap_or(issue);
    let name = |k: &str| {
        f.get(k)
            .and_then(|v| v.get("name").or(Some(v)))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let names = |k: &str| -> Vec<String> {
        f.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.get("name").or(Some(v)).and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let description = match f.get("description") {
        // Atlassian's server sends HTML for bodies markdown can't hold (media, panels…).
        Some(Value::String(s)) if s.trim_start().starts_with('<') && s.contains("</") => {
            html_text(s)
        }
        Some(Value::String(s)) => s.clone(),
        Some(doc @ Value::Object(_)) => adf_text(doc),
        _ => String::new(),
    };
    // REST answers nest the category under the status; MCP servers may name it instead.
    let category = [
        "/status/statusCategory",
        "/status/category",
        "/statusCategory",
    ]
    .iter()
    .find_map(|p| f.pointer(p))
    .and_then(|c| c.get("key").or_else(|| c.get("name")).unwrap_or(c).as_str())
    .map(category_key);
    // A link the server gives (mcp-atlassian does), else one on the site.
    let url = issue
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| u.contains("/browse/"))
        .map(str::to_owned)
        .or_else(|| site.map(|s| format!("{s}/browse/{key}")));
    let assignee = match f.get("assignee") {
        Some(Value::String(name)) if !name.trim().is_empty() => Some(Person {
            name: name.clone(),
            id: None,
        }),
        Some(a @ Value::Object(_)) => {
            let field = |keys: &[&str]| {
                keys.iter()
                    .find_map(|k| a.get(*k)?.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            field(&[
                "displayName",
                "display_name",
                "name",
                "emailAddress",
                "email",
            ])
            .map(|name| Person {
                name,
                id: field(&["accountId", "account_id"]),
            })
        }
        _ => None,
    };
    Some(Ticket {
        url,
        assignee,
        summary: f
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        status: name("status").unwrap_or_default(),
        category,
        priority: name("priority"),
        kind: name("issuetype")
            .or_else(|| name("issueType"))
            .or_else(|| name("issue_type")),
        labels: names("labels"),
        components: names("components"),
        description: util::truncate(description.trim(), 4000),
        updated: f.get("updated").and_then(|u| {
            let s = u.as_str()?;
            // Jira writes `2026-11-27T10:00:00.000+0700`.
            DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z")
                .or_else(|_| DateTime::parse_from_rfc3339(s))
                .ok()
                .map(|d| d.with_timezone(&Utc))
        }),
        key,
    })
}

/// Jira's status category key (`new`, `indeterminate`, `done`) from a key or its name.
fn category_key(s: &str) -> String {
    match s.trim().to_lowercase().as_str() {
        "new" | "to do" | "todo" | "open" => "new".into(),
        "indeterminate" | "in progress" => "indeterminate".into(),
        "done" | "complete" | "completed" => "done".into(),
        other => other.to_owned(),
    }
}

/// Plain text of an HTML body: tags out (a line break after each block), entities decoded.
fn html_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('>') else {
            break;
        };
        let tag = rest[start + 1..start + len]
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let block = matches!(
            tag.as_str(),
            "br" | "p"
                | "div"
                | "li"
                | "tr"
                | "pre"
                | "blockquote"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        );
        if block && !out.ends_with('\n') {
            out.push('\n');
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Plain text of an Atlassian Document Format tree: text nodes, a line per block.
fn adf_text(node: &Value) -> String {
    let mut out = String::new();
    fn walk(n: &Value, out: &mut String) {
        if let Some(t) = n.get("text").and_then(Value::as_str) {
            out.push_str(t);
        }
        if n.get("type").and_then(Value::as_str) == Some("hardBreak") {
            out.push('\n');
        }
        if let Some(children) = n.get("content").and_then(Value::as_array) {
            for c in children {
                walk(c, out);
            }
            let block = matches!(
                n.get("type").and_then(Value::as_str),
                Some("paragraph" | "heading" | "listItem" | "codeBlock" | "blockquote")
            );
            if block && !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    walk(node, &mut out);
    out
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Standard base64, with padding.
pub fn base64(input: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Opens the ticket in the browser.
pub fn open(t: &Ticket) -> Result<()> {
    let url = t.url.as_deref().ok_or_else(|| {
        anyhow!(
            "no link for {}: set url in {}",
            t.key,
            util::short_path(&Config::path())
        )
    })?;
    let status = Command::new("open").arg(url).status()?;
    if !status.success() {
        bail!("could not open {url}");
    }
    Ok(())
}
