//! Words for the agent: one record for what the core has to say and for
//! what other plugins pass on with `aigit agent tell`, and one set of rules
//! for whose they are and when they are done.
//!
//! A word hangs on files (`paths`) and belongs to the agent that changed
//! them (`owner`). It is said when that agent, or one above it, changes one
//! of the files (`deliver.rs`); a word to act on (`todo`) that was never
//! said is handed over when its owner's turn is over (`turn.rs`). A word
//! with no files can only be a todo (`tell` refuses notes without files).

use super::run::now;
use super::state::DirState;
use super::words;
use crate::contract::HookEvent;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Whether concrete file `file` matches a word's target path `target`:
/// either the exact file or a file beneath directory prefix `target`.
pub fn path_matches(file: &str, target: &str) -> bool {
    file == target
        || file
            .strip_prefix(target)
            .is_some_and(|rest| rest.starts_with('/'))
}
pub const CORE: &str = "aigit-agent";
pub const TELL: &str = "tell";
/// The main agent, as an owner or as the agent behind a call.
pub const MAIN: &str = "";
/// A subagent the host gave no id for.
pub const UNNAMED: &str = "?";
/// The most files whose writers are remembered.
const MAX_WRITERS: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    /// What it is about; with `from`, a newer word replaces the older one.
    pub key: String,
    /// `aigit-agent` (the core's own) or `tell` (another plugin's).
    pub from: String,
    /// Something to act on, rather than a note to read.
    pub todo: bool,
    /// The files it hangs on (relative to the work directory).
    pub paths: Vec<String>,
    /// Whose it is: `None` while nobody has changed its files (the first
    /// agent that does claims it), `""` the main agent, else a subagent.
    pub owner: Option<String>,
    pub text: String,
    pub since: u64,
    /// Files it has been said at.
    pub told: Vec<String>,
    /// Files to take as changed at the next moment that can carry words:
    /// changed one step before the word was hung, or changed at a moment
    /// the host could not carry words.
    pub due: Vec<String>,
    /// When it was first said.
    pub said: Option<u64>,
    /// Kept once done, until withdrawn: so the same words are not said
    /// again (`tell`), or not worked out again (another change's conflict).
    pub keep: bool,
    /// Reading one of its files silently clears that file from this word
    /// without saying anything (e.g. `caught-up`: the agent just read the
    /// latest content, so no warning is needed unless it edits without reading).
    #[serde(default, alias = "said_on_read")]
    pub read_clears: bool,
    /// When set, saying this word at a subset of its files renders this
    /// template with those files (replacing `{files}`) instead of saying
    /// the whole `text`.
    pub per_file: Option<String>,
    /// The version the words were worked out from (`tell --version`), and
    /// its tree: while the directory's files have changed since and the
    /// teller has not said them again for the new version, they wait (see
    /// `DirState::behind`).
    pub version: Option<String>,
    pub version_tree: Option<String>,
    /// When the words were first due while behind: they wait at most
    /// `aigit-agent.confirmWait` seconds from then, and are then said as
    /// usual, marked as possibly out of date.
    pub stale_since: Option<u64>,
    /// The tree of the version the directory recorded at the step that last
    /// changed one of the files the word is due at: words confirmed for
    /// that still hold for what triggered them (see `DirState::behind`).
    pub due_tree: Option<String>,
    /// The main commit the words were worked out from (`tell --main`):
    /// while main has moved on and the teller has not said them again for
    /// the new main, they wait like words behind their version.
    pub main: Option<String>,
    /// When the teller said it is checking the words again (`tell
    /// --checking`): they wait until it confirms or takes them back, at
    /// most `aigit-agent.checkWait` seconds from then (see `premise.rs`).
    pub checking: Option<u64>,
    /// Where in each file what the word is about is, for words said per
    /// file (`第 3 行、第 10–12 行`): named after the file when it is said.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub spots: BTreeMap<String, String>,
}

impl Word {
    /// A word from `from` under `key`, not said yet.
    pub fn new(from: &str, key: &str, todo: bool, paths: Vec<String>, text: String) -> Word {
        Word {
            key: key.into(),
            from: from.into(),
            todo,
            paths,
            text,
            keep: from == TELL,
            ..Word::default()
        }
    }

    /// Text to say when `paths` triggered this word: rendered from
    /// `per_file` for just those files if set, otherwise the whole `text`.
    pub fn text_for(&self, paths: &[String]) -> String {
        match &self.per_file {
            Some(template) if !paths.is_empty() => words::fill_at(template, paths, &self.spots),
            _ => self.text.clone(),
        }
    }

    /// Nothing more to say: said at every file, or said once if it has none.
    pub fn done(&self) -> bool {
        if self.paths.is_empty() {
            self.said.is_some()
        } else {
            self.paths.iter().all(|p| self.told.contains(p))
        }
    }

    /// Said as a whole (at the end of a turn), or taken as said (dropped).
    pub fn finish(&mut self, at: u64) {
        self.told = self.paths.clone();
        self.due.clear();
        self.due_tree = None;
        self.said.get_or_insert(at);
    }
}

/// The agent behind a call: `""` for the main agent.
pub fn agent_of(event: &HookEvent) -> String {
    match &event.subagent {
        None => MAIN.into(),
        Some(sub) => sub.id.clone().unwrap_or_else(|| UNNAMED.into()),
    }
}

/// Words the main agent owns or that nobody owns yet.
pub fn mains(owner: Option<&str>) -> bool {
    owner.is_none_or(|o| o == MAIN)
}

impl DirState {
    pub fn word(&self, from: &str, key: &str) -> Option<&Word> {
        self.find(from, key).map(|i| &self.words[i])
    }

    /// Where the word from `from` under `key` is.
    pub fn find(&self, from: &str, key: &str) -> Option<usize> {
        self.words
            .iter()
            .position(|w| w.from == from && w.key == key)
    }

    /// Hang a word, replacing the one under the same key. The same words
    /// on the same files change nothing. `carry`: what has been said of the
    /// old one still counts for the files both have (the same thing, its
    /// files changed); otherwise the new word starts unsaid.
    ///
    /// A note hung while the session is closed is not kept: nobody would
    /// read it (the core's is dropped, another plugin's is kept as said).
    /// Returns whether the word waits to be said.
    pub fn put(&mut self, mut word: Word, carry: bool) -> bool {
        let at = now();
        let old = self.find(&word.from, &word.key);
        if let Some(i) = old {
            let o = &mut self.words[i];
            if o.text == word.text
                && o.todo == word.todo
                && o.paths == word.paths
                && o.per_file == word.per_file
                && o.read_clears == word.read_clears
            {
                // The same words for another version or main: they still hold.
                let moved = o.version != word.version || o.main != word.main;
                o.version = word.version;
                o.version_tree = word.version_tree;
                o.main = word.main;
                self.settle(i, moved);
                return !self.words[i].done();
            }
        }
        let old = old.map(|i| self.words.remove(i));
        word.since = at;
        if carry && let Some(o) = &old {
            word.since = o.since;
            word.told = keep_in(&o.told, &word.paths);
            word.due = keep_in(&o.due, &word.paths);
            if !word.due.is_empty() {
                word.due_tree = o.due_tree.clone();
            }
            word.said = o.said;
            word.owner = o.owner.clone();
        }
        if word.owner.is_none() {
            word.owner = self.owner_of(&word.paths);
        }
        // Changed by the step just before: said at the next one.
        for p in &word.paths {
            if self.last_files.iter().any(|f| path_matches(f, p))
                && !word.told.contains(p)
                && !word.due.contains(p)
            {
                word.due.push(p.clone());
                word.due_tree = self.version_tree.clone();
            }
        }
        if self.session_ended.is_some() && !word.todo {
            if word.from == CORE {
                return false;
            }
            word.finish(at);
        }
        let waits = !word.done();
        self.words.push(word);
        waits
    }

    /// Todos never said whose owner `mine` picks.
    pub fn unsaid_todos(&self, mine: impl Fn(Option<&str>) -> bool) -> Vec<usize> {
        let words = self.words.iter().enumerate();
        let unsaid = words.filter(|(_, w)| w.todo && w.said.is_none() && mine(w.owner.as_deref()));
        unsaid.map(|(i, _)| i).collect()
    }

    /// Take a word back. Returns whether there was one.
    pub fn withdraw(&mut self, from: &str, key: &str) -> bool {
        let before = self.words.len();
        self.words.retain(|w| !(w.from == from && w.key == key));
        self.words.len() != before
    }

    /// Forget what is done, except what is kept.
    pub fn tidy(&mut self) {
        self.words.retain(|w| w.keep || !w.done());
    }

    /// A subagent seen: remember its superior when the host tells it.
    pub fn learn(&mut self, event: &HookEvent) {
        let Some(sub) = &event.subagent else {
            return;
        };
        let Some(id) = &sub.id else {
            return;
        };
        let parent = match (&sub.parent, sub.parent_is_root) {
            (_, true) => MAIN.to_string(),
            (Some(parent), false) if parent != id => parent.clone(),
            _ => return,
        };
        self.agents.insert(id.clone(), parent);
    }

    /// Record that the current session read or wrote `files` while `HEAD` was
    /// `head`, so later catch-ups know which files were already in context.
    pub fn note_seen(&mut self, head: &str, files: &[String]) {
        if head.is_empty() {
            return;
        }
        for file in files {
            if !self.seen.contains_key(file) && self.seen.len() >= MAX_WRITERS {
                let victim = self
                    .seen
                    .keys()
                    .find(|k| !self.batch.contains(k) && !files.contains(k))
                    .or_else(|| self.seen.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    self.seen.remove(&victim);
                }
            }
            self.seen.insert(file.clone(), head.to_string());
        }
    }

    /// `agent` changed `files`.
    pub fn wrote(&mut self, agent: &str, files: &[String]) {
        for file in files {
            if !self.writers.contains_key(file) && self.writers.len() >= MAX_WRITERS {
                let victim = self
                    .writers
                    .keys()
                    .find(|k| !self.batch.contains(k) && !files.contains(k))
                    .or_else(|| self.writers.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    self.writers.remove(&victim);
                }
            }
            self.writers.insert(file.clone(), agent.to_string());
        }
    }

    /// Whose a word on `paths` is: whoever changed them (exact file or any
    /// file under a directory prefix); several agents: the nearest one above
    /// all of them; nobody: not decided yet.
    pub fn owner_of(&self, paths: &[String]) -> Option<String> {
        let mut owners: Vec<&String> = Vec::new();
        for p in paths {
            if let Some(w) = self.writers.get(p) {
                owners.push(w);
            }
            let prefix = format!("{p}/");
            for (k, w) in self.writers.range(prefix.clone()..) {
                if !k.starts_with(&prefix) {
                    break;
                }
                owners.push(w);
            }
        }
        owners.sort();
        owners.dedup();
        let first = owners.first()?;
        let common = self
            .chain(first)
            .into_iter()
            .find(|a| owners.iter().all(|o| self.chain(o).contains(a)));
        Some(common.unwrap_or_else(|| MAIN.into()))
    }

    /// An agent and those above it, nearest first, ending with the main
    /// agent. Above a subagent whose superior is unknown, only the main
    /// agent is known.
    pub fn chain(&self, agent: &str) -> Vec<String> {
        let mut out = vec![agent.to_string()];
        let mut at = agent;
        while at != MAIN && out.len() <= 32 {
            at = self.agents.get(at).map_or(MAIN, String::as_str);
            if out.iter().any(|a| a == at) {
                break;
            }
            out.push(at.to_string());
        }
        if !out.iter().any(|a| a == MAIN) {
            out.push(MAIN.into());
        }
        out
    }

    /// `agent` is told words owned by `owner`: its own, those of agents
    /// below it, and words nobody owns yet.
    pub fn hears(&self, agent: &str, owner: Option<&str>) -> bool {
        match owner {
            None => true,
            Some(owner) => owner == agent || self.chain(owner).iter().any(|a| a == agent),
        }
    }

    /// A subagent is over. Its todos go to `heir` (its superior), its notes
    /// are dropped, the files it changed count as the heir's.
    pub fn end_agent(&mut self, agent: &str, heir: &str) {
        let at = now();
        self.words.retain_mut(|w| {
            if w.owner.as_deref() != Some(agent) {
                return true;
            }
            if w.todo {
                w.owner = Some(heir.to_string());
                return true;
            }
            drop_note(w, at)
        });
        for writer in self.writers.values_mut() {
            if writer == agent {
                *writer = heir.to_string();
            }
        }
        self.agents.remove(agent);
        for parent in self.agents.values_mut() {
            if parent == agent {
                *parent = heir.to_string();
            }
        }
    }

    /// Every subagent is over: all of them hand over to the main agent.
    pub fn end_subagents(&mut self) {
        let mut subs: Vec<String> = self
            .words
            .iter()
            .filter_map(|w| w.owner.clone())
            .chain(self.writers.values().cloned())
            .chain(self.agents.keys().cloned())
            .filter(|a| a != MAIN)
            .collect();
        subs.sort();
        subs.dedup();
        for sub in subs {
            self.end_agent(&sub, MAIN);
        }
    }

    /// The session is over: notes are dropped, nobody will read them; todos
    /// stay for the next session, as the main agent's.
    pub fn close_session(&mut self) {
        self.idle = None;
        self.end_subagents();
        let at = now();
        self.words.retain_mut(|w| w.todo || drop_note(w, at));
        self.clear_due();
        self.last_files.clear();
        self.seen.clear();
    }

    /// Clear any leftover `due` / `due_tree` marks across all words (used when
    /// a turn or session finishes so old turn-step triggers do not leak).
    pub fn clear_due(&mut self) {
        for w in &mut self.words {
            w.due.clear();
            w.due_tree = None;
        }
    }

    /// A new session: on hosts without `SessionEnd` (e.g. agy), first close
    /// the unclosed prior session so its notes and subagents do not leak into
    /// the new one. What was half said in the last one counts as not said; it
    /// is said again by the same rules.
    pub fn new_session(&mut self, had_session: bool) {
        if had_session && self.session_ended.is_none() {
            self.close_session();
        }
        for w in self.words.iter_mut().filter(|w| w.todo && !w.done()) {
            w.said = None;
            w.told.clear();
        }
        self.clear_due();
        self.withdraw(CORE, super::caught_up::CAUGHT_UP);
        self.last_files.clear();
        self.seen.clear();
    }
}

/// Drop a note: the core's is forgotten; another plugin's is kept as said,
/// so `tell` answers `waiting: false` and the same words are not said again
/// until `--clear`. Returns whether it stays.
fn drop_note(word: &mut Word, at: u64) -> bool {
    if word.from == TELL {
        word.finish(at);
        true
    } else {
        false
    }
}

fn keep_in(list: &[String], paths: &[String]) -> Vec<String> {
    list.iter().filter(|p| paths.contains(p)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> DirState {
        let mut s = DirState::fresh("/w");
        s.agents.insert("a".into(), MAIN.into());
        s.agents.insert("b".into(), "a".into());
        s.agents.insert("c".into(), "a".into());
        s
    }

    #[test]
    fn owners_and_who_hears() {
        let mut s = state();
        s.wrote("b", &["x".into()]);
        s.wrote("c", &["y".into()]);
        assert_eq!(s.owner_of(&["x".into()]).as_deref(), Some("b"));
        assert_eq!(s.owner_of(&["x".into(), "y".into()]).as_deref(), Some("a"));
        assert_eq!(s.owner_of(&["z".into()]), None);
        assert!(s.hears("b", Some("b")));
        assert!(s.hears("a", Some("b")));
        assert!(s.hears(MAIN, Some("b")));
        assert!(!s.hears("c", Some("b")));
        assert!(!s.hears("b", Some(MAIN)));
        // Superior unknown: only the main agent is above it.
        assert_eq!(s.chain("u"), vec!["u".to_string(), MAIN.to_string()]);
    }

    #[test]
    fn a_subagent_ending_hands_todos_up_and_drops_notes() {
        let mut s = state();
        s.wrote("b", &["x".into()]);
        s.put(
            Word::new(CORE, "t", true, vec!["x".into()], "do".into()),
            false,
        );
        s.put(
            Word::new(CORE, "n", false, vec!["x".into()], "see".into()),
            false,
        );
        s.put(
            Word::new(TELL, "m", false, vec!["x".into()], "see".into()),
            false,
        );
        s.end_agent("b", "a");
        assert_eq!(s.word(CORE, "t").unwrap().owner.as_deref(), Some("a"));
        assert!(s.word(CORE, "n").is_none());
        assert!(s.word(TELL, "m").unwrap().done());
        assert_eq!(s.writers["x"], "a");
    }
}
