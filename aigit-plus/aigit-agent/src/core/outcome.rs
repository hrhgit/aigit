//! Stateless landing-outcome reconciliation shared by hook refresh, turn-end
//! wait, and `on-event`.
//!
//! Instead of mirroring kernel queue state in `DirState`, `settle(state, place, view)`
//! derives the exact words and alarms that should exist from the kernel's
//! [`LandingView`]: hanging entry-keyed `land-failed:<entry>` or `land-env:<entry>`
//! words on active `land` rejections and withdrawing stale words/alarms when
//! requests land, noop, cancel, get superseded, or the change switches/closes.

use super::note::{CORE, Note};
use super::place::Place;
use super::reverted;
use super::snapshot::{LandingView, QueueAlarm, QueueEntry, RevertedContent, Snapshot};
use super::state::DirState;
use super::texts;
use aigit_plugin_kit::git as kit_git;
use serde_json::Value;

/// Key prefix for actionable landing failure todos (`land-failed:<entry>`).
pub const LAND_FAILED_PREFIX: &str = "land-failed:";
/// Key prefix for non-blocking environment/hook-infra fault notes (`land-env:<entry>`).
pub const LAND_ENV_PREFIX: &str = "land-env:";
/// Prefix of keys for queue-alarm notes (`queue-alarm:<entry>`).
pub const QUEUE_ALARM_PREFIX: &str = "queue-alarm:";

pub fn land_failed_key(entry: i64) -> String {
    format!("{LAND_FAILED_PREFIX}{entry}")
}

pub fn land_env_key(entry: i64) -> String {
    format!("{LAND_ENV_PREFIX}{entry}")
}

pub fn queue_alarm_key(entry: i64) -> String {
    format!("{QUEUE_ALARM_PREFIX}{entry}")
}

pub fn is_land_failed_key(key: &str) -> bool {
    key.starts_with(LAND_FAILED_PREFIX)
}

pub fn is_land_env_key(key: &str) -> bool {
    key.starts_with(LAND_ENV_PREFIX)
}

pub fn is_landing_failure_key(key: &str) -> bool {
    is_land_failed_key(key) || is_land_env_key(key)
}

/// Where [`settle`] is called: only a boundary (clean commit tool call,
/// `TurnEnd`, or idle wake acting as delayed `TurnEnd`) hangs `land-failed:*`
/// or `land-env:*` words; mid-turn refreshes only withdraw stale entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleAt {
    MidTurn,
    Boundary,
}

/// Environment fault observed by [`settle`] on the current change's latest entry,
/// returned so turn-end wait can emit a single stderr notice per entry id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvFault {
    pub entry: i64,
    pub shown: String,
}

/// Result returned by [`settle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub env_fault: Option<EnvFault>,
}

/// Remove every `land-failed*` and `land-env*` note held for this directory.
pub fn withdraw_landing_notes(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_landing_failure_key(&w.key)));
}

/// Remove every `land-env*` note (used after turn-end prints the stderr notice).
pub fn withdraw_land_env_notes(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_land_env_key(&w.key)));
}

/// Remove every queue-alarm note held for this directory.
pub fn withdraw_queue_alarms(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && w.key.starts_with(QUEUE_ALARM_PREFIX)));
}

/// Clear all landing-failure notes.
pub fn clear_landing_failures(state: &mut DirState) {
    withdraw_landing_notes(state);
}

/// Active `land` rejection on `view`: the current open change's latest entry is
/// a `land` rejection for the change's CURRENT latest version (`view.version ==
/// Some(entry.version)`), and that version has not landed.
pub fn active_rejection(view: &LandingView) -> Option<&QueueEntry> {
    view.change.as_ref()?;
    let cur_version = view.version.as_deref().filter(|v| !v.is_empty())?;
    if view
        .last_landed
        .as_ref()
        .is_some_and(|ll| ll.version == cur_version)
    {
        return None;
    }
    let entry = view.last_entry.as_ref()?;
    if entry.kind != "land" || entry.state != "rejected" || entry.version != cur_version {
        return None;
    }
    Some(entry)
}

/// Active environment/hook-infra landing rejection on `view`: an active `land`
/// rejection with `detail.infra: true`.
pub fn active_env_fault(view: &LandingView) -> Option<&QueueEntry> {
    active_rejection(view).filter(|e| e.is_infra())
}

/// Whether `note` is a core landing-failure note (`land-failed:*`/`land-env:*`)
/// that is no longer active against the live kernel `view` (newer version
/// published, change landed/closed, or superseded by a newer entry).
pub fn is_stale_landing_note(note: &Note, view: Option<&LandingView>) -> bool {
    if note.from != CORE || !is_landing_failure_key(&note.key) {
        return false;
    }
    let Some(view) = view else {
        return false;
    };
    let Some(entry) = active_rejection(view) else {
        return true;
    };
    let expected = if entry.is_infra() {
        land_env_key(entry.entry)
    } else {
        land_failed_key(entry.entry)
    };
    note.key != expected
}

/// Reconcile landing failure words, `land_env` alarm, and `queue-alarm:*` notes
/// solely from the kernel's current [`LandingView`].
///
/// Idempotent: calling `settle` repeatedly with the same `view` produces the
/// exact same state without re-delivering already-delivered entry-keyed words.
pub fn settle(state: &mut DirState, place: &Place, view: &LandingView, at: SettleAt) -> Settled {
    reverted::reconcile(state, view, at);
    settle_rejection(state, view, at, |entry| failure_files(place, entry))
}

/// Precompute rejection failure files outside a directory lock so
/// [`settle_precomputed`] performs zero `git` calls while holding the lock.
pub fn prefetch_failure_files(place: &Place, view: &LandingView) -> Option<Vec<String>> {
    let entry = active_rejection(view)?;
    let paths = entry.detail_paths();
    if !paths.is_empty() {
        return Some(paths);
    }
    Some(version_files_at(place, &entry.version))
}

/// Pure in-memory variant of [`settle`] using files precomputed outside the
/// directory lock via [`prefetch_failure_files`].
pub fn settle_precomputed(
    state: &mut DirState,
    view: &LandingView,
    prefetched: Option<&[String]>,
    at: SettleAt,
) -> Settled {
    reverted::reconcile(state, view, at);
    settle_rejection(state, view, at, |entry| {
        let paths = entry.detail_paths();
        if !paths.is_empty() {
            paths
        } else {
            prefetched.unwrap_or(&[]).to_vec()
        }
    })
}

fn settle_rejection(
    state: &mut DirState,
    view: &LandingView,
    at: SettleAt,
    resolve_files: impl FnOnce(&QueueEntry) -> Vec<String>,
) -> Settled {
    if view.main.is_some() {
        state.repo.main = view.main.clone();
    }
    // Switch/close change BEFORE applying the new change's landing view so
    // `close_change()` never wipes out the new change's rejection.
    if view.change != state.repo.change {
        if state.repo.change.is_some() {
            state.close_change();
        }
        state.repo.change = view.change.clone();
    }
    let active_entry = view
        .last_entry
        .as_ref()
        .filter(|e| e.kind == "land" && e.is_active())
        .map(|e| e.entry);
    withdraw_stale_queue_alarms(state, active_entry);

    if view.change.is_none() {
        clear_landing_failures(state);
        return Settled::default();
    }
    if state.landing.has_failed_checks()
        && let Some(ll) = view.last_landed.as_ref()
        && state.landing.check_failed_landed.as_deref() != Some(ll.version.as_str())
    {
        state.clear_check_failed();
    }
    let current_already_landed = view
        .version
        .as_deref()
        .is_some_and(|v| view.last_landed.as_ref().is_some_and(|ll| ll.version == v));
    if current_already_landed {
        if state.landing.checked_version.as_deref() == view.version.as_deref() {
            state.landing.checked_version = None;
        }
        clear_landing_failures(state);
        return Settled::default();
    }

    let Some(entry) = view.last_entry.as_ref() else {
        clear_landing_failures(state);
        return Settled::default();
    };
    if entry.kind == "land"
        && matches!(entry.state.as_str(), "landed" | "noop")
        && state.landing.checked_version.as_deref() == Some(entry.version.as_str())
    {
        state.landing.checked_version = None;
    }
    let Some(entry) = active_rejection(view) else {
        clear_landing_failures(state);
        return Settled::default();
    };
    if at == SettleAt::MidTurn {
        let key = if entry.is_infra() {
            land_env_key(entry.entry)
        } else {
            land_failed_key(entry.entry)
        };
        retain_only_landing_key(state, &key);
        return Settled::default();
    }

    let shown = why_entry(entry);
    if entry.is_infra() {
        apply_env_fault(state, entry, shown, resolve_files)
    } else {
        let same_ver_reverted = !entry.version.is_empty()
            && view.reverted.iter().any(|r| {
                r.crossed && r.content != RevertedContent::Removed && r.version == entry.version
            });
        if same_ver_reverted {
            clear_landing_failures(state);
            return Settled::default();
        }
        apply_land_failed(state, view, entry, &shown, resolve_files);
        Settled::default()
    }
}

fn apply_env_fault(
    state: &mut DirState,
    entry: &QueueEntry,
    shown: String,
    resolve_files: impl FnOnce(&QueueEntry) -> Vec<String>,
) -> Settled {
    let key = land_env_key(entry.entry);
    retain_only_landing_key(state, &key);
    if state.landing.reported_env_entry == Some(entry.entry) {
        state.withdraw(CORE, &key);
    } else if state.note(CORE, &key).is_none() {
        let files = resolve_files(entry);
        if !files.is_empty() {
            let mut note = Note::new(CORE, &key, false, files, texts::land_env_note(&shown));
            note.keep = true;
            state.put(note, false);
        }
    }
    Settled {
        env_fault: Some(EnvFault {
            entry: entry.entry,
            shown,
        }),
    }
}

fn apply_land_failed(
    state: &mut DirState,
    view: &LandingView,
    entry: &QueueEntry,
    shown: &str,
    resolve_files: impl FnOnce(&QueueEntry) -> Vec<String>,
) {
    let key = land_failed_key(entry.entry);
    retain_only_landing_key(state, &key);
    if state.note(CORE, &key).is_none() {
        let files = resolve_files(entry);
        let overlaps_active_reverted = reverted::has_unchanged(&view.reverted)
            && state.inbox.notes.iter().any(|w| {
                w.from == CORE
                    && reverted::is_reverted_key(&w.key)
                    && !w.finished()
                    && w.paths.iter().any(|p| files.contains(p))
            });
        if overlaps_active_reverted {
            return;
        }
        let text = format!("{}\n{}", texts::not_landed(""), texts::quoted(shown));
        let mut note = Note::new(CORE, &key, true, files, text);
        note.keep = true;
        state.put(note, false);
    }
}

fn retain_only_landing_key(state: &mut DirState, keep_key: &str) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_landing_failure_key(&w.key) && w.key != keep_key));
}

fn withdraw_stale_queue_alarms(state: &mut DirState, active_entry: Option<i64>) {
    let keep = active_entry.map(queue_alarm_key);
    state.inbox.notes.retain(|w| {
        !(w.from == CORE
            && w.key.starts_with(QUEUE_ALARM_PREFIX)
            && keep.as_deref() != Some(w.key.as_str()))
    });
}

/// Precompute version files for matching `queue_alarms` outside the directory lock.
pub fn prefetch_queue_alarm_files(place: &Place, snap: &Snapshot) -> Vec<(i64, Vec<String>)> {
    if !snap.has_queue_alarms {
        return Vec::new();
    }
    let Some(change) = snap.change.as_deref() else {
        return Vec::new();
    };
    snap.queue_alarms
        .iter()
        .filter(|a| a.change.as_deref() == Some(change))
        .map(|a| (a.entry, version_files_at(place, &a.version)))
        .collect()
}

/// Reconcile non-blocking `queue-alarm:<entry>` notes from `aigit status --json`'s
/// `queue_alarms` on hook refresh. Skips re-putting an entry whose note already
/// exists so ticking `waited` durations do not spam repeated deliveries.
pub fn sync_queue_alarms(state: &mut DirState, place: &Place, snap: &Snapshot) {
    sync_queue_alarms_with(state, snap, |a| version_files_at(place, &a.version));
}

/// Pure in-memory variant of [`sync_queue_alarms`] using precomputed file lists.
pub fn sync_queue_alarms_precomputed(
    state: &mut DirState,
    snap: &Snapshot,
    prefetched: &[(i64, Vec<String>)],
) {
    sync_queue_alarms_with(state, snap, |a| {
        prefetched
            .iter()
            .find(|(id, _)| *id == a.entry)
            .map(|(_, files)| files.clone())
            .unwrap_or_default()
    });
}

fn sync_queue_alarms_with(
    state: &mut DirState,
    snap: &Snapshot,
    mut resolve_files: impl FnMut(&QueueAlarm) -> Vec<String>,
) {
    if !snap.has_queue_alarms {
        return;
    }
    let Some(change) = snap.change.as_deref() else {
        withdraw_queue_alarms(state);
        return;
    };
    let matching: Vec<&QueueAlarm> = snap
        .queue_alarms
        .iter()
        .filter(|a| a.change.as_deref() == Some(change))
        .collect();
    let keep_keys: Vec<String> = matching.iter().map(|a| queue_alarm_key(a.entry)).collect();
    state.inbox.notes.retain(|w| {
        !(w.from == CORE
            && w.key.starts_with(QUEUE_ALARM_PREFIX)
            && !keep_keys.iter().any(|k| k == &w.key))
    });
    for alarm in matching {
        let key = queue_alarm_key(alarm.entry);
        // Do not overwrite an existing (delivered or pending) note when `waited` ticks.
        if state.find(CORE, &key).is_some() {
            continue;
        }
        let paths = resolve_files(alarm);
        if paths.is_empty() {
            continue;
        }
        let text = texts::queue_alarm(
            alarm.entry,
            alarm.waited,
            &alarm.state,
            alarm.ahead,
            alarm.by.as_deref(),
            alarm.message.as_deref(),
        );
        let mut note = Note::new(CORE, &key, false, paths, text);
        note.keep = true;
        state.put(note, false);
    }
}

fn failure_files(place: &Place, entry: &QueueEntry) -> Vec<String> {
    let paths = entry.detail_paths();
    if !paths.is_empty() {
        return paths;
    }
    version_files_at(place, &entry.version)
}

/// Files changed by a version commit using an explicit [`Place`].
pub fn version_files_at(place: &Place, version: &str) -> Vec<String> {
    if version.is_empty() {
        return Vec::new();
    }
    let parent = format!("{version}^");
    let mut files =
        kit_git::diff_names_at(&place.repo_dirs(), &parent, version).unwrap_or_default();
    files.sort();
    files.dedup();
    files
}

/// Why a landing request ended as it did: the words of whoever refused
/// it (and who that was), else aigit's reason code, else the entry state.
pub fn why_entry(entry: &QueueEntry) -> String {
    let text = why_parts(&entry.reason, &entry.detail);
    if !text.is_empty() {
        text
    } else if !entry.reason.is_empty() {
        entry.reason.clone()
    } else {
        entry.state.clone()
    }
}

/// Why a raw JSON queue entry ended as it did.
#[cfg(test)]
pub fn why(entry: &Value) -> String {
    why_parts(entry["reason"].as_str().unwrap_or(""), &entry["detail"])
}

fn why_parts(reason: &str, detail: &Value) -> String {
    let message = detail["message"].as_str().unwrap_or("").trim();
    let by = detail["by"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != "pre-land");
    match (by, message.is_empty()) {
        (Some(by), true) if !reason.is_empty() => format!("{by}：{reason}"),
        (Some(by), true) => by.to_string(),
        (None, true) => reason.to_string(),
        (Some(by), false) => {
            let already_named = message == format!("aigit-{by}")
                || message.starts_with(&format!("aigit-{by}："))
                || message.starts_with(&format!("{by}："));
            if already_named {
                message.to_string()
            } else {
                format!("{by}：{message}")
            }
        }
        (None, false) => message.to_string(),
    }
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod tests;
