//! Notes for the agent: one record for what the core has to say and for
//! what other plugins pass on with `aigit agent tell`, and one set of rules
//! for who receives them and when they are done.
//!
//! A note can hang on files (`paths`) or name explicit recipients (`to`). A
//! path-bound note is delivered when its addressed actor reads or changes any
//! of those files (`delivery/hook.rs`); reading only clears notes marked
//! `read_clears` silently (`caught-up`). A note to act on (`todo`) can also be
//! handed over at the recipient's turn boundary (`turn.rs`).
//! A note with no files can only be a todo (`tell` refuses plain notes without files).

use super::receipt::Pending;
use crate::contract::HookEvent;
use crate::core::alarms;
use crate::core::peer::PeerMeta;
use crate::core::reverted;
use crate::core::run::now;
use crate::core::state::DirState;
use crate::core::texts;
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
/// The shared identity used when a host does not provide a separate actor id.
pub const MAIN: &str = "";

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

/// Main's modification to one file as it came into the directory: the file's
/// blobs before and after, and the stretch of main that brought it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Arrived {
    pub old: String,
    pub new: String,
    pub base: String,
    pub main: String,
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
    /// The git objects behind them, to tell what a whole-file write dropped.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub arrived: BTreeMap<String, Arrived>,
}

/// Who receives a note. This is a routing choice, not an ownership or
/// hierarchy relation. `Shared` lets the actor that touches an attached
/// path receive the note. `Ids` keeps the exact addresses supplied by the
/// sender, including addresses that are currently offline or ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RecipientSpec {
    Shared,
    Ids { ids: Vec<String> },
}

impl RecipientSpec {
    pub fn one(id: &str) -> Self {
        Self::ids([id])
    }
    pub fn ids<I, S>(ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut unique = Vec::new();
        for id in ids.into_iter().map(Into::into) {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        Self::Ids { ids: unique }
    }

    pub fn matches(&self, agent: &str) -> bool {
        match self {
            Self::Shared => true,
            Self::Ids { ids } => ids.iter().any(|id| id == agent),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// What it is about; with `from`, a newer note replaces the older one.
    pub key: String,
    /// `aigit-agent` (the core's own) or `tell` (another plugin's).
    pub from: String,
    /// Something to act on, rather than a plain note to read.
    pub todo: bool,
    /// Also offer this addressed todo at the next tool completion.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub next_tool: bool,
    /// The files it hangs on (relative to the workdir, deduplicated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// A session-scoped annotation materialized for a particular reader.
    /// The source stays in the sidecar, the inbox owns delivery and read state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    /// Explicit recipients or the actor that accesses an attached path.
    /// This never changes because a file was edited and is never inferred
    /// from a file writer.
    pub to: RecipientSpec,
    /// Disambiguate equal addresses on different hosts or under different parents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u64>,
    pub text: String,
    pub since: u64,
    /// Files it has been delivered at. Kept for path rendering and the
    /// `Shared` route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<String>,
    /// One marker per reader of this message. Only replacing the message
    /// resets the readers. A newer premise invalidates outstanding receipts only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub read_by: BTreeMap<String, u64>,
    /// Paths awaiting confirmation of a version or a host write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub due: Vec<String>,
    /// Readers who touched a file but were not told yet: nothing could carry
    /// the words, another reply was in flight, or the reply was never written.
    /// They hear it at the next moment that can carry it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub before_model: std::collections::BTreeSet<String>,
    /// When it was first delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<u64>,
    /// Kept once done, until withdrawn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Reading a file silently clears it (e.g. `caught-up`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_clears: bool,
    /// Delivered at most once across all attached `paths`. Never keeps a turn
    /// going: unsaid, it comes at the start of the next one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub once: bool,
    /// Optional per-file template & spots rendering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_file: Option<PerFile>,
    /// Optional version/main/checking premise state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premise: Option<Premise>,
    /// Short in-flight waking window (seconds since epoch) while `host.wake()`
    /// runs outside the directory lock, preventing duplicate delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waking_until: Option<u64>,
    /// No confirmation of a reverse call: deliver in context, don't wake again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wake_unconfirmed: bool,
    /// Replies carrying it that are not confirmed written yet
    /// (`delivery/receipt.rs`). Tools run side by side, so a plain note can be
    /// in several replies at once, for other readers or other files.
    #[serde(default, rename = "receipts", skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<Pending>,
    /// `TurnEnd` could not deliver it; deliver on next turn start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub due_next_turn: bool,
    /// Structured peer metadata for `peer:*` conflict notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<PeerMeta>,
    /// True when this `land-failed:*` note came from a main-conflict rejection
    /// (`reason == "conflict"`), so it stays suppressed while `main-conflict` is active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conflict_rejection: bool,
}

/// Maximum finished `keep = true` notes retained per directory.
/// Unfinished notes are never evicted.
const MAX_KEPT_DONE: usize = 256;

impl Note {
    /// A note from `from` under `key`, not delivered yet.
    pub fn new(
        to: RecipientSpec,
        from: &str,
        key: &str,
        todo: bool,
        paths: Vec<String>,
        text: String,
    ) -> Note {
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
            slot: None,
            to,
            key: key.into(),
            from: from.into(),
            todo,
            next_tool: false,
            paths: unique,
            text,
            keep: from == TELL,
            before_model: Default::default(),
            since: 0,
            access: None,
            told: vec![],
            read_by: BTreeMap::new(),
            due: vec![],
            said: None,
            read_clears: false,
            once: false,
            per_file: None,
            premise: None,
            waking_until: None,
            wake_unconfirmed: false,
            pending: vec![],
            due_next_turn: false,
            peer: None,
            conflict_rejection: false,
        }
    }

    pub fn to_ids<I, S>(&mut self, ids: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.to = RecipientSpec::ids(ids);
    }

    /// Add readers; those who already read it stay done.
    pub(in crate::core) fn also_to(&mut self, more: &RecipientSpec) {
        let (RecipientSpec::Ids { ids }, RecipientSpec::Ids { ids: more }) = (&mut self.to, more)
        else {
            return;
        };
        let before = ids.len();
        for id in more {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        if ids.len() > before {
            self.slot = None;
        }
    }

    pub fn for_root(&self, slot: u64) -> bool {
        self.slot.is_none_or(|s| s == slot)
    }

    pub fn has_explicit_recipients(&self) -> bool {
        matches!(&self.to, RecipientSpec::Ids { ids } if !ids.is_empty())
    }

    /// Resolve the concrete recipient address stored on this note for `actor`.
    /// Core internal reminders addressed to `MAIN` (`""`) match only the
    /// session itself (`is_session_self`), never a subagent with its own id,
    /// and never make `""` a wildcard for `tell` notes.
    pub fn matched_recipient<'a>(&self, actor: &'a str, is_session_self: bool) -> Option<&'a str> {
        match &self.to {
            RecipientSpec::Shared => Some(actor),
            RecipientSpec::Ids { ids } => {
                if ids.iter().any(|id| id == actor) {
                    return Some(actor);
                }
                if is_session_self && self.from == CORE && ids.iter().any(String::is_empty) {
                    return Some(MAIN);
                }
                None
            }
        }
    }

    /// Return the matched recipient address when `actor` has not yet read this
    /// revision.
    pub fn recipient_if_unread<'a>(
        &self,
        actor: &'a str,
        is_session_self: bool,
    ) -> Option<&'a str> {
        self.matched_recipient(actor, is_session_self)
            .filter(|key| !self.was_read_by(key))
    }

    /// Whether `actor` matches this note and has not yet read this revision.
    pub fn hears_actor(&self, actor: &str, is_session_self: bool) -> bool {
        self.recipient_if_unread(actor, is_session_self).is_some()
    }

    pub fn was_read_by(&self, agent: &str) -> bool {
        self.read_by.contains_key(agent)
    }

    pub(super) fn mark_read_by(&mut self, agent: &str, at: u64) {
        self.read_by.entry(agent.to_owned()).or_insert(at);
    }

    pub(super) fn all_explicit_recipients_read(&self) -> bool {
        match &self.to {
            RecipientSpec::Shared => false,
            RecipientSpec::Ids { ids } if ids.is_empty() => true,
            RecipientSpec::Ids { ids } => ids.iter().all(|id| self.was_read_by(id)),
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

    /// Discard this turn's triggers without settling a receipt or a future turn.
    pub(in crate::core) fn clear_turn_triggers(&mut self) {
        self.before_model.clear();
        self.due.clear();
        self.set_due_tree(None);
    }

    pub(super) fn clear_unused_due_tree(&mut self) {
        if self.due.is_empty() {
            self.set_due_tree(None);
        }
    }

    pub(in crate::core) fn refresh_unread_text(&mut self) {
        let Some(pf) = &self.per_file else { return };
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

    pub fn is_waking(&self, at: u64) -> bool {
        self.waking_until.is_some_and(|until| at < until)
    }

    /// Unattached one-shot core plain note (e.g. main-checkout write warning).
    pub(in crate::core) fn is_unattached_core_note(&self) -> bool {
        self.from == CORE && !self.todo && self.paths.is_empty()
    }

    /// Text to deliver when `paths` triggered this note: rendered from
    /// `per_file` for just those files if set; otherwise `text` (appending the
    /// full file group for multi-file plain `tell` notes without truncation).
    pub fn text_for(&self, paths: &[String]) -> String {
        match &self.per_file {
            Some(pf) if !paths.is_empty() => texts::fill_at(&pf.template, paths, &pf.spots),
            _ if self.from == TELL && !self.todo && paths.len() > 1 => {
                format!("{}（涉及文件：{}）", self.text, texts::all_files(paths))
            }
            _ => self.text.clone(),
        }
    }

    pub(super) fn settles_per_file(&self) -> bool {
        self.peer.is_some() || self.read_clears
    }

    /// Whether its reader must hear it by the turn boundary even without
    /// touching a file again. What only matters for a file in use (sources,
    /// `caught-up`, `peer:*`) waits for that file, and so does a reverted
    /// landing left over from an ended session.
    pub(super) fn is_due_at_turn_boundary(&self) -> bool {
        self.todo
            || (self.has_explicit_recipients()
                && self.access.is_none()
                && !self.settles_per_file()
                && !reverted::is_note(self))
    }

    pub(in crate::core) fn is_unfinished_todo(&self) -> bool {
        self.todo && !self.finished()
    }

    /// An attached note finishes once its accessor has read it (`peer` and
    /// `read_clears` settle per file). An explicitly addressed note finishes
    /// once every named recipient has read this revision.
    pub fn finished(&self) -> bool {
        if self.settles_per_file() {
            return self.paths.iter().all(|path| self.told.contains(path));
        }
        match &self.to {
            RecipientSpec::Ids { ids } if !ids.is_empty() => self.all_explicit_recipients_read(),
            RecipientSpec::Shared => self.once && self.said.is_some() && reverted::is_note(self),
            _ => self.said.is_some(),
        }
    }

    /// Said as a whole (at the end of a turn), or taken as said (dropped).
    pub fn finish(&mut self, at: u64) {
        if let RecipientSpec::Ids { ids } = &self.to {
            for id in ids {
                self.read_by.entry(id.clone()).or_insert(at);
            }
        }
        self.told = self.paths.clone();
        self.clear_turn_triggers();
        self.due_next_turn = false;
        self.reset_delivery();
        self.said.get_or_insert(at);
    }

    /// Whether missing workdir paths should be pruned from this note:
    /// only non-todo, non-reverted core notes (e.g. `caught-up`, `peer:*`).
    /// Reverted landings legitimately delete newly added files, so reverted
    /// notices stay attached to those paths until touched or recreated.
    pub fn prunes_missing_paths(&self) -> bool {
        self.from == CORE && !self.todo && self.access.is_none() && !reverted::is_note(self)
    }

    /// Drop missing workdir paths from a core plain note; returns `false` if
    /// all paths are gone. Keeps todos, reverted notices, unattached notes,
    /// and external `tell` notes (which may reference deleted files, e.g. `aigit-test-gone`).
    pub fn prune_missing_paths(&mut self, workdir: &Path, session_gen: u64, at: u64) -> bool {
        if !self.prunes_missing_paths() || self.paths.is_empty() || !workdir.is_dir() {
            return true;
        }
        // Pruning changes the fingerprint checked at settlement. Only a live
        // delivery can still claim the old paths.
        if self.in_flight(session_gen, at) {
            return true;
        }
        self.pending.clear();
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
        self.clear_unused_due_tree();
        if let Some(pf) = self.per_file.as_mut() {
            let keep: Option<HashSet<&str>> =
                (self.paths.len() > 32).then(|| self.paths.iter().map(String::as_str).collect());
            let has = |p: &String| match &keep {
                Some(set) => set.contains(p.as_str()),
                None => self.paths.contains(p),
            };
            pf.spots.retain(|p, _| has(p));
            pf.hunks.retain(|p, _| has(p));
            pf.arrived.retain(|p, _| has(p));
            self.refresh_unread_text();
        }
        true
    }
}

/// The actor behind a call. A child without its own id shares the current
/// session identity, represented by `MAIN`, so it can still receive notes and
/// participate in file access without creating a hierarchy entry.
pub fn agent_of(event: &HookEvent) -> String {
    match &event.subagent {
        None => MAIN.into(),
        Some(sub) => sub.id.clone().unwrap_or_else(|| MAIN.into()),
    }
}

/// The notification actor identity for a hook event: a subagent with its own
/// non-empty id uses that id; otherwise the current session id is used when
/// present, falling back to `MAIN` (`""`) for unnamed sessions.
pub fn recipient_of(event: &HookEvent) -> &str {
    event
        .subagent
        .as_ref()
        .and_then(|sub| sub.id.as_deref())
        .filter(|id| !id.is_empty())
        .or_else(|| event.session.as_deref().filter(|id| !id.is_empty()))
        .unwrap_or(MAIN)
}

/// Whether `event` represents the current session itself (no independent
/// subagent id).
pub fn is_session_self(event: &HookEvent) -> bool {
    event
        .subagent
        .as_ref()
        .and_then(|sub| sub.id.as_deref())
        .is_none_or(str::is_empty)
}

/// Whether `actor` stands for `event`'s own session (supports both live hook
/// calls resolved via `recipient_of` and unit tests passing `MAIN` directly).
pub fn is_session_self_for(event: &HookEvent, actor: &str) -> bool {
    is_session_self(event) && (actor == MAIN || event.session.as_deref() == Some(actor))
}

impl DirState {
    pub fn active_owner(&self) -> Option<&str> {
        self.session
            .id
            .as_deref()
            .filter(|_| self.session.ended.is_none())
    }

    pub fn writers_for(&self, paths: &[String]) -> Vec<String> {
        self.recipients_in(&self.session.writers, paths)
    }

    /// Whose command these files changed under.
    pub fn nearest_to(&self, paths: &[String]) -> Vec<String> {
        self.recipients_in(&self.session.during, paths)
    }

    fn recipients_in(&self, by_path: &BTreeMap<String, String>, paths: &[String]) -> Vec<String> {
        let mut ids = std::collections::BTreeSet::new();
        for path in paths {
            let under = by_path.range(path.clone()..);
            for (file, agent) in under.take_while(|(file, _)| file.starts_with(path)) {
                if path_matches(file, path)
                    && let Some(id) = self.session.recipient(agent)
                {
                    ids.insert(id.to_owned());
                }
            }
        }
        ids.into_iter().collect()
    }

    /// The one to tell about `paths`: who wrote them, else whose command they
    /// changed under, else the session this hook (landing, check) came from.
    pub fn responsible(&self, paths: &[String]) -> RecipientSpec {
        let mut ids = self.writers_for(paths);
        if ids.is_empty() {
            ids = self.nearest_to(paths);
        }
        if ids.is_empty() {
            ids.push(self.active_owner().unwrap_or(MAIN).to_owned());
        }
        ids.truncate(1);
        RecipientSpec::ids(ids)
    }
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
    /// An explicit address remains valid after session end. Only unaddressed
    /// plain notes are dropped or counted as delivered when the session is closed.
    /// Returns whether the note waits to be delivered.
    pub fn put(&mut self, note: Note, carry: bool) -> bool {
        self.put_with_change(note, carry).0
    }

    /// Returns (waiting, changed) so repeated tell operations can skip writes.
    pub fn put_with_change(&mut self, mut note: Note, carry: bool) -> (bool, bool) {
        if note.slot.is_none()
            && let RecipientSpec::Ids { ids } = &note.to
            && let [id] = ids.as_slice()
        {
            note.slot = self.session.recipient_slot(id, &note.paths);
        }
        let old = self.find(&note.from, &note.key);
        if let Some(i) = old
            && let Some(changed) = self.update_existing_premise(i, &note)
        {
            return (!self.inbox.notes[i].finished(), changed);
        }
        let old = old.map(|i| self.inbox.notes.remove(i));
        note.since = now();
        if let Some(o) = &old {
            if carry && note.to == o.to && note.slot == o.slot {
                note.since = o.since;
                note.told = keep_in(&o.told, &note.paths);
                note.said = o.said;
                if note.text == o.text
                    && note.todo == o.todo
                    && note.paths == o.paths
                    && note.once == o.once
                    && note.read_clears == o.read_clears
                    && note.per_file == o.per_file
                {
                    note.read_by = o.read_by.clone();
                }
            }
            super::select::inherit_replaced_triggers(&mut note, o);
        }
        // A note's recipient is supplied by its sender. The next read or write
        // only triggers delivery and never claims ownership of the note.
        let waits = !note.finished();
        self.inbox.notes.push(note);
        if !waits {
            self.trim_kept_done();
        }
        (waits, true)
    }

    fn update_existing_premise(&mut self, i: usize, note: &Note) -> Option<bool> {
        let o = &mut self.inbox.notes[i];
        let same_template =
            o.per_file.as_ref().map(|p| &p.template) == note.per_file.as_ref().map(|p| &p.template);
        if !(o.text == note.text
            && o.todo == note.todo
            && o.paths == note.paths
            && o.to == note.to
            && (o.slot.is_none() || o.slot == note.slot)
            && same_template
            && o.read_clears == note.read_clears
            && o.once == note.once
            && o.peer == note.peer)
        {
            return None;
        }
        // The same note for another version or main: it still holds.
        let moved = o.version() != note.version()
            || o.version_tree() != note.version_tree()
            || o.main() != note.main();
        if !moved && o.next_tool == note.next_tool && o.checking().is_none() {
            return Some(false);
        }
        o.next_tool = note.next_tool;
        if moved {
            let p = o.premise_mut();
            p.version = note.version().map(str::to_owned);
            p.version_tree = note.version_tree().map(str::to_owned);
            p.main = note.main().map(str::to_owned);
        }
        self.settle(i, moved);
        Some(true)
    }

    /// Queue an unattached one-shot core note for `agent` in `inbox.notes`,
    /// deduplicating identical unfinished notes already queued for that agent.
    /// Delivered on the current hook when the host can carry `Context`, or kept
    /// for `agent`'s next hook that can carry `Context` (and dropped at turn end).
    pub fn queue_unattached_note(&mut self, agent: &str, text: String) -> usize {
        if let Some(i) = self.inbox.notes.iter().position(|w| {
            w.is_unattached_core_note() && !w.finished() && w.to.matches(agent) && w.text == text
        }) {
            return i;
        }
        let mut idx = 0usize;
        let key = loop {
            let candidate = format!("note:{agent}:{idx}");
            if self.find(CORE, &candidate).is_none() {
                break candidate;
            }
            idx += 1;
        };
        let mut w = Note::new(
            RecipientSpec::ids([agent]),
            CORE,
            &key,
            false,
            Vec::new(),
            text,
        );
        w.since = now();

        self.inbox.notes.push(w);
        self.inbox.notes.len() - 1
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
        let mut w = Note::new(
            RecipientSpec::ids([MAIN]),
            CORE,
            key,
            false,
            Vec::new(),
            text,
        );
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
            let at = now();
            let session_gen = self.session.session_gen;
            self.inbox
                .notes
                .retain_mut(|w| w.prune_missing_paths(workdir, session_gen, at));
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
            .filter(|(_, w)| w.keep && w.finished() && !alarms::is_alarm_backing_note(w))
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
pub(in crate::core) fn drop_note(note: &mut Note, at: u64) -> bool {
    if note.from == TELL {
        note.finish(at);
        true
    } else {
        false
    }
}

pub(super) fn keep_in(list: &[String], paths: &[String]) -> Vec<String> {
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
#[path = "note_tests.rs"]
mod tests;
