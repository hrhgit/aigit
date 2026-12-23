//! Wake-role delivery entry points: precomputing stirred directory refreshes
//! outside the directory lock, leasing todos across external wake I/O, and
//! settling or releasing leased todos by content fingerprint and lease match.

use super::note::{CORE, MAIN, Note};
use super::premise::Wait;
use super::receipt;
use super::refresh::{apply_snapshot_header, probe_publish_settled};
use super::select;
use crate::core::caught_up::{CaughtUpPlan, apply_caught_up, plan_caught_up};
use crate::core::landing::{self, SettleAt};
use crate::core::place::Place;
use crate::core::record;
use crate::core::snapshot::Snapshot;
use crate::core::state::DirState;
use crate::core::turn::PUBLISH_FAILED;
use aigit_plugin_kit::center::Client;
use std::path::Path;

/// Opaque data precomputed outside the directory lock for `wake::apply_refresh`
/// so applying the refresh under the lock runs zero external `aigit`/`git` commands.
pub(in crate::core) struct PreparedRefresh {
    snap_main: Option<String>,
    snapshot: Snapshot,
    head: Option<String>,
    publish_settled: bool,
    rejection_files: Option<Vec<String>>,
    queue_alarm_files: Vec<(i64, Vec<String>)>,
    caught_up: CaughtUpPlan,
}

/// Fetch `aigit status` and compute all `git` data (`head`, rejection files,
/// caught-up diffs/hunks/headings) for a stirred directory OUTSIDE any directory lock.
pub(in crate::core) fn prepare_stirred(
    dir: &Path,
    snap_state: &DirState,
    alarm_after: u64,
) -> Option<PreparedRefresh> {
    if !dir.is_dir() {
        return None;
    }
    let dir_place = Place::locate_at(dir)?;
    let aigit = Client::new(&dir_place.root);
    let out = aigit.status().ok()?;
    let snapshot = Snapshot::from(&out);
    let head = snapshot.head.clone();
    let publish_settled =
        snap_state.has_publish_failed() && probe_publish_settled(&dir_place, &snapshot);
    let view = snapshot.landing_view();
    let rejection_files = landing::prefetch_failure_files(&dir_place, &view);
    let queue_alarm_files = landing::prefetch_queue_alarm_files(&dir_place, &snapshot);
    let caught_up = plan_caught_up(snap_state, &dir_place, &snapshot, || alarm_after);
    Some(PreparedRefresh {
        snap_main: snap_state.repo.main.clone(),
        snapshot,
        head,
        publish_settled,
        rejection_files,
        queue_alarm_files,
        caught_up,
    })
}

/// Apply a [`PreparedRefresh`] purely in memory (zero external `aigit`/`git` calls).
pub(in crate::core) fn apply_prepared_refresh(state: &mut DirState, prepared: PreparedRefresh) {
    let preserve_main =
        state.repo.main != prepared.snap_main && prepared.snapshot.main != state.repo.main;
    let view = apply_snapshot_header(state, &prepared.snapshot, None, preserve_main);
    let main_guard = if preserve_main {
        landing::MainGuard::Preserve
    } else {
        landing::MainGuard::Advance(None)
    };
    landing::settle_precomputed(
        state,
        &view,
        prepared.rejection_files.as_deref(),
        SettleAt::Boundary,
        main_guard,
    );
    landing::sync_queue_alarms_precomputed(state, &prepared.snapshot, &prepared.queue_alarm_files);
    if prepared.publish_settled {
        state.withdraw(CORE, PUBLISH_FAILED);
    }
    apply_caught_up(state, prepared.caught_up);
    state.inbox.stirred = None;
    record::observe(state, &prepared.snapshot, prepared.head);
}

/// Opaque identity snapshot of a picked todo so it can be matched safely after
/// releasing and re-acquiring the directory state lock around external wake I/O.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct PickedNote {
    from: String,
    key: String,
    of: u64,
    waking_until: Option<u64>,
    recipient: Option<String>,
}

impl PickedNote {
    fn current<'a>(&self, state: &'a mut DirState) -> Option<&'a mut Note> {
        let i = state.find(&self.from, &self.key)?;
        let w = &mut state.inbox.notes[i];
        (w.waking_until == self.waking_until && receipt::matches_fingerprint(w, self.of))
            .then_some(w)
    }
}

/// Pick undelivered wake-eligible todos owned by `mine` that are not already
/// in-flight or waiting for premise confirmation.
pub(in crate::core) fn pick_todos(
    state: &DirState,
    mine: impl Fn(&Note) -> bool,
    wait: Wait,
    at: u64,
) -> Option<(Vec<usize>, String)> {
    select::pick_handover(state, mine, wait, at, true)
}

/// Mark `indices` as currently in-flight for an external wake call until `until`.
pub(in crate::core) fn mark_waking(state: &mut DirState, indices: &[usize], until: u64) {
    for &i in indices {
        if let Some(w) = state.inbox.notes.get_mut(i) {
            w.waking_until = Some(until);
        }
    }
}

/// Snapshot the identities of notes at `indices`.
pub(in crate::core) fn snapshot_picked(state: &DirState, indices: &[usize]) -> Vec<PickedNote> {
    let session = state.session.id.as_deref().unwrap_or(MAIN);
    indices
        .iter()
        .filter_map(|&i| state.inbox.notes.get(i))
        .map(|w| PickedNote {
            from: w.from.clone(),
            key: w.key.clone(),
            of: receipt::fingerprint(w),
            waking_until: w.waking_until,
            recipient: w.matched_recipient(session, true).map(str::to_string),
        })
        .collect()
}

/// Clear in-flight waking markers on notes matching `picked`.
pub(in crate::core) fn clear_waking(state: &mut DirState, picked: &[PickedNote]) {
    for item in picked {
        if let Some(w) = item.current(state) {
            w.waking_until = None;
        }
    }
}

/// Mark unconfirmed wake deliveries so they wait for an in-session hook instead
/// of automatically re-waking.
pub(in crate::core) fn defer_picked(state: &mut DirState, picked: &[PickedNote]) {
    for item in picked {
        if let Some(w) = item.current(state)
            && !w.finished()
        {
            w.wake_unconfirmed = true;
            w.due_next_turn = true;
        }
    }
}

/// Mark todos that still match `picked` as handed over after re-locking.
/// If a note was replaced with new text/paths or cleared meanwhile, it is left alone.
pub(in crate::core) fn finish_picked(state: &mut DirState, picked: &[PickedNote], at: u64) {
    for item in picked {
        if let Some(w) = item.current(state)
            && !w.finished()
        {
            if let Some(recipient) = item.recipient.as_deref() {
                w.mark_read_by(recipient);
            }
            if w.all_explicit_recipients_read() {
                w.finish(at);
            } else {
                w.waking_until = None;
            }
        }
    }
    state.tidy();
}
