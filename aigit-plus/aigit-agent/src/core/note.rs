//! Notes for the agent: one record for what the core has to say and for
//! what other plugins pass on with `aigit agent tell`, and one set of rules
//! for whose they are and when they are done.
//!
//! A note hangs on files (`paths`) and belongs to the agent that changed
//! them (`owner`). It is delivered when that agent, or one above it, changes
//! one of the files (`deliver.rs`); a note to act on (`todo`) that was never
//! delivered is handed over when its owner's turn is over (`turn.rs`). A note
//! with no files can only be a todo (`tell` refuses plain notes without files).

use super::run::now;
use super::state::DirState;
use super::texts;
use crate::contract::HookEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Whether concrete file `file` matches a word's target path `target`:
/// either the exact file or a file beneath directory prefix `target`.
pub fn path_matches(file: &str, target: &str) -> bool {
    aigit_plugin_kit::util::path_matches(file, target)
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

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

/// One changed stretch in a file (1-based line coordinates in the post-catch-up
/// file), stored on `PerFile` so partial reads can clear only covered hunks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileHunk {
    pub start: usize,
    pub len: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub removed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
}

/// Per-file template rendering for words like `caught-up` and `peer:*`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerFile {
    /// Template containing `{files}` rendered for just the files touched.
    pub template: String,
    /// Where in each file what the word is about is (`第 3 行、第 10–12 行`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub spots: BTreeMap<String, String>,
    /// Structured hunks behind `spots` (when known), so partial reads exclude
    /// only the hunks covered by the lines read.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hunks: BTreeMap<String, Vec<FileHunk>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    /// What it is about; with `from`, a newer note replaces the older one.
    pub key: String,
    /// `aigit-agent` (the core's own) or `tell` (another plugin's).
    pub from: String,
    /// Something to act on, rather than a plain note to read.
    pub todo: bool,
    /// The files it hangs on (relative to the workdir, deduplicated).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Whose it is: `None` while nobody has changed its files (the first
    /// agent that does claims it), `""` the main agent, else a subagent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub text: String,
    pub since: u64,
    /// Files it has been delivered at.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<String>,
    /// Files to take as changed at the next moment that can carry notes:
    /// changed one step before the note was hung, or changed at a moment
    /// the host could not carry notes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub due: Vec<String>,
    /// When it was first delivered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<u64>,
    /// Kept once done, until withdrawn: so the same note is not delivered
    /// again (`tell`), or not worked out again (another change's conflict).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Reading one of its files silently clears that file from this note
    /// without saying anything (e.g. `caught-up`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_clears: bool,
    /// Optional per-file template & spots rendering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_file: Option<PerFile>,
    /// Optional version/main/checking premise state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub premise: Option<Premise>,
    /// Short in-flight waking window (seconds since epoch) while `host.wake()`
    /// runs outside the directory lock, preventing duplicate delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waking_until: Option<u64>,
    /// Number of landing moments blocked by this conflict note (used to compute
    /// the `conflict` alarm when `>= 3`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub blocked: u32,
}

/// Maximum finished `keep = true` notes retained per directory.
/// Unfinished notes are never evicted.
const MAX_KEPT_DONE: usize = 256;

impl Note {
    /// A note from `from` under `key`, not delivered yet.
    pub fn new(from: &str, key: &str, todo: bool, paths: Vec<String>, text: String) -> Note {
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
        Note {
            key: key.into(),
            from: from.into(),
            todo,
            paths: unique,
            text,
            keep: from == TELL,
            ..Note::default()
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

    /// Text to deliver when `paths` triggered this note: rendered from
    /// `per_file` for just those files if set, otherwise the whole `text`.
    pub fn text_for(&self, paths: &[String]) -> String {
        match &self.per_file {
            Some(pf) if !paths.is_empty() => texts::fill_at(&pf.template, paths, &pf.spots),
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

    /// Check this core plain note's paths against `workdir` on disk, dropping
    /// any path that no longer exists. Returns `false` if every path is gone
    /// and the whole note should be removed. Todos, unattached notes, and
    /// external `tell` notes (which may intentionally reference deleted files,
    /// e.g. `aigit-test-gone`) are kept intact.
    pub fn prune_missing_paths(&mut self, workdir: &Path) -> bool {
        if self.from != CORE || self.todo || self.paths.is_empty() || !workdir.is_dir() {
            return true;
        }
        let before = self.paths.len();
        self.paths
            .retain(|p| std::fs::symlink_metadata(workdir.join(p)).is_ok());
        if self.paths.len() == before {
            return true;
        }
        if self.paths.is_empty() {
            return false;
        }
        self.told = keep_in(&self.told, &self.paths);
        self.due = keep_in(&self.due, &self.paths);
        if self.due.is_empty() {
            self.set_due_tree(None);
        }
        if let Some(pf) = self.per_file.as_mut() {
            let keep: Option<HashSet<&str>> =
                (self.paths.len() > 32).then(|| self.paths.iter().map(String::as_str).collect());
            let has = |p: &String| match &keep {
                Some(set) => set.contains(p.as_str()),
                None => self.paths.contains(p),
            };
            pf.spots.retain(|p, _| has(p));
            pf.hunks.retain(|p, _| has(p));
            let remaining: Vec<String> = self
                .paths
                .iter()
                .filter(|p| !self.told.contains(p))
                .cloned()
                .collect();
            if !remaining.is_empty() {
                self.text = texts::fill_at(&pf.template, &remaining, &pf.spots);
            }
        }
        true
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
    pub fn note(&self, from: &str, key: &str) -> Option<&Note> {
        self.find(from, key).map(|i| &self.inbox.notes[i])
    }

    /// Where the note from `from` under `key` is.
    pub fn find(&self, from: &str, key: &str) -> Option<usize> {
        self.inbox
            .notes
            .iter()
            .position(|w| w.from == from && w.key == key)
    }

    /// Hang a note, replacing the one under the same key. The same note
    /// on the same files changes nothing. `carry`: what has been delivered of the
    /// old one still counts for the files both have (the same thing, its
    /// files changed); otherwise the new note starts undelivered.
    ///
    /// A plain note hung while the session is closed is not kept: nobody would
    /// read it (the core's is dropped, another plugin's is kept as delivered).
    /// Returns whether the note waits to be delivered.
    pub fn put(&mut self, mut note: Note, carry: bool) -> bool {
        let at = now();
        let old = self.find(&note.from, &note.key);
        if let Some(i) = old {
            let o = &mut self.inbox.notes[i];
            let same_template = o.per_file.as_ref().map(|p| &p.template)
                == note.per_file.as_ref().map(|p| &p.template);
            if o.text == note.text
                && o.todo == note.todo
                && o.paths == note.paths
                && same_template
                && o.read_clears == note.read_clears
            {
                // The same note for another version or main: it still holds.
                let new_ver = note.version().map(str::to_string);
                let new_tree = note.version_tree().map(str::to_string);
                let new_main = note.main().map(str::to_string);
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
                return !self.inbox.notes[i].finished();
            }
        }
        let old = old.map(|i| self.inbox.notes.remove(i));
        note.since = at;
        if carry && let Some(o) = &old {
            note.since = o.since;
            note.told = keep_in(&o.told, &note.paths);
            note.due = keep_in(&o.due, &note.paths);
            if !note.due.is_empty() {
                note.set_due_tree(o.due_tree().map(str::to_string));
            }
            note.said = o.said;
            note.owner = o.owner.clone();
            note.blocked = o.blocked;
        }
        if note.owner.is_none() {
            note.owner = self.owner_of(&note.paths);
        }
        // Changed by the step just before by this note's owner (or any agent if
        // unowned): delivered at the next step.
        self.apply_last_files_due(&mut note);
        if self.session.ended.is_some() && !note.todo {
            if note.from == CORE {
                return false;
            }
            note.finish(at);
        }
        let waits = !note.finished();
        self.inbox.notes.push(note);
        if !waits {
            self.trim_kept_done();
        }
        waits
    }

    /// Queue any path of `note` that its owner changed on the immediately
    /// preceding step into `note.due` (shared by `put` and direct `caught_up` updates).
    pub(crate) fn apply_last_files_due(&self, note: &mut Note) {
        let last_files: Vec<&String> = match note.owner.as_deref() {
            Some(owner) => self
                .session
                .last_files
                .get(owner)
                .map(|v| v.iter().collect())
                .unwrap_or_default(),
            None => self.session.last_files.values().flatten().collect(),
        };
        let mut added_due = false;
        for p in &note.paths {
            if last_files.iter().any(|f| path_matches(f, p))
                && !note.told.contains(p)
                && !note.due.contains(p)
            {
                note.due.push(p.clone());
                added_due = true;
            }
        }
        if added_due && note.premise.is_some() {
            note.set_due_tree(self.repo.version_tree.clone());
        }
    }

    /// Queue an unattached one-shot core note for `agent` in `inbox.notes`,
    /// deduplicating identical unfinished notes already queued for that agent.
    /// Delivered on the current hook when the host can carry `Context`, or kept
    /// for `agent`'s next hook that can carry `Context` (and dropped at turn end).
    pub fn queue_unattached_note(&mut self, agent: &str, text: String) {
        let already = self.inbox.notes.iter().any(|w| {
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
        let mut w = Note::new(CORE, &key, false, Vec::new(), text);
        w.since = now();
        w.owner = Some(agent.to_string());
        self.inbox.notes.push(w);
    }

    /// Store or update a kept finished core note used solely to compute a
    /// dynamic alarm (never delivered as hook text and never listed in `held`).
    /// Updating an existing alarm note preserves its original `since`.
    pub fn put_alarm_note(&mut self, key: &str, text: String) {
        if let Some(i) = self.find(CORE, key) {
            let w = &mut self.inbox.notes[i];
            w.text = text;
            w.keep = true;
            w.finish(w.since);
            return;
        }
        let at = now();
        let mut w = Note::new(CORE, key, false, Vec::new(), text);
        w.since = at;
        w.keep = true;
        w.finish(at);
        self.inbox.notes.push(w);
    }

    /// Take a note back. Returns whether there was one.
    pub fn withdraw(&mut self, from: &str, key: &str) -> bool {
        let before = self.inbox.notes.len();
        self.inbox
            .notes
            .retain(|w| !(w.from == from && w.key == key));
        self.inbox.notes.len() != before
    }

    /// Drop missing workdir paths from plain notes; remove notes left empty.
    pub fn prune_missing_note_paths(&mut self) {
        let workdir = Path::new(&self.dir);
        if workdir.is_dir() {
            self.inbox
                .notes
                .retain_mut(|w| w.prune_missing_paths(workdir));
        }
    }

    /// Forget what is finished, except what is kept (bounded to `MAX_KEPT_DONE`).
    pub fn tidy(&mut self) {
        self.inbox.notes.retain(|w| w.keep || !w.finished());
        self.trim_kept_done();
    }

    /// Cap finished `keep = true` notes at `MAX_KEPT_DONE`, evicting the oldest
    /// `said.or(since)` entries first while never evicting unfinished notes or
    /// active alarm-backing notes.
    fn trim_kept_done(&mut self) {
        let mut done_kept: Vec<(usize, u64)> = self
            .inbox
            .notes
            .iter()
            .enumerate()
            .filter(|(_, w)| w.keep && w.finished() && !super::alarms::is_alarm_backing_note(w))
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
        self.inbox.notes.retain(|_| {
            let remove = drop_it.peek() == Some(&idx);
            if remove {
                drop_it.next();
            }
            idx += 1;
            !remove
        });
    }
}

/// Drop a note: the core's is forgotten; another plugin's is kept as delivered,
/// so `tell` answers `waiting: false` and the same note is not delivered again
/// until `--clear`. Returns whether it stays.
pub(super) fn drop_note(note: &mut Note, at: u64) -> bool {
    if note.from == TELL {
        note.finish(at);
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
    fn trim_kept_done_evicts_oldest_and_preserves_unfinished() {
        let mut s = DirState::fresh("/w");
        let mut todo = Note::new(TELL, "active-todo", true, vec!["a.rs".into()], "fix".into());
        todo.since = 1;
        s.inbox.notes.push(todo);
        for i in 0..(MAX_KEPT_DONE + 20) {
            let mut w = Note::new(
                TELL,
                &format!("k-{i}"),
                false,
                vec!["f.rs".into()],
                "n".into(),
            );
            w.since = (i as u64) + 10;
            w.finish((i as u64) + 10);
            s.inbox.notes.push(w);
        }
        s.tidy();
        assert_eq!(s.inbox.notes.len(), MAX_KEPT_DONE + 1);
        assert!(s.note(TELL, "active-todo").is_some());
        assert!(s.note(TELL, "k-0").is_none());
        assert!(s.note(TELL, "k-19").is_none());
        assert!(s.note(TELL, "k-20").is_some());
        assert!(s.note(TELL, &format!("k-{}", MAX_KEPT_DONE + 19)).is_some());
    }

    #[test]
    fn note_new_keep_in_and_done_handle_2000_paths_linearly() {
        let mut paths: Vec<String> = (0..2000).map(|i| format!("src/f{i:04}.rs")).collect();
        paths.push("src/f0000.rs".into());
        let mut w = Note::new(TELL, "big", false, paths, "msg".into());
        assert_eq!(w.paths.len(), 2000);
        assert!(!w.finished());
        w.finish(42);
        assert!(w.finished());
        let subset: Vec<String> = w.paths.iter().take(1000).cloned().collect();
        let kept = keep_in(&w.told, &subset);
        assert_eq!(kept.len(), 1000);
    }
}
