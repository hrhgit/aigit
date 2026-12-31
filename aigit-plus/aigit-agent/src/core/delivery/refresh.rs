//! Refresh-role delivery entry points: bringing inbox state up to date with
//! the current directory snapshot (`refresh`) and the single positive-evidence
//! check for settling `publish-failed` (`probe_dir_publish_settled`,
//! `is_stale_publish_failed`, `maybe_withdraw_publish_failed`).

use super::note::{CORE, Note};
use crate::core::caught_up::caught_up;
use crate::core::conflict;
use crate::core::landing::{self, SettleAt};
use crate::core::overwrite;
use crate::core::place::Place;
use crate::core::record;
use crate::core::snapshot::{LandingView, Snapshot};
use crate::core::state::DirState;
use crate::core::turn::PUBLISH_FAILED;
use aigit_plugin_kit::center::Client;
use std::path::Path;

/// Positive evidence that a directory's content is already recorded (or has
/// nothing to record on `main`), so any pending `publish-failed` todo is settled.
///
/// Only true when git is not busy and no own landing is unfollowed, AND either:
/// - this snapshot came from a successful `aigit publish` (`from_publish` or
///   `published.is_some()`); OR
/// - aigit status shows no open change (hence no newer collaborator version),
///   no pending write/merge/follow/conflict, `base == main`, and the worktree
///   has no uncommitted edits or unrecorded commits ahead of `main`.
pub(super) fn is_publish_settled(snap: &Snapshot, git_busy: bool, clean_at_main: bool) -> bool {
    if git_busy || snap.missed_landing.is_some() {
        return false;
    }
    if snap.from_publish || snap.published.is_some() {
        return true;
    }
    clean_at_main
        && snap.change.is_none()
        && !snap.unfinished_write
        && snap.merging.is_none()
        && snap.following.is_none()
        && snap.unresolved.is_empty()
        && snap.main_conflict.is_empty()
        && snap.base.is_some()
        && snap.base == snap.main
}

fn is_clean_at_main(place: &Place, snap: &Snapshot) -> bool {
    let (Some(head), Some(main)) = (snap.head.as_deref(), snap.main.as_deref()) else {
        return false;
    };
    if head != main && !place.same_tree(head, main) {
        return false;
    }
    place
        .git(&["status", "--porcelain", "--untracked-files=normal"])
        .is_ok_and(|out| out.trim().is_empty())
}

/// Probe `place` and `snap` for positive evidence that `publish-failed` is settled.
/// Call only when a `publish-failed` note exists so healthy directories incur zero cost.
fn probe_publish_settled(place: &Place, snap: &Snapshot) -> bool {
    let git_busy = place.git_busy();
    if git_busy || snap.missed_landing.is_some() {
        return false;
    }
    if snap.from_publish || snap.published.is_some() {
        return true;
    }
    if !is_publish_settled(snap, false, true) {
        return false;
    }
    is_publish_settled(snap, false, is_clean_at_main(place, snap))
}

/// Read-only live probe for `status` and `alarms` when a directory still holds
/// `publish-failed` (handles manual `aigit sync` with no kernel events, X28).
pub(in crate::core) fn probe_dir_publish_settled(dir: &Path) -> bool {
    let Some(place) = Place::locate_at(dir) else {
        return false;
    };
    let Ok(raw) = Client::new(&place.root).status() else {
        return false;
    };
    probe_publish_settled(&place, &Snapshot::from(&raw))
}

/// Whether `note` is an expired `publish-failed` todo according to the shared probe.
pub(in crate::core) fn is_stale_publish_failed(note: &Note, publish_settled: bool) -> bool {
    publish_settled && note.from == CORE && note.key == PUBLISH_FAILED
}

/// Wake preparation can run this probe before taking the directory lock.
pub(super) fn should_withdraw_publish_failed(
    state: &DirState,
    place: &Place,
    snap: &Snapshot,
) -> bool {
    state.has_publish_failed() && probe_publish_settled(place, snap)
}

/// Withdraw `PUBLISH_FAILED` only when [`probe_publish_settled`] finds positive
/// evidence that the directory's content is already recorded (X27/X28).
pub(in crate::core) fn maybe_withdraw_publish_failed(
    state: &mut DirState,
    place: &Place,
    snap: &Snapshot,
) {
    if should_withdraw_publish_failed(state, place, snap) {
        state.withdraw(CORE, PUBLISH_FAILED);
    }
}

/// Shared snapshot header reconciliation used by both [`refresh`] and
/// `delivery::wake::apply_prepared_refresh`.
pub(super) fn apply_snapshot_header(
    state: &mut DirState,
    snap: &Snapshot,
    place: Option<&Place>,
    preserve_main: bool,
) -> LandingView {
    if !preserve_main {
        landing::advance_main(state, snap.main.as_deref(), place);
    }
    record::switch(state, snap);
    if !preserve_main {
        conflict::track_main(state, snap);
    }
    snap.landing_view()
}

/// Bring what is to be delivered up to date with the directory as it is now.
pub(in crate::core) fn refresh(
    state: &mut DirState,
    place: &Place,
    aigit: &Client,
    snap: &Snapshot,
) {
    let view = apply_snapshot_header(state, snap, Some(place), false);
    landing::settle(state, place, &view, SettleAt::MidTurn);
    if snap.has_queue_alarms {
        landing::sync_queue_alarms(state, place, snap);
    } else if let Some(entry) = snap.last_entry.as_ref().filter(|e| e.is_active_landing())
        && state
            .find(CORE, &landing::queue_alarm_key(entry.entry))
            .is_none()
        && let Ok(raw) = aigit.status()
    {
        let status_snap = Snapshot::from(&raw);
        landing::sync_queue_alarms(state, place, &status_snap);
    }
    maybe_withdraw_publish_failed(state, place, snap);
    caught_up(state, place, snap);
    overwrite::refresh(state, place);
    state.inbox.stirred = None;
}
