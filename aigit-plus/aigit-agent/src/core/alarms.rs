//! Single dynamic alarm computation shared by `status` and hooks.
//!
//! No alarm list is persisted in `DirState`: every alarm is derived on demand
//! from current words (`conflict` from `main-conflict`'s `blocked` count,
//! `wake_failed` from the `wake-failed` word), live kernel landing state
//! (`land_env` from `LandingView::last_entry` when `detail.infra == true`),
//! and session/change state (`session_ended`, `waiting`, `unlanded`).

use super::conflict;
use super::note::{CORE, Note};
use super::outcome;
use super::snapshot::LandingView;
use super::state::DirState;
use super::texts;

/// Key of the kept finished core note recording repeated wake exhaustion.
pub const WAKE_FAILED: &str = "wake-failed";

/// Whether `note` backs a computed alarm and must not be evicted by `trim_kept_done`.
pub fn is_alarm_backing_note(note: &Note) -> bool {
    note.from == CORE && (note.key == conflict::FIRST || note.key == WAKE_FAILED)
}

/// One computed alarm ready for `status` or hook inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedAlarm {
    pub kind: &'static str,
    pub text: String,
    pub since: u64,
}

fn is_active_alarm_todo(
    state: &DirState,
    w: &Note,
    view: Option<&LandingView>,
    publish_settled: bool,
) -> bool {
    w.todo
        && !w.finished()
        && !super::reverted::is_note(w)
        && !outcome::is_stale_landing_note(w, view)
        && !super::deliver::is_stale_publish_failed(w, publish_settled)
        && !outcome::is_suppressed_by_main_conflict(state, w)
}

/// Compute all currently active alarms for `state` at timestamp `at`.
/// `alarm_after` is evaluated lazily only when time-based alarms need it.
pub fn compute(
    state: &DirState,
    view: Option<&LandingView>,
    publish_settled: bool,
    at: u64,
    mut alarm_after: impl FnMut() -> u64,
) -> Vec<ComputedAlarm> {
    let mut out = Vec::new();

    if let Some(w) = state.note(CORE, conflict::FIRST)
        && w.blocked >= 3
    {
        out.push(ComputedAlarm {
            kind: "conflict",
            text: texts::alarm_conflict(&w.paths, w.blocked),
            since: w.since,
        });
    }

    if let Some(entry) = view.and_then(outcome::active_env_fault) {
        let shown = outcome::why_entry(entry);
        out.push(ComputedAlarm {
            kind: "land_env",
            text: texts::alarm_land_env(&shown),
            since: entry.updated,
        });
    }

    if let Some(w) = state.note(CORE, WAKE_FAILED) {
        out.push(ComputedAlarm {
            kind: "wake_failed",
            text: w.text.clone(),
            since: w.since,
        });
    }

    let has_unlanded = state.has_unlanded_work(view);
    let has_active = DirState::has_active_landing(view);
    let has_unfinished_todo = state
        .inbox
        .notes
        .iter()
        .any(|w| is_active_alarm_todo(state, w, view, publish_settled));
    let unfinished =
        has_unfinished_todo || has_unlanded || has_active || state.repo.main_conflict.is_some();
    if let Some(ended) = state.session.ended
        && unfinished
    {
        out.push(ComputedAlarm {
            kind: "session_ended",
            text: texts::ALARM_SESSION_ENDED.to_string(),
            since: ended,
        });
    }

    // Plain notes wait for the agent to come near their files, however long: only todos count.
    let oldest_todo = state
        .inbox
        .notes
        .iter()
        .filter(|w| is_active_alarm_todo(state, w, view, publish_settled))
        .map(|w| w.since)
        .min();
    if let Some(since) = oldest_todo {
        let lim = alarm_after();
        if at.saturating_sub(since) >= lim && at.saturating_sub(state.session.last_hook) >= lim {
            out.push(ComputedAlarm {
                kind: "waiting",
                text: texts::alarm_waiting(at.saturating_sub(since)),
                since,
            });
        }
    }

    // Idle session holding unlanded changes past `alarmAfter` (e.g. Codex short turn).
    if state.session.ended.is_none()
        && let Some(idle) = state.session.idle.since()
        && has_unlanded
        && !has_active
        && state.repo.main_conflict.is_none()
    {
        let lim = alarm_after();
        if at.saturating_sub(idle) >= lim && at.saturating_sub(state.session.last_hook) >= lim {
            out.push(ComputedAlarm {
                kind: "unlanded",
                text: texts::alarm_unlanded(at.saturating_sub(idle)),
                since: idle,
            });
        }
    }

    out
}
