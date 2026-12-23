//! Stateless landing-outcome reconciliation shared by hook refresh, turn-end
//! wait, commit boundary, and `on-event`.
//!
//! Instead of mirroring kernel queue state in `DirState`, `settle(state, place, view, at)`
//! derives the exact words and alarms that should exist from the kernel's
//! [`LandingView`]: hanging entry-keyed `land-failed:<entry>` or `land-env:<entry>`
//! words on active `land` rejections and withdrawing stale words/alarms when
//! requests land, noop, cancel, get superseded, or the change switches/closes.

use super::request;
use super::state as landing_state;
use crate::core::delivery::note::{CORE, Note};
use crate::core::place::Place;
use crate::core::reverted;
use crate::core::snapshot::{LandingView, QueueAlarm, QueueEntry, Snapshot};
use crate::core::state::DirState;
use crate::core::texts;
use aigit_plugin_kit::git as kit_git;
use serde_json::Value;

/// Key prefix for actionable landing failure todos (`land-failed:<entry>`).
const LAND_FAILED_PREFIX: &str = "land-failed:";
/// Key prefix for non-blocking environment/hook-infra fault notes (`land-env:<entry>`).
const LAND_ENV_PREFIX: &str = "land-env:";
/// Prefix of keys for queue-alarm notes (`queue-alarm:<entry>`).
const QUEUE_ALARM_PREFIX: &str = "queue-alarm:";

fn land_failed_key(entry: i64) -> String {
    format!("{LAND_FAILED_PREFIX}{entry}")
}

fn land_env_key(entry: i64) -> String {
    format!("{LAND_ENV_PREFIX}{entry}")
}

pub(in crate::core) fn queue_alarm_key(entry: i64) -> String {
    format!("{QUEUE_ALARM_PREFIX}{entry}")
}

fn is_land_failed_key(key: &str) -> bool {
    key.starts_with(LAND_FAILED_PREFIX)
}

fn is_land_env_key(key: &str) -> bool {
    key.starts_with(LAND_ENV_PREFIX)
}

pub(super) fn is_landing_failure_key(key: &str) -> bool {
    is_land_failed_key(key) || is_land_env_key(key)
}

/// Where [`settle`] is called: only a boundary (clean commit tool call,
/// `TurnEnd`, or idle wake acting as delayed `TurnEnd`) hangs `land-failed:*`
/// or `land-env:*` words; mid-turn refreshes only withdraw stale entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::core) enum SettleAt {
    MidTurn,
    Boundary,
}

/// How settlement updates `state.repo.main` from an incoming `view.main`.
#[derive(Clone, Copy)]
pub(in crate::core) enum MainGuard<'a> {
    Advance(Option<&'a Place>),
    Preserve,
}

/// Advance `state.repo.main` without regressing past a strictly newer commit
/// already recorded in `state.repo.main` (trunk is append-only).
pub(in crate::core) fn advance_main(
    state: &mut DirState,
    next: Option<&str>,
    place: Option<&Place>,
) {
    let Some(next) = next.filter(|s| !s.is_empty()) else {
        return;
    };
    if let Some(cur) = state.repo.main.as_deref()
        && (cur == next || place.is_some_and(|p| p.is_ancestor(next, cur)))
    {
        return;
    }
    state.repo.main = Some(next.to_owned());
}

/// Environment fault observed by [`settle`] on the current change's latest entry,
/// returned so boundary settlement can emit a single stderr notice per entry id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EnvFault {
    entry: i64,
    shown: String,
}

/// Result returned by [`settle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct Settled {
    env_fault: Option<EnvFault>,
}

/// Remove every conflict-caused `land-failed:*` note once the main conflict clears.
pub(in crate::core) fn withdraw_conflict_land_failed(state: &mut DirState) {
    state.inbox.notes.retain(|w| !is_conflict_land_failed(w));
}

/// Remove every `land-failed*` and `land-env*` note held for this directory.
pub(super) fn withdraw_landing_notes(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_landing_failure_key(&w.key)));
}

/// Remove every `land-env*` note (used after a boundary prints the stderr notice).
fn withdraw_land_env_notes(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_land_env_key(&w.key)));
}

/// Remove every queue-alarm note held for this directory.
pub(super) fn withdraw_queue_alarms(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && w.key.starts_with(QUEUE_ALARM_PREFIX)));
}

/// Active `land` rejection on `view`: the current open change's latest entry is
/// a `land` rejection for the change's CURRENT latest version (`view.version ==
/// Some(entry.version)`), and that version has not landed.
pub(in crate::core) fn active_rejection(view: &LandingView) -> Option<&QueueEntry> {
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
    if entry.is_conflict() && view.main_conflict_clear {
        return None;
    }
    Some(entry)
}

/// Active environment/hook-infra landing rejection on `view`: an active `land`
/// rejection with `detail.infra: true`.
pub(in crate::core) fn active_env_fault(view: &LandingView) -> Option<&QueueEntry> {
    active_rejection(view).filter(|e| e.is_infra())
}

/// Whether `note` is a core `land-failed:*` todo caused by a main conflict.
pub(in crate::core) fn is_conflict_land_failed(note: &Note) -> bool {
    note.from == CORE && is_land_failed_key(&note.key) && note.conflict_rejection
}

/// Whether `note` is a conflict-rejected `land-failed:*` todo suppressed while
/// a main conflict is active (the `main-conflict` / `main-conflict-again` todo
/// already gives the single `aigit merge` + `aigit sync` instruction).
pub(in crate::core) fn is_suppressed_by_main_conflict(state: &DirState, note: &Note) -> bool {
    state.repo.main_conflict.is_some() && is_conflict_land_failed(note)
}

/// Whether `note` is a core landing-failure note (`land-failed:*`/`land-env:*`)
/// that is no longer active against the live kernel `view` (newer version
/// published, change landed/closed, or superseded by a newer entry).
pub(in crate::core) fn is_stale_landing_note(note: &Note, view: Option<&LandingView>) -> bool {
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
pub(in crate::core) fn settle(
    state: &mut DirState,
    place: &Place,
    view: &LandingView,
    at: SettleAt,
) -> Settled {
    settle_rejection(state, view, at, MainGuard::Advance(Some(place)), |entry| {
        failure_files(place, entry)
    })
}

/// Reconcile a landing view at an agent boundary (`TurnEnd` or clean commit tool
/// call): hangs `land-failed:<entry>` / `land-env:<entry>`, and when `print_env`
/// is true prints a one-time stderr notice per env-fault entry id and withdraws
/// `land-env*`.
pub(in crate::core) fn settle_boundary(
    state: &mut DirState,
    place: &Place,
    view: &LandingView,
    print_env: bool,
) {
    let settled = settle(state, place, view, SettleAt::Boundary);
    report_env_fault(state, settled, print_env);
}

fn report_env_fault(state: &mut DirState, settled: Settled, print_env: bool) {
    if print_env
        && let Some(env_fault) = settled.env_fault
        && state.landing.reported_env_entry != Some(env_fault.entry)
    {
        eprintln!(
            "aigit-agent: 落地因环境故障被拒（{}），已记入警报，先放行回合结束",
            env_fault.shown
        );
        state.landing.reported_env_entry = Some(env_fault.entry);
        withdraw_land_env_notes(state);
    }
}

/// Whether `view` still names the exact `(waited_change, waited_version, entry)`
/// `land` queue row that `wait_for_landing` waited on.
pub(in crate::core) fn waited_entry_matches(
    view: &LandingView,
    waited_change: Option<&str>,
    waited_version: Option<&str>,
    entry: i64,
) -> bool {
    view.change.as_deref() == waited_change
        && view.version.as_deref() == waited_version
        && view.last_entry.as_ref().is_some_and(|e| {
            e.kind == "land" && e.entry == entry && Some(e.version.as_str()) == waited_version
        })
}

/// Pure in-memory reconciliation of the snapshot read after waiting on
/// `(waited_change, waited_version, entry)`, using rejection files precomputed
/// outside the directory lock via [`prefetch_failure_files`].
/// Only settles at `Boundary` when [`waited_entry_matches`] holds; otherwise
/// reconciles as `MidTurn` so a newer version or in-place replacement is never
/// delivered at an old wait boundary.
#[allow(clippy::too_many_arguments)]
pub(in crate::core) fn settle_waited_precomputed(
    state: &mut DirState,
    view: &LandingView,
    prefetched: Option<&[String]>,
    waited_change: Option<&str>,
    waited_version: Option<&str>,
    entry: i64,
    print_env: bool,
    main_guard: MainGuard<'_>,
) {
    if waited_entry_matches(view, waited_change, waited_version, entry) {
        let settled = settle_precomputed(state, view, prefetched, SettleAt::Boundary, main_guard);
        report_env_fault(state, settled, print_env);
    } else {
        settle_precomputed(state, view, None, SettleAt::MidTurn, main_guard);
    }
}

/// Precompute rejection failure files outside a directory lock so
/// [`settle_precomputed`] performs zero `git` calls while holding the lock.
pub(in crate::core) fn prefetch_failure_files(
    place: &Place,
    view: &LandingView,
) -> Option<Vec<String>> {
    let entry = active_rejection(view)?;
    let paths = entry.detail_paths();
    if !paths.is_empty() {
        return Some(paths);
    }
    Some(version_files_at(place, &entry.version))
}

/// Pure in-memory variant of [`settle`] using files precomputed outside the
/// directory lock via [`prefetch_failure_files`].
pub(in crate::core) fn settle_precomputed(
    state: &mut DirState,
    view: &LandingView,
    prefetched: Option<&[String]>,
    at: SettleAt,
    main_guard: MainGuard<'_>,
) -> Settled {
    settle_rejection(state, view, at, main_guard, |entry| {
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
    main_guard: MainGuard<'_>,
    resolve_files: impl FnOnce(&QueueEntry) -> Vec<String>,
) -> Settled {
    request::reconcile(state, view);
    if let Some(total) = view.reverted_total {
        reverted::notify(state, &view.reverted, total);
    }
    if let MainGuard::Advance(place) = main_guard {
        advance_main(state, view.main.as_deref(), place);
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
        withdraw_landing_notes(state);
        return Settled::default();
    }
    if state.landing.has_failed_checks()
        && let Some(ll) = view.last_landed.as_ref()
        && state.landing.check_failed_landed.as_deref() != Some(ll.version.as_str())
    {
        landing_state::clear_check_failed(state);
    }
    let current_already_landed = view
        .version
        .as_deref()
        .is_some_and(|v| view.last_landed.as_ref().is_some_and(|ll| ll.version == v));
    if current_already_landed {
        state.landing.clear_checked_if(view.version.as_deref());
        withdraw_landing_notes(state);
        return Settled::default();
    }

    let Some(entry) = view.last_entry.as_ref() else {
        withdraw_landing_notes(state);
        return Settled::default();
    };
    if entry.kind == "land" && matches!(entry.state.as_str(), "landed" | "noop") {
        state.landing.clear_checked_if(Some(entry.version.as_str()));
    }
    let Some(entry) = active_rejection(view) else {
        withdraw_landing_notes(state);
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
        apply_land_failed(state, entry, &shown, resolve_files);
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
            let mut note = Note::new(
                state.responsible(&files),
                CORE,
                &key,
                false,
                files,
                texts::land_env_note(&shown),
            );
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
    entry: &QueueEntry,
    shown: &str,
    resolve_files: impl FnOnce(&QueueEntry) -> Vec<String>,
) {
    let key = land_failed_key(entry.entry);
    retain_only_landing_key(state, &key);
    if state.note(CORE, &key).is_none() {
        let files = resolve_files(entry);
        let text = format!("{}\n{}", texts::not_landed(""), texts::quoted(shown));
        let mut note = Note::new(state.responsible(&files), CORE, &key, true, files, text);
        note.keep = true;
        note.conflict_rejection = entry.is_conflict();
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
pub(in crate::core) fn prefetch_queue_alarm_files(
    place: &Place,
    snap: &Snapshot,
) -> Vec<(i64, Vec<String>)> {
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
pub(in crate::core) fn sync_queue_alarms(state: &mut DirState, place: &Place, snap: &Snapshot) {
    sync_queue_alarms_with(state, snap, |a| version_files_at(place, &a.version));
}

/// Pure in-memory variant of [`sync_queue_alarms`] using precomputed file lists.
pub(in crate::core) fn sync_queue_alarms_precomputed(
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
        let mut note = Note::new(state.responsible(&paths), CORE, &key, false, paths, text);
        note.keep = true;
        note.once = true;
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
pub(super) fn version_files_at(place: &Place, version: &str) -> Vec<String> {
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
pub(in crate::core) fn why_entry(entry: &QueueEntry) -> String {
    let text = why_parts(&entry.reason_code, &entry.detail);
    if !text.is_empty() {
        text
    } else if !entry.reason_code.is_empty() {
        entry.reason_code.clone()
    } else {
        entry.state.clone()
    }
}

/// Why a raw JSON queue entry ended as it did.
#[cfg(test)]
fn why(entry: &Value) -> String {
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
