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
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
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
    /// Number of landing moments blocked by this conflict word (used to compute
    /// the `conflict` alarm when `>= 3`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub blocked: u32,
}

/// Maximum finished `keep = true` words retained per directory (M-10).
/// Unfinished words are never evicted.
const MAX_KEPT_DONE: usize = 256;

impl Word {
    /// A word from `from` under `key`, not said yet.
    pub fn new(from: &str, key: &str, todo: bool, paths: Vec<String>, text: String) -> Word {
        let mut unique = Vec::with_capacity(paths.len());
        if paths.len() <= 32 {
            for p in paths {
                if !unique.contains(&p) {
                    unique.push(p);
                }
            }
        } else {
            let mut seen = HashSet::with_capacity(paths.len());
            for p in paths {
                if seen.insert(p.clone()) {
                    unique.push(p);
                }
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

    /// Single completion rule:
    /// - Todo (`todo == true`): finished once delivered in full (`said.is_some()`).
    /// - Unattached note (`!todo && paths.is_empty()`): finished once delivered (`said.is_some()`).
    /// - Per-file note (`!todo && !paths.is_empty()`): finished once every file in `paths` is in `told`.
    pub fn finished(&self) -> bool {
        if self.todo || self.paths.is_empty() {
            return self.said.is_some();
        }
        if self.told.len() < self.paths.len() {
            return false;
        }
        // Fast O(P) zero-allocation check: `Word::finish` sets `told = paths.clone()`,
        // so finished `keep=true` words avoid building a `HashSet` on every hook.
        if self.told == self.paths {
            return true;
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
                return !self.inbox.words[i].finished();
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
            word.blocked = o.blocked;
        }
        if word.owner.is_none() {
            word.owner = self.owner_of(&word.paths);
        }
        // Changed by the step just before by this word's owner (or any agent if
        // unowned): said at the next step (M-19).
        self.apply_last_files_due(&mut word);
        if self.session.ended.is_some() && !word.todo {
            if word.from == CORE {
                return false;
            }
            word.finish(at);
        }
        let waits = !word.finished();
        self.inbox.words.push(word);
        if !waits {
            self.trim_kept_done();
        }
        waits
    }

    /// Queue any path of `word` that its owner changed on the immediately
    /// preceding step into `word.due` (shared by `put` and direct `caught_up` updates).
    pub(crate) fn apply_last_files_due(&self, word: &mut Word) {
        let last_files: Vec<&String> = match word.owner.as_deref() {
            Some(owner) => self
                .session
                .last_files
                .get(owner)
                .map(|v| v.iter().collect())
                .unwrap_or_default(),
            None => self.session.last_files.values().flatten().collect(),
        };
        let mut added_due = false;
        for p in &word.paths {
            if last_files.iter().any(|f| path_matches(f, p))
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
    }

    /// Queue an unattached one-shot core note for `agent` in `inbox.words`,
    /// deduplicating identical unfinished notes already queued for that agent.
    /// Delivered on the current hook when the host can carry `Context`, or kept
    /// for `agent`'s next hook that can carry `Context` (and dropped at turn end).
    pub fn queue_unattached_note(&mut self, agent: &str, text: String) {
        let already = self.inbox.words.iter().any(|w| {
            w.from == CORE
                && !w.todo
                && w.paths.is_empty()
                && !w.finished()
                && w.owner.as_deref() == Some(agent)
                && w.text == text
        });
        if already {
            return;
        }
        let mut idx = 0usize;
        let key = loop {
            let candidate = format!("note:{agent}:{idx}");
            if self.find(CORE, &candidate).is_none() {
                break candidate;
            }
            idx += 1;
        };
        let mut w = Word::new(CORE, &key, false, Vec::new(), text);
        w.since = now();
        w.owner = Some(agent.to_string());
        self.inbox.words.push(w);
    }

    /// Store or update a kept finished core word used solely to compute a
    /// dynamic alarm (never delivered as hook text and never listed in `held`).
    /// Updating an existing alarm word preserves its original `since`.
    pub fn put_alarm_word(&mut self, key: &str, text: String) {
        if let Some(i) = self.find(CORE, key) {
            let w = &mut self.inbox.words[i];
            w.text = text;
            w.keep = true;
            w.finish(w.since);
            return;
        }
        let at = now();
        let mut w = Word::new(CORE, key, false, Vec::new(), text);
        w.since = at;
        w.keep = true;
        w.finish(at);
        self.inbox.words.push(w);
    }

    /// Take a word back. Returns whether there was one.
    pub fn withdraw(&mut self, from: &str, key: &str) -> bool {
        let before = self.inbox.words.len();
        self.inbox
            .words
            .retain(|w| !(w.from == from && w.key == key));
        self.inbox.words.len() != before
    }

    /// Forget what is finished, except what is kept (bounded to `MAX_KEPT_DONE`).
    pub fn tidy(&mut self) {
        self.inbox.words.retain(|w| w.keep || !w.finished());
        self.trim_kept_done();
    }

    /// Cap finished `keep = true` words at `MAX_KEPT_DONE`, evicting the oldest
    /// `said.or(since)` entries first while never evicting unfinished words or
    /// active alarm-backing words.
    fn trim_kept_done(&mut self) {
        let mut done_kept: Vec<(usize, u64)> = self
            .inbox
            .words
            .iter()
            .enumerate()
            .filter(|(_, w)| w.keep && w.finished() && !super::alarms::is_alarm_backing_word(w))
            .map(|(i, w)| (i, w.said.unwrap_or(w.since)))
            .collect();
        if done_kept.len() <= MAX_KEPT_DONE {
            return;
        }
        let excess = done_kept.len() - MAX_KEPT_DONE;
        done_kept.sort_by_key(|&(i, ts)| (ts, i));
        let mut drop_idx: Vec<usize> = done_kept.into_iter().take(excess).map(|(i, _)| i).collect();
        drop_idx.sort_unstable();
        let mut drop_it = drop_idx.into_iter().peekable();
        let mut idx = 0usize;
        self.inbox.words.retain(|_| {
            let remove = drop_it.peek() == Some(&idx);
            if remove {
                drop_it.next();
            }
            idx += 1;
            !remove
        });
    }
}

/// Drop a note: the core's is forgotten; another plugin's is kept as said,
/// so `tell` answers `waiting: false` and the same words are not said again
/// until `--clear`. Returns whether it stays.
pub(super) fn drop_note(word: &mut Word, at: u64) -> bool {
    if word.from == TELL {
        word.finish(at);
        true
    } else {
        false
    }
}

fn keep_in(list: &[String], paths: &[String]) -> Vec<String> {
    if paths.len() <= 32 || list.len() <= 32 {
        return list.iter().filter(|p| paths.contains(p)).cloned().collect();
    }
    let set: HashSet<&str> = paths.iter().map(String::as_str).collect();
    list.iter()
        .filter(|p| set.contains(p.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m10_trim_kept_done_evicts_oldest_and_preserves_unfinished() {
        let mut s = DirState::fresh("/w");
        let mut todo = Word::new(TELL, "active-todo", true, vec!["a.rs".into()], "fix".into());
        todo.since = 1;
        s.inbox.words.push(todo);
        for i in 0..(MAX_KEPT_DONE + 20) {
            let mut w = Word::new(
                TELL,
                &format!("k-{i}"),
                false,
                vec!["f.rs".into()],
                "n".into(),
            );
            w.since = (i as u64) + 10;
            w.finish((i as u64) + 10);
            s.inbox.words.push(w);
        }
        s.tidy();
        assert_eq!(s.inbox.words.len(), MAX_KEPT_DONE + 1);
        assert!(s.word(TELL, "active-todo").is_some());
        assert!(s.word(TELL, "k-0").is_none());
        assert!(s.word(TELL, "k-19").is_none());
        assert!(s.word(TELL, "k-20").is_some());
        assert!(s.word(TELL, &format!("k-{}", MAX_KEPT_DONE + 19)).is_some());
    }

    #[test]
    fn m23_word_new_keep_in_and_done_handle_2000_paths_linearly() {
        let mut paths: Vec<String> = (0..2000).map(|i| format!("src/f{i:04}.rs")).collect();
        paths.push("src/f0000.rs".into());
        let mut w = Word::new(TELL, "big", false, paths, "msg".into());
        assert_eq!(w.paths.len(), 2000);
        assert!(!w.finished());
        w.finish(42);
        assert!(w.finished());
        let subset: Vec<String> = w.paths.iter().take(1000).cloned().collect();
        let kept = keep_in(&w.told, &subset);
        assert_eq!(kept.len(), 1000);
    }
}
