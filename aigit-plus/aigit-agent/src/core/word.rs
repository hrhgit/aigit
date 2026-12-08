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
use std::collections::{BTreeMap, HashSet};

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

/// Premise tracking for words tied to a version (`tell --version`), main
/// commit (`tell --main`), or active teller re-check (`tell --checking`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Premise {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_tree: Option<String>,
    /// The tree of the version recorded at the step that last changed a file
    /// this word is due at (`DirState::behind_files`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_tree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    /// When the teller said it is checking the words again (`tell --checking`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checking: Option<u64>,
    /// When the words were first due while behind (`confirmWait` deadline).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_since: Option<u64>,
}

/// Per-file template rendering for words like `caught-up`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerFile {
    /// Template containing `{files}` rendered for just the files touched.
    pub template: String,
    /// Where in each file what the word is about is (`第 3 行、第 10–12 行`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub spots: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    /// What it is about; with `from`, a newer word replaces the older one.
    pub key: String,
    /// `aigit-agent` (the core's own) or `tell` (another plugin's).
    pub from: String,
    /// Something to act on, rather than a note to read.
    pub todo: bool,
    /// The files it hangs on (relative to the work directory, deduplicated).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Whose it is: `None` while nobody has changed its files (the first
    /// agent that does claims it), `""` the main agent, else a subagent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub text: String,
    pub since: u64,
    /// Files it has been said at.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<String>,
    /// Files to take as changed at the next moment that can carry words:
    /// changed one step before the word was hung, or changed at a moment
    /// the host could not carry words.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub due: Vec<String>,
    /// When it was first said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<u64>,
    /// Kept once done, until withdrawn: so the same words are not said
    /// again (`tell`), or not worked out again (another change's conflict).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Reading one of its files silently clears that file from this word
    /// without saying anything (e.g. `caught-up`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_clears: bool,
    /// Optional per-file template & spots rendering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_file: Option<PerFile>,
    /// Optional version/main/checking premise state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub premise: Option<Premise>,
    /// Short in-flight wake lease (seconds since epoch) while `host.wake()`
    /// runs outside the directory lock, preventing duplicate delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waking_until: Option<u64>,
}

impl Word {
    /// A word from `from` under `key`, not said yet.
    pub fn new(from: &str, key: &str, todo: bool, paths: Vec<String>, text: String) -> Word {
        let mut unique = Vec::with_capacity(paths.len());
        for p in paths {
            if !unique.contains(&p) {
                unique.push(p);
            }
        }
        Word {
            key: key.into(),
            from: from.into(),
            todo,
            paths: unique,
            text,
            keep: from == TELL,
            ..Word::default()
        }
    }

    pub fn premise_mut(&mut self) -> &mut Premise {
        self.premise.get_or_insert_with(Premise::default)
    }

    pub fn version(&self) -> Option<&str> {
        self.premise.as_ref()?.version.as_deref()
    }

    pub fn version_tree(&self) -> Option<&str> {
        self.premise.as_ref()?.version_tree.as_deref()
    }

    pub fn due_tree(&self) -> Option<&str> {
        self.premise.as_ref()?.due_tree.as_deref()
    }

    pub fn main(&self) -> Option<&str> {
        self.premise.as_ref()?.main.as_deref()
    }

    pub fn checking(&self) -> Option<u64> {
        self.premise.as_ref()?.checking
    }

    pub fn stale_since(&self) -> Option<u64> {
        self.premise.as_ref()?.stale_since
    }

    pub fn set_due_tree(&mut self, tree: Option<String>) {
        match (&mut self.premise, tree) {
            (Some(p), tree) => p.due_tree = tree,
            (None, Some(tree)) => {
                self.premise = Some(Premise {
                    due_tree: Some(tree),
                    ..Premise::default()
                });
            }
            (None, None) => {}
        }
    }

    pub fn is_waking(&self, at: u64) -> bool {
        self.waking_until.is_some_and(|until| at < until)
    }

    /// Text to say when `paths` triggered this word: rendered from
    /// `per_file` for just those files if set, otherwise the whole `text`.
    pub fn text_for(&self, paths: &[String]) -> String {
        match &self.per_file {
            Some(pf) if !paths.is_empty() => words::fill_at(&pf.template, paths, &pf.spots),
            _ => self.text.clone(),
        }
    }

    /// Nothing more to say: said at every file, or said once if it has none.
    pub fn done(&self) -> bool {
        if self.paths.is_empty() {
            return self.said.is_some();
        }
        if self.told.len() < self.paths.len() {
            return false;
        }
        if self.paths.len() <= 32 {
            self.paths.iter().all(|p| self.told.contains(p))
        } else {
            let told: HashSet<&str> = self.told.iter().map(String::as_str).collect();
            self.paths.iter().all(|p| told.contains(p.as_str()))
        }
    }

    /// Said as a whole (at the end of a turn), or taken as said (dropped).
    pub fn finish(&mut self, at: u64) {
        self.told = self.paths.clone();
        self.due.clear();
        self.set_due_tree(None);
        self.waking_until = None;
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
        self.find(from, key).map(|i| &self.inbox.words[i])
    }

    /// Where the word from `from` under `key` is.
    pub fn find(&self, from: &str, key: &str) -> Option<usize> {
        self.inbox
            .words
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
            let o = &mut self.inbox.words[i];
            let same_template = o.per_file.as_ref().map(|p| &p.template)
                == word.per_file.as_ref().map(|p| &p.template);
            if o.text == word.text
                && o.todo == word.todo
                && o.paths == word.paths
                && same_template
                && o.read_clears == word.read_clears
            {
                // The same words for another version or main: they still hold.
                let new_ver = word.version().map(str::to_string);
                let new_tree = word.version_tree().map(str::to_string);
                let new_main = word.main().map(str::to_string);
                let moved = o.version() != new_ver.as_deref() || o.main() != new_main.as_deref();
                if new_ver.is_some()
                    || new_tree.is_some()
                    || new_main.is_some()
                    || o.premise.is_some()
                {
                    let p = o.premise_mut();
                    p.version = new_ver;
                    p.version_tree = new_tree;
                    p.main = new_main;
                }
                self.settle(i, moved);
                return !self.inbox.words[i].done();
            }
        }
        let old = old.map(|i| self.inbox.words.remove(i));
        word.since = at;
        if carry && let Some(o) = &old {
            word.since = o.since;
            word.told = keep_in(&o.told, &word.paths);
            word.due = keep_in(&o.due, &word.paths);
            if !word.due.is_empty() {
                word.set_due_tree(o.due_tree().map(str::to_string));
            }
            word.said = o.said;
            word.owner = o.owner.clone();
        }
        if word.owner.is_none() {
            word.owner = self.owner_of(&word.paths);
        }
        // Changed by the step just before: said at the next one.
        let mut added_due = false;
        for p in &word.paths {
            if self.session.last_files.iter().any(|f| path_matches(f, p))
                && !word.told.contains(p)
                && !word.due.contains(p)
            {
                word.due.push(p.clone());
                added_due = true;
            }
        }
        if added_due && word.premise.is_some() {
            word.set_due_tree(self.repo.version_tree.clone());
        }
        if self.session.ended.is_some() && !word.todo {
            if word.from == CORE {
                return false;
            }
            word.finish(at);
        }
        let waits = !word.done();
        self.inbox.words.push(word);
        waits
    }

    /// Todos never said whose owner `mine` picks.
    pub fn unsaid_todos(&self, mine: impl Fn(Option<&str>) -> bool) -> Vec<usize> {
        let words = self.inbox.words.iter().enumerate();
        let unsaid = words.filter(|(_, w)| w.todo && w.said.is_none() && mine(w.owner.as_deref()));
        unsaid.map(|(i, _)| i).collect()
    }

    /// Take a word back. Returns whether there was one.
    pub fn withdraw(&mut self, from: &str, key: &str) -> bool {
        let before = self.inbox.words.len();
        self.inbox
            .words
            .retain(|w| !(w.from == from && w.key == key));
        self.inbox.words.len() != before
    }

    /// Forget what is done, except what is kept.
    pub fn tidy(&mut self) {
        self.inbox.words.retain(|w| w.keep || !w.done());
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
        self.session.agents.insert(id.clone(), parent);
    }

    /// Record that the current session read or wrote `files` while `HEAD` was
    /// `head`, so later catch-ups know which files were already in context.
    pub fn note_seen(&mut self, head: &str, files: &[String]) {
        if head.is_empty() {
            return;
        }
        for file in files {
            if !self.session.seen.contains_key(file) && self.session.seen.len() >= MAX_WRITERS {
                let victim = self
                    .session
                    .seen
                    .keys()
                    .find(|k| !self.landing.batch.contains(k) && !files.contains(k))
                    .or_else(|| self.session.seen.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    self.session.seen.remove(&victim);
                }
            }
            self.session.seen.insert(file.clone(), head.to_string());
        }
    }

    /// `agent` changed `files`.
    pub fn wrote(&mut self, agent: &str, files: &[String]) {
        for file in files {
            if !self.session.writers.contains_key(file) && self.session.writers.len() >= MAX_WRITERS
            {
                let victim = self
                    .session
                    .writers
                    .keys()
                    .find(|k| !self.landing.batch.contains(k) && !files.contains(k))
                    .or_else(|| self.session.writers.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    self.session.writers.remove(&victim);
                }
            }
            self.session.writers.insert(file.clone(), agent.to_string());
        }
    }

    /// Whose a word on `paths` is: whoever changed them (exact file or any
    /// file under a directory prefix); several agents: the nearest one above
    /// all of them; nobody: not decided yet.
    pub fn owner_of(&self, paths: &[String]) -> Option<String> {
        let mut owners: Vec<&String> = Vec::new();
        for p in paths {
            if let Some(w) = self.session.writers.get(p) {
                owners.push(w);
            }
            let prefix = format!("{p}/");
            for (k, w) in self.session.writers.range(prefix.clone()..) {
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
            at = self.session.agents.get(at).map_or(MAIN, String::as_str);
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
        self.inbox.words.retain_mut(|w| {
            if w.owner.as_deref() != Some(agent) {
                return true;
            }
            if w.todo {
                w.owner = Some(heir.to_string());
                return true;
            }
            drop_note(w, at)
        });
        for writer in self.session.writers.values_mut() {
            if writer == agent {
                *writer = heir.to_string();
            }
        }
        self.session.agents.remove(agent);
        for parent in self.session.agents.values_mut() {
            if parent == agent {
                *parent = heir.to_string();
            }
        }
    }

    /// Every subagent is over: all of them hand over to the main agent.
    pub fn end_subagents(&mut self) {
        let mut subs: Vec<String> = self
            .inbox
            .words
            .iter()
            .filter_map(|w| w.owner.clone())
            .chain(self.session.writers.values().cloned())
            .chain(self.session.agents.keys().cloned())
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
        let at = now();
        self.end_subagents();
        self.inbox.words.retain_mut(|w| w.todo || drop_note(w, at));
        self.clear_due();
        self.session.clear_on_end(at);
    }

    /// Clear any leftover `due` / `due_tree` marks across all words (used when
    /// a turn or session finishes so old turn-step triggers do not leak).
    pub fn clear_due(&mut self) {
        for w in &mut self.inbox.words {
            w.due.clear();
            w.set_due_tree(None);
        }
    }

    /// Switch to a new session: close any unclosed prior session so its notes,
    /// background lease, writers, and subagents never leak into the new one.
    /// Unfinished todos from the last session count as unsaid and are delivered
    /// again by the usual rules.
    pub fn switch_session(&mut self, new_id: String) {
        let had_session = self.session.id.is_some();
        if had_session && self.session.ended.is_none() {
            self.close_session();
        }
        self.session.reset_for(new_id);
        for w in self.inbox.words.iter_mut().filter(|w| w.todo && !w.done()) {
            w.said = None;
            w.told.clear();
            w.waking_until = None;
        }
        self.clear_due();
        self.withdraw(CORE, super::caught_up::CAUGHT_UP);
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
        s.session.agents.insert("a".into(), MAIN.into());
        s.session.agents.insert("b".into(), "a".into());
        s.session.agents.insert("c".into(), "a".into());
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
        assert_eq!(s.session.writers["x"], "a");
    }
}
