//! Single dynamic alarm computation shared by `status` and hooks.
//!
//! No alarm list is persisted in `DirState`: every alarm is derived on demand
//! from current words (`conflict` from `main-conflict`'s `blocked` count,
//! `land_env` from the `land-env` / `land-env-alarm` word, `wake_failed` from
//! the `wake-failed` word) and session/change state (`session_ended`,
//! `waiting`, `unlanded`).

use super::conflict;
use super::look::LandingView;
use super::outcome;
use super::state::DirState;
use super::word::{CORE, Word};
use super::words;

/// Key of the kept finished core word recording repeated wake exhaustion.
pub const WAKE_FAILED: &str = "wake-failed";

/// Key of the kept finished core word holding the active `land_env` alarm
/// (maintained by `outcome::settle` alongside optional per-file `land-env:<entry>` notes).
pub const LAND_ENV_ALARM: &str = "land-env-alarm";

/// Whether `word` backs a computed alarm and must not be evicted by `trim_kept_done`.
pub fn is_alarm_backing_word(word: &Word) -> bool {
    word.from == CORE
        && (word.key == conflict::FIRST
            || word.key == LAND_ENV_ALARM
            || word.key == WAKE_FAILED
            || outcome::is_land_env_key(&word.key))
}

/// One computed alarm ready for `status` or hook inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedAlarm {
    pub kind: &'static str,
    pub text: String,
    pub since: u64,
}

/// Compute all currently active alarms for `state` at timestamp `at`.
/// `alarm_after` is evaluated lazily only when time-based alarms need it.
pub fn compute(
    state: &DirState,
    view: Option<&LandingView>,
    at: u64,
    mut alarm_after: impl FnMut() -> u64,
) -> Vec<ComputedAlarm> {
    let mut out = Vec::new();

    if let Some(w) = state.word(CORE, conflict::FIRST)
        && w.blocked >= 3
    {
        out.push(ComputedAlarm {
            kind: "conflict",
            text: words::alarm_conflict(&w.paths, w.blocked),
            since: w.since,
        });
    }

    if let Some(w) = state.word(CORE, LAND_ENV_ALARM).or_else(|| {
        state
            .inbox
            .words
            .iter()
            .find(|w| w.from == CORE && outcome::is_land_env_key(&w.key))
    }) {
        out.push(ComputedAlarm {
            kind: "land_env",
            text: w.text.clone(),
            since: w.since,
        });
    }

    if let Some(w) = state.word(CORE, WAKE_FAILED) {
        out.push(ComputedAlarm {
            kind: "wake_failed",
            text: w.text.clone(),
            since: w.since,
        });
    }

    let has_unlanded = state.has_unlanded_work(view);
    let has_active = DirState::has_active_landing(view);
    let has_unfinished_todo = state.inbox.words.iter().any(|w| w.todo && !w.finished());
    let unfinished =
        has_unfinished_todo || has_unlanded || has_active || state.repo.main_conflict.is_some();
    if let Some(ended) = state.session.ended
        && unfinished
    {
        out.push(ComputedAlarm {
            kind: "session_ended",
            text: words::ALARM_SESSION_ENDED.to_string(),
            since: ended,
        });
    }

    // Notes wait for the agent to come near their files, however long: only todos count.
    let oldest_todo = state
        .inbox
        .words
        .iter()
        .filter(|w| w.todo && !w.finished())
        .map(|w| w.since)
        .min();
    if let Some(since) = oldest_todo {
        let lim = alarm_after();
        if at.saturating_sub(since) >= lim && at.saturating_sub(state.session.last_hook) >= lim {
            out.push(ComputedAlarm {
                kind: "waiting",
                text: words::alarm_waiting(at.saturating_sub(since)),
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
                text: words::alarm_unlanded(at.saturating_sub(idle)),
                since: idle,
            });
        }
    }

    out
}
