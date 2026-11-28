//! Session readers: each agent stores its live state differently on disk.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod gemini;
pub mod kiro;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};

/// What a provider knows about a running agent process.
#[derive(Debug, Clone)]
pub struct ProcCtx<'a> {
    /// User-facing root process of the agent.
    pub pid: u32,
    /// Root plus helper/descendant processes; some agents record a child's PID.
    pub pids: &'a [u32],
    pub cwd: Option<&'a Path>,
    pub started: DateTime<Utc>,
    /// Command line of the root process.
    pub args: &'a [String],
}

/// A session file (or conversation) that may belong to one of several processes
/// running in the same directory.
#[derive(Debug, Clone)]
pub struct Candidate<K> {
    pub key: K,
    pub created: DateTime<Utc>,
    pub modified: DateTime<Utc>,
}

/// Matches session files to processes when the agent doesn't record its PID.
///
/// A session created at time T belongs to the process (same directory) that started
/// most recently before T. Each process then takes its most recently modified session.
/// Processes left without one (e.g. they resumed an older session) take the newest
/// unclaimed session that was modified after they started.
pub fn assign_by_time<K: Clone + Eq + std::hash::Hash>(
    procs: &[(u32, DateTime<Utc>)],
    items: &[Candidate<K>],
) -> HashMap<u32, K> {
    let slack = Duration::seconds(5);
    let mut owned: HashMap<u32, &Candidate<K>> = HashMap::new();
    for item in items {
        let owner = procs
            .iter()
            .filter(|(_, start)| *start <= item.created + slack)
            .max_by_key(|(_, start)| *start);
        if let Some((pid, start)) = owner
            && item.modified + slack >= *start
        {
            let slot = owned.entry(*pid).or_insert(item);
            if item.modified > slot.modified {
                *slot = item;
            }
        }
    }

    let mut taken: HashSet<K> = owned.values().map(|c| c.key.clone()).collect();
    let mut out: HashMap<u32, K> = owned
        .into_iter()
        .map(|(pid, c)| (pid, c.key.clone()))
        .collect();

    let mut waiting: Vec<&(u32, DateTime<Utc>)> = procs
        .iter()
        .filter(|(pid, _)| !out.contains_key(pid))
        .collect();
    // Newest processes pick first: they are the likeliest to have touched a file recently.
    waiting.sort_by_key(|(_, start)| std::cmp::Reverse(*start));
    for (pid, start) in waiting {
        let best = items
            .iter()
            .filter(|c| !taken.contains(&c.key) && c.modified + slack >= *start)
            .max_by_key(|c| c.modified);
        if let Some(c) = best {
            taken.insert(c.key.clone());
            out.insert(*pid, c.key.clone());
        }
    }
    out
}

/// Groups process contexts by working directory.
pub fn by_cwd<'a, 'b>(procs: &'b [ProcCtx<'a>]) -> HashMap<&'a Path, Vec<&'b ProcCtx<'a>>> {
    let mut map: HashMap<&Path, Vec<&ProcCtx>> = HashMap::new();
    for p in procs {
        if let Some(cwd) = p.cwd {
            map.entry(cwd).or_default().push(p);
        }
    }
    map
}
