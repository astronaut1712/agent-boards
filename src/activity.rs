//! What each agent did lately, as its session log tells it: the prompts it was given, the tools
//! it ran and how they ended, what it said back, what it asked. The providers write it down as
//! they read the logs; the logs layout shows it.

use std::collections::VecDeque;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::util;

/// Entries a session keeps; older ones go.
const KEEP: usize = 200;
/// Characters of a text kept: more than a tile shows.
const TEXT: usize = 600;

/// One step in the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Counts up through the session's log: where a view that went back through it stays put
    /// while new steps come in.
    pub seq: u64,
    pub at: Option<DateTime<Utc>>,
    pub what: What,
    /// The prompt, the reply, the tool's argument, the error: on one line, cut short and with
    /// credentials masked.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// The prompt it was given.
    Prompt,
    /// What it said back.
    Reply,
    /// A tool call, by the tool's name (`text` is its argument), and how it ended once it has.
    Tool {
        name: String,
        id: String,
        ended: Option<Ended>,
    },
    /// It waits for an approval or an answer.
    Asks,
    /// An error, or a turn cut short.
    Error,
    /// A sub-agent started (`ok` none) or ended.
    Sub { ok: Option<bool> },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ended {
    pub at: Option<DateTime<Utc>>,
    pub ok: bool,
}

/// A session's log as a provider writes it down.
#[derive(Debug, Default)]
pub struct Log {
    entries: VecDeque<Entry>,
    /// The next entry's `seq`.
    next: u64,
    /// The entries as last handed out, until they change.
    shared: Option<Arc<[Entry]>>,
}

impl Log {
    pub fn prompt(&mut self, at: Option<DateTime<Utc>>, text: &str) {
        self.push(at, What::Prompt, text);
    }

    pub fn reply(&mut self, at: Option<DateTime<Utc>>, text: &str) {
        self.push(at, What::Reply, text);
    }

    pub fn asks(&mut self, at: Option<DateTime<Utc>>, text: &str) {
        self.push(at, What::Asks, text);
    }

    pub fn error(&mut self, at: Option<DateTime<Utc>>, text: &str) {
        self.push(at, What::Error, text);
    }

    pub fn sub(&mut self, at: Option<DateTime<Utc>>, ok: Option<bool>, text: &str) {
        self.push(at, What::Sub { ok }, text);
    }

    /// A tool call, described as `util::describe_tool` describes it: `Name: argument`.
    pub fn tool(&mut self, at: Option<DateTime<Utc>>, id: &str, desc: &str) {
        self.call(at, id, desc, None);
    }

    /// A tool call logged once it was over, and how it went.
    pub fn done(&mut self, at: Option<DateTime<Utc>>, id: &str, desc: &str, ok: bool) {
        self.call(at, id, desc, Some(Ended { at, ok }));
    }

    fn call(&mut self, at: Option<DateTime<Utc>>, id: &str, desc: &str, ended: Option<Ended>) {
        let (name, arg) = desc.split_once(": ").unwrap_or((desc, ""));
        let what = What::Tool {
            name: name.to_owned(),
            id: id.to_owned(),
            ended,
        };
        self.push(at, what, arg);
    }

    /// The tool call `id` ended, well or not.
    pub fn ended(&mut self, id: &str, at: Option<DateTime<Utc>>, ok: bool) {
        if id.is_empty() {
            return;
        }
        let call = self
            .entries
            .iter_mut()
            .rev()
            .find_map(|e| match &mut e.what {
                What::Tool {
                    id: i,
                    ended: ended @ None,
                    ..
                } if i == id => Some(ended),
                _ => None,
            });
        if let Some(ended) = call {
            *ended = Some(Ended { at, ok });
            self.shared = None;
        }
    }

    fn push(&mut self, at: Option<DateTime<Utc>>, what: What, text: &str) {
        let text = util::one_line(text, TEXT);
        if text.is_empty() && !matches!(what, What::Tool { .. }) {
            return;
        }
        // Some agents log the same reply twice (as a message and as the turn's last one).
        if self
            .entries
            .iter()
            .rev()
            .take(3)
            .any(|e| e.what == what && e.text == text)
        {
            return;
        }
        self.entries.push_back(Entry {
            seq: self.next,
            at,
            what,
            text,
        });
        self.next += 1;
        if self.entries.len() > KEEP {
            self.entries.pop_front();
        }
        self.shared = None;
    }

    /// The entries, oldest first, to hand out with a snapshot: the same ones until they change,
    /// so a snapshot copied costs nothing more.
    pub fn shared(&mut self) -> Arc<[Entry]> {
        self.shared
            .get_or_insert_with(|| self.entries.iter().cloned().collect())
            .clone()
    }
}
