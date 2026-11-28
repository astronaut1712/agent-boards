//! Matching Jira tickets to agents: which folder a ticket belongs in, which agents could take
//! it (a free session there, or a new one), and what has already been handed out.
//!
//! Handing a ticket to an agent types a prompt into its terminal, like `send` does. Ticket text
//! comes from whoever wrote the ticket, so it reaches the agent as a task description, and the
//! agent's own permission prompts still apply. Autopilot only gives a ticket to an agent that is
//! free (finished its turn or idle), one ticket per agent at a time, and never interrupts work.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::jira::{self, Assignee, Config, Filters, Person, Ticket};
use crate::launch::{self, Folder};
use crate::mcp;
use crate::model::{Agent, AgentKind, Status};
use crate::send;
use crate::util;

/// Most tickets autopilot hands out per check.
const AUTOPILOT_BATCH: usize = 2;
/// How long a new session gets to come up before its ticket is given up on.
const START_TIMEOUT: Duration = Duration::from_secs(90);

/// Who could take a ticket.
#[derive(Debug, Clone, PartialEq)]
pub enum Candidate {
    /// A running session that is free now.
    Agent {
        pid: u32,
        kind: AgentKind,
        project: String,
        dir: Option<PathBuf>,
    },
    /// A new session in a folder.
    New { kind: AgentKind, dir: PathBuf },
}

impl Candidate {
    pub fn describe(&self) -> String {
        match self {
            Candidate::Agent { kind, project, .. } => format!("{} · {project}", kind.label()),
            Candidate::New { kind, dir } => {
                format!("new {} in {}", kind.label(), util::file_name(dir))
            }
        }
    }

    pub fn kind(&self) -> AgentKind {
        match self {
            Candidate::Agent { kind, .. } | Candidate::New { kind, .. } => *kind,
        }
    }
}

/// What is known about one ticket: where it belongs and who could take it, best first.
#[derive(Debug, Clone)]
pub struct Plan {
    pub ticket: Ticket,
    /// The folder it belongs in, and why.
    pub folder: Option<(PathBuf, String)>,
    pub candidates: Vec<Candidate>,
    /// A running session already works on it (its title or prompt names the ticket).
    pub working: Option<(u32, String)>,
}

/// A ticket handed to an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub key: String,
    pub pid: Option<u32>,
    pub kind: AgentKind,
    pub dir: Option<PathBuf>,
    pub at: DateTime<Utc>,
    pub auto: bool,
    /// The agent went back to waiting after working on it.
    pub finished: bool,
}

/// Assignments survive restarts, so tickets aren't handed out twice.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Ledger {
    pub assignments: Vec<Assignment>,
}

impl Ledger {
    fn path() -> PathBuf {
        jira::config_dir().join("assignments.json")
    }

    pub fn load() -> Self {
        std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn of(&self, key: &str) -> Option<&Assignment> {
        self.assignments.iter().rev().find(|a| a.key == key)
    }

    /// The ticket an agent is busy with, if any.
    fn busy(&self, pid: u32) -> bool {
        self.assignments
            .iter()
            .any(|a| a.pid == Some(pid) && !a.finished)
    }
}

/// Lowercase letters-and-digits words, in order.
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The folder a ticket belongs in: the configured mapping first (`components`, `labels`, then
/// project key), then a folder whose name the ticket's summary, labels or components spell out.
fn folder_for(t: &Ticket, c: &Config, folders: &[Folder]) -> Option<(PathBuf, String)> {
    let expand = |s: &str| match s.strip_prefix('~') {
        Some(rest) => util::home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(s),
    };
    for comp in &t.components {
        if let Some(d) = c.folders.get(&format!("component:{comp}")) {
            return Some((expand(d), format!("component {comp}")));
        }
    }
    for label in &t.labels {
        if let Some(d) = c.folders.get(&format!("label:{label}")) {
            return Some((expand(d), format!("label {label}")));
        }
    }
    if let Some(d) = c.folders.get(t.project()) {
        return Some((expand(d), format!("project {}", t.project())));
    }
    // A folder whose whole name the ticket spells out, as in "[billing-service] Fix …"
    // or label "web-app". The longest name wins; on a tie, the most recent folder.
    let text = format!(
        "{} {} {}",
        t.summary,
        t.labels.join(" "),
        t.components.join(" ")
    );
    let have = tokens(&text);
    let mut best: Option<(usize, &Folder)> = None;
    for f in folders {
        let need = tokens(&util::file_name(&f.path));
        if need.is_empty() || !have.windows(need.len()).any(|w| w == need.as_slice()) {
            continue;
        }
        if best.is_none_or(|(n, _)| need.len() > n) {
            best = Some((need.len(), f));
        }
    }
    best.map(|(_, f)| {
        (
            f.path.clone(),
            format!("named in the ticket ({})", util::file_name(&f.path)),
        )
    })
}

fn free(a: &Agent) -> bool {
    matches!(a.status, Status::Waiting | Status::Idle)
}

fn mentions(a: &Agent, key: &str) -> bool {
    let Some(s) = &a.session else { return false };
    [s.title.as_deref(), s.last_prompt.as_deref()]
        .into_iter()
        .flatten()
        .any(|t| t.contains(key))
}

/// Plans for each ticket: its folder, who works on it, and who could.
pub fn plan(
    tickets: &[Ticket],
    c: &Config,
    agents: &[Agent],
    folders: &[Folder],
    ledger: &Ledger,
) -> Vec<Plan> {
    let prefer = c
        .agent
        .as_deref()
        .and_then(|a| <AgentKind as clap::ValueEnum>::from_str(a, true).ok());
    tickets
        .iter()
        .map(|t| {
            let folder = folder_for(t, c, folders);
            let working = agents
                .iter()
                .find(|a| mentions(a, &t.key))
                .map(|a| (a.pid, format!("{} · {}", a.kind.label(), a.project)));
            let mut candidates = Vec::new();
            let here = |a: &&Agent| folder.as_ref().is_some_and(|(d, _)| a.cwd.as_deref() == Some(d.as_path()));
            // Free sessions in the ticket's folder, the preferred agent first; then other free
            // sessions; then a new session in the folder.
            let mut free_agents: Vec<&Agent> = agents
                .iter()
                .filter(|a| free(a) && !ledger.busy(a.pid))
                .collect();
            free_agents.sort_by_key(|a| (!here(a), Some(a.kind) != prefer, a.status != Status::Waiting));
            for a in free_agents {
                candidates.push(Candidate::Agent {
                    pid: a.pid,
                    kind: a.kind,
                    project: a.project.clone(),
                    dir: a.cwd.clone(),
                });
            }
            if let Some((dir, _)) = &folder {
                let kind = prefer
                    .or_else(|| agents.iter().find(|a| a.cwd.as_deref() == Some(dir.as_path())).map(|a| a.kind))
                    .unwrap_or(AgentKind::Claude);
                // A new session goes right after the free ones in the folder.
                let at = candidates
                    .iter()
                    .position(|c| matches!(c, Candidate::Agent { dir: d, .. } if d.as_deref() != Some(dir.as_path())))
                    .unwrap_or(candidates.len());
                candidates.insert(at, Candidate::New { kind, dir: dir.clone() });
            }
            Plan {
                ticket: t.clone(),
                folder,
                candidates,
                working,
            }
        })
        .collect()
}

/// The prompt for a ticket, from the configured template.
pub fn prompt(t: &Ticket, c: &Config) -> String {
    const DEFAULT: &str = "Work on Jira ticket {key}: {summary}. {url} The ticket says (as written by its reporter): {description}";
    let description = util::one_line(&t.description, 1500);
    c.prompt
        .as_deref()
        .unwrap_or(DEFAULT)
        .replace("{key}", &t.key)
        .replace("{summary}", &t.summary)
        .replace("{url}", t.url.as_deref().unwrap_or(""))
        .replace(
            "{description}",
            if description.is_empty() {
                "(no description)"
            } else {
                &description
            },
        )
}

/// A new session that should get its ticket once it is up.
struct Starting {
    key: String,
    kind: AgentKind,
    dir: PathBuf,
    prompt: String,
    known: HashSet<u32>,
    since: Instant,
    auto: bool,
}

/// What happened, for the dashboard to show.
pub struct Note {
    pub text: String,
    pub error: bool,
}

/// Tickets fetched in the background, their plans, assignments and autopilot.
pub struct Dispatcher {
    pub config: Option<Config>,
    pub error: Option<String>,
    pub source: Option<String>,
    pub plans: Vec<Plan>,
    pub ledger: Ledger,
    pub autopilot: bool,
    pub fetched: Option<DateTime<Utc>>,
    tickets: Vec<Ticket>,
    folders: Vec<Folder>,
    pending: Option<Receiver<Result<Fetched, Failed>>>,
    next: Option<Instant>,
    /// The last check ended in a sign-in that didn't finish: wait for `refresh`, since
    /// checking again would open another sign-in page.
    paused: bool,
    starting: Vec<Starting>,
    /// Session statuses last seen for agents with an open assignment.
    seen: HashMap<u32, Status>,
    /// Jira is only checked once the tickets view was opened, or autopilot is on.
    pub active: bool,
    /// What the tickets asked for are narrowed to.
    pub filters: Filters,
    /// Assignees, statuses and projects seen in answers so far: what the filters offer.
    pub known: Known,
    /// Autopilot was told it waits for the assignee filter to be "me".
    told_wait: bool,
}

/// Values seen in Jira's answers, sorted.
#[derive(Default)]
pub struct Known {
    pub people: Vec<Person>,
    pub statuses: Vec<String>,
    pub projects: Vec<String>,
}

impl Known {
    fn learn(&mut self, tickets: &[Ticket]) {
        for t in tickets {
            if let Some(p) = &t.assignee
                && !self.people.iter().any(|k| k.name == p.name && k.id == p.id)
            {
                self.people.push(p.clone());
            }
            if !t.status.is_empty() && !self.statuses.contains(&t.status) {
                self.statuses.push(t.status.clone());
            }
            let project = t.project().to_owned();
            if !project.is_empty() && !self.projects.contains(&project) {
                self.projects.push(project);
            }
        }
        self.people.sort_by_key(|p| p.name.to_lowercase());
        self.statuses.sort_by_key(|s| s.to_lowercase());
        self.projects.sort();
    }
}

type Fetched = (Vec<Ticket>, String, Vec<Folder>);
/// The error, and whether it was a sign-in that didn't finish.
type Failed = (String, bool);

impl Dispatcher {
    pub fn new() -> Self {
        let (config, error) = match Config::load() {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e.to_string())),
        };
        Dispatcher {
            autopilot: config.as_ref().is_some_and(|c| c.autopilot),
            active: config.as_ref().is_some_and(|c| c.autopilot),
            filters: config.as_ref().map(Filters::new).unwrap_or_default(),
            known: Known::default(),
            told_wait: false,
            config,
            error,
            source: None,
            plans: Vec::new(),
            ledger: Ledger::load(),
            fetched: None,
            tickets: Vec::new(),
            folders: Vec::new(),
            pending: None,
            next: None,
            paused: false,
            starting: Vec::new(),
            seen: HashMap::new(),
        }
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// New sessions still coming up for their ticket.
    pub fn pending_starts(&self) -> usize {
        self.starting.len()
    }

    /// Checks Jira again now.
    pub fn refresh(&mut self) {
        self.next = None;
        self.paused = false;
    }

    /// Asks for other tickets: what was shown goes, and Jira is checked again now.
    pub fn set_filters(&mut self, filters: Filters) {
        if filters != self.filters {
            self.filters = filters;
            self.tickets.clear();
            self.plans.clear();
            self.error = None;
            self.fetched = None;
            // An answer still on its way is for the old filters.
            self.pending = None;
            self.told_wait = false;
        }
        self.refresh();
    }

    /// The JQL sent to Jira.
    pub fn jql(&self) -> String {
        self.filters
            .jql(self.config.as_ref().and_then(|c| c.jql.as_deref()))
    }

    /// Autopilot only hands out your own tickets: it waits while the assignee filter shows
    /// someone else's, unassigned ones or anyone's (unless your own JQL decides whose).
    pub fn autopilot_ok(&self) -> bool {
        match self.filters.assignee {
            Assignee::Me => true,
            Assignee::Anyone => self.config.as_ref().is_some_and(|c| c.jql.is_some()),
            Assignee::Unassigned | Assignee::Person(_) => false,
        }
    }

    /// Fetches when due, re-plans against the agents, follows assignments, and runs
    /// autopilot. Call it with every snapshot (and while the tickets view is open).
    pub fn tick(&mut self, agents: &[Agent]) -> Vec<Note> {
        let mut notes = Vec::new();
        let Some(config) = self.config.clone() else {
            return notes;
        };
        if !self.active {
            return notes;
        }
        if let Some(rx) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            self.pending = None;
            match result {
                Ok((tickets, source, folders)) => {
                    self.known.learn(&tickets);
                    self.tickets = tickets;
                    self.source = Some(source);
                    self.folders = folders;
                    self.error = None;
                    self.fetched = Some(Utc::now());
                }
                Err((e, sign_in)) => {
                    self.error = Some(e);
                    self.paused = sign_in;
                }
            }
            self.next = Some(Instant::now() + config.poll());
        }
        if self.pending.is_none() && !self.paused && self.next.is_none_or(|t| Instant::now() >= t) {
            let (tx, rx) = mpsc::channel();
            let c = config.clone();
            let jql = self.jql();
            let running = agents.to_vec();
            thread::spawn(move || {
                let source = jira::source(&c);
                let result = jira::search(&c, &source, &jql)
                    .map(|(tickets, from)| (tickets, from, launch::folders(&running)));
                let _ =
                    tx.send(result.map_err(|e| (format!("{e:#}"), e.is::<mcp::SignInTimeout>())));
            });
            self.pending = Some(rx);
            self.next = Some(Instant::now() + config.poll());
        }
        self.follow(agents, &mut notes);
        self.plans = plan(&self.tickets, &config, agents, &self.folders, &self.ledger);
        if self.autopilot {
            if self.autopilot_ok() {
                self.autopilot(&config, agents, &mut notes);
            } else if !self.told_wait {
                self.told_wait = true;
                notes.push(Note {
                    text: "autopilot waits: it only hands out your own tickets (assignee: me)"
                        .into(),
                    error: false,
                });
            }
        }
        notes
    }

    /// Marks assignments finished once their agent has worked and is free again, and hands
    /// tickets to new sessions that have come up.
    fn follow(&mut self, agents: &[Agent], notes: &mut Vec<Note>) {
        let by_pid: HashMap<u32, &Agent> = agents.iter().map(|a| (a.pid, a)).collect();
        let mut changed = false;
        for a in self.ledger.assignments.iter_mut().filter(|a| !a.finished) {
            let Some(pid) = a.pid else { continue };
            match by_pid.get(&pid) {
                None => {
                    a.finished = true;
                    changed = true;
                }
                Some(agent) => {
                    let before = self.seen.insert(pid, agent.status);
                    if before == Some(Status::Working) && free(agent) {
                        a.finished = true;
                        changed = true;
                        notes.push(Note {
                            text: format!("{} finished its turn on {}", agent.project, a.key),
                            error: false,
                        });
                    }
                }
            }
        }
        let mut still = Vec::new();
        for s in std::mem::take(&mut self.starting) {
            // A new session may have no session data yet ("running"); give it a few seconds
            // to draw its prompt.
            let up = agents.iter().find(|a| {
                a.kind == s.kind
                    && !s.known.contains(&a.pid)
                    && a.cwd.as_deref().map(Path::new) == Some(s.dir.as_path())
                    && (free(a) || a.status == Status::Running)
                    && (Utc::now() - a.started_at).num_seconds() >= 6
            });
            match up {
                Some(a) => match deliver(a.pid, &s.prompt) {
                    Ok(place) => {
                        self.ledger.assignments.push(Assignment {
                            key: s.key.clone(),
                            pid: Some(a.pid),
                            kind: s.kind,
                            dir: Some(s.dir.clone()),
                            at: Utc::now(),
                            auto: s.auto,
                            finished: false,
                        });
                        changed = true;
                        notes.push(Note {
                            text: format!(
                                "{} → new {} in {} ({place})",
                                s.key,
                                s.kind.label(),
                                util::file_name(&s.dir)
                            ),
                            error: false,
                        });
                    }
                    Err(e) => notes.push(Note {
                        text: format!("{}: {e}", s.key),
                        error: true,
                    }),
                },
                None if s.since.elapsed() > START_TIMEOUT => notes.push(Note {
                    text: format!(
                        "{}: the new {} session didn't come up",
                        s.key,
                        s.kind.label()
                    ),
                    error: true,
                }),
                None => still.push(s),
            }
        }
        self.starting = still;
        if changed {
            self.ledger.save();
        }
    }

    /// Gives a ticket to a candidate: types the prompt into a free session, or starts a new
    /// session and types it once that is ready.
    pub fn assign(&mut self, key: &str, who: &Candidate, agents: &[Agent], auto: bool) -> Note {
        let Some(config) = self.config.clone() else {
            return Note {
                text: "Jira isn't set up".into(),
                error: true,
            };
        };
        let Some(ticket) = self.tickets.iter().find(|t| t.key == key).cloned() else {
            return Note {
                text: format!("{key} is no longer in the list"),
                error: true,
            };
        };
        let text = prompt(&ticket, &config);
        let tag = if auto { "autopilot: " } else { "" };
        match who {
            Candidate::Agent {
                pid,
                kind,
                project,
                dir,
            } => {
                let ready = agents.iter().find(|a| a.pid == *pid).is_some_and(free);
                if !ready {
                    return Note {
                        text: format!("{project} is busy now; pick another agent"),
                        error: true,
                    };
                }
                match deliver(*pid, &text) {
                    Ok(place) => {
                        self.ledger.assignments.push(Assignment {
                            key: key.to_owned(),
                            pid: Some(*pid),
                            kind: *kind,
                            dir: dir.clone(),
                            at: Utc::now(),
                            auto,
                            finished: false,
                        });
                        self.seen.insert(*pid, Status::Waiting);
                        self.ledger.save();
                        Note {
                            text: format!("{tag}{key} → {} · {project} ({place})", kind.label()),
                            error: false,
                        }
                    }
                    Err(e) => Note {
                        text: format!("{tag}{key}: {e}"),
                        error: true,
                    },
                }
            }
            Candidate::New { kind, dir } => {
                let command = launch::default_command(*kind, agents);
                match launch::spawn(dir, &command) {
                    Ok(l) => {
                        self.starting.push(Starting {
                            key: key.to_owned(),
                            kind: *kind,
                            dir: dir.clone(),
                            prompt: text,
                            known: agents.iter().map(|a| a.pid).collect(),
                            since: Instant::now(),
                            auto,
                        });
                        Note {
                            text: format!(
                                "{tag}{key}: starting {} in {} ({}); the ticket follows once it's up",
                                kind.label(),
                                util::file_name(dir),
                                l.place
                            ),
                            error: false,
                        }
                    }
                    Err(e) => Note {
                        text: format!("{tag}{key}: {e}"),
                        error: true,
                    },
                }
            }
        }
    }

    /// Hands out tickets nobody has: only to a free session in the ticket's own folder (or a
    /// new one there, when allowed), a couple per check.
    fn autopilot(&mut self, config: &Config, agents: &[Agent], notes: &mut Vec<Note>) {
        let mut given = 0;
        let mut taken: HashSet<u32> = HashSet::new();
        let plans = self.plans.clone();
        for p in plans {
            if given >= AUTOPILOT_BATCH {
                break;
            }
            let key = &p.ticket.key;
            // Only tickets nobody started: an in-progress one may be yours, in a session whose
            // title doesn't name it.
            if !p.ticket.to_do()
                || p.working.is_some()
                || self.ledger.of(key).is_some()
                || self.starting.iter().any(|s| &s.key == key)
            {
                continue;
            }
            let Some((dir, _)) = &p.folder else { continue };
            // Only sessions idle for a while: one that just finished a turn may be in the
            // middle of a conversation with you.
            let idle = |pid: &u32| {
                agents
                    .iter()
                    .any(|a| a.pid == *pid && a.status == Status::Idle)
            };
            let pick = p.candidates.iter().find(|c| match c {
                Candidate::Agent { pid, dir: d, .. } => {
                    d.as_ref() == Some(dir) && !taken.contains(pid) && idle(pid)
                }
                Candidate::New { .. } => config.autopilot_new_sessions,
            });
            let Some(who) = pick.cloned() else { continue };
            if let Candidate::Agent { pid, .. } = &who {
                taken.insert(*pid);
            }
            notes.push(self.assign(key, &who, agents, true));
            given += 1;
        }
    }
}

/// Types the prompt into the agent's pane.
fn deliver(pid: u32, prompt: &str) -> anyhow::Result<String> {
    let pane = send::locate(pid)?;
    send::send(&pane, prompt)?;
    Ok(pane.describe())
}
