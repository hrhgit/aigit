//! Requesting landings and waiting for them to settle.
//!
//! Landing asks the kernel for one exact version (`enqueue` with `version`),
//! keeping the exact intent until a reply or a kernel read confirms its fate.

use super::conflict;
use super::landing_request;
use super::outcome;
use super::place::Place;
use super::run::MAIN_REF;
use super::snapshot::Snapshot;
use super::state::{DirState, Locked};
use aigit_plugin_kit::center::Client;
use std::time::Duration;

pub use super::check_cmd::{is_check, is_check_lazy};

/// What asking to land came to.
#[derive(Debug, PartialEq)]
pub enum Landing {
    /// In conflict with main: not asked; counted.
    Blocked,
    /// No request needed for this snapshot.
    Nothing,
    /// Version tree already matches main: nothing to land and prior failures cleared.
    SameAsMain,
    /// A background task is still open in the directory: not asked; the
    /// task's end report (or the turn end) is the next chance.
    Held,
    /// A landing of this directory is not followed yet and following it did
    /// not get through: not asked, and the moment stays pending.
    MissedLanding,
    /// The directory's latest check command failed: timing signals do not
    /// auto-land until the agent commits or a check passes.
    CheckFailed,
    /// Accepted and still active. The exact target is in the updated snapshot.
    Asked(i64),
    /// The requested version landed or was a noop.
    Done,
    /// Explicit refusal, cancellation, closure or supersession.
    Refused,
    /// The exact request is retained until its outcome can be checked.
    Unconfirmed,
}

impl Landing {
    /// Not asked for a reason that passes (an open background task, or the
    /// directory's own landing not followed yet): the moment that asked
    /// (a commit, a passing check) is kept for a later chance, not used up.
    pub fn waits(&self) -> bool {
        matches!(self, Landing::Held | Landing::MissedLanding)
    }
}

/// Ask to land `version` of the directory's change.
/// `describe` supplies the message and optional file count for a new intent.
pub fn land(
    locked: &mut Locked,
    place: &Place,
    aigit: &Client,
    snap: &mut Snapshot,
    version: &str,
    allow_after_failed_check: bool,
    describe: impl FnOnce(&DirState, &Snapshot) -> (String, Option<i64>),
) -> Landing {
    let state = &mut locked.state;
    let Some(change) = snap.change.clone() else {
        return Landing::Nothing;
    };
    if snap.missed_landing.is_some() {
        return Landing::MissedLanding;
    }
    if state
        .landing
        .request_error
        .as_ref()
        .is_some_and(|e| e.stops(&change, version))
    {
        return Landing::Refused;
    }
    let pending_commit = state
        .landing
        .pending
        .as_ref()
        .is_some_and(|p| p.change == change && p.version == version && p.commit);
    if !allow_after_failed_check && !pending_commit && state.landing.has_failed_checks() {
        if already_handled(snap, version) {
            return Landing::Nothing;
        }
        if same_as_main(state, place, snap, version) {
            clear_same_as_main(state);
            return Landing::SameAsMain;
        }
        return Landing::CheckFailed;
    }
    if conflict::blocked(state) {
        return Landing::Blocked;
    }
    if already_handled(snap, version) {
        return Landing::Nothing;
    }
    if same_as_main(state, place, snap, version) {
        clear_same_as_main(state);
        return Landing::SameAsMain;
    }
    let result = landing_request::submit(
        locked,
        aigit,
        snap,
        &change,
        version,
        allow_after_failed_check,
        describe,
    );
    // `enqueue` or `probe` may have advanced `refs/aigit/main` synchronously
    // (inline landing or noop without entering `wait_for_landing`). Refresh
    // `snap.main` and `state.repo.main` before settling and handover so
    // `--main` premises never compare against the pre-enqueue commit.
    if let Some(main) = place.main_fast() {
        snap.main = Some(main.clone());
        locked.state.repo.main = Some(main);
    }
    if result != Landing::Unconfirmed {
        outcome::settle(
            &mut locked.state,
            place,
            &snap.landing_view(),
            outcome::SettleAt::MidTurn,
        );
    }
    result
}

fn already_handled(snap: &Snapshot, version: &str) -> bool {
    snap.last_entry.as_ref().is_some_and(|e| {
        e.kind == "land"
            && e.version == version
            && (e.is_active()
                || e.state == "canceled"
                || (e.state == "rejected" && !e.needs_recheck(snap.main.as_deref())))
    }) || snap
        .last_landed
        .as_ref()
        .is_some_and(|ll| ll.version == version)
}

fn clear_same_as_main(state: &mut DirState) {
    state.landing.pending = None;
    state.landing.request_error = None;
    state.landing.clear_batch();
    state.landing.idle_steps = 0;
    state.landing.checked_version = None;
    state.clear_check_failed();
    outcome::clear_landing_failures(state);
}

/// The version holds exactly what main holds: nothing to land. Reuses
/// `snap.version_tree` and cached `state.repo.main_tree` when `main` has not
/// moved to avoid spawning `git rev-parse` on every landing.
fn same_as_main(state: &mut DirState, place: &Place, snap: &Snapshot, version: &str) -> bool {
    let ours_known = snap
        .version
        .as_deref()
        .filter(|v| *v == version)
        .and(snap.version_tree.as_deref());
    let main_commit = snap.main.as_deref();
    let main_cached = main_commit.and_then(|m| {
        state
            .repo
            .main_tree
            .as_ref()
            .filter(|(cm, _)| cm == m)
            .map(|(_, tree)| tree.as_str())
    });
    if let (Some(ours), Some(main_tree)) = (ours_known, main_cached) {
        return ours == main_tree;
    }
    let main_ref = main_commit.unwrap_or(MAIN_REF);
    let main_expr = format!("{main_ref}^{{tree}}");
    if let Some(ours) = ours_known {
        let Ok(main_tree) = place.git(&["rev-parse", &main_expr]) else {
            return false;
        };
        if let Some(m) = main_commit {
            state.repo.main_tree = Some((m.to_string(), main_tree.clone()));
        }
        return ours == main_tree;
    }
    let ours_expr = format!("{version}^{{tree}}");
    let Ok(out) = place.git(&["rev-parse", &ours_expr, &main_expr]) else {
        return false;
    };
    let trees: Vec<&str> = out.lines().collect();
    if trees.len() != 2 {
        return false;
    }
    if let Some(m) = main_commit {
        state.repo.main_tree = Some((m.to_string(), trees[1].to_string()));
    }
    trees[0] == trees[1]
}

/// Wait once. The boundary reads the current directory snapshot after relocking.
pub fn wait(aigit: &Client, entry: i64, limit: Duration) {
    let timeout = if limit.is_zero() {
        0
    } else {
        limit.as_secs().max(1)
    };
    let _ = aigit.queue_wait(entry, timeout, true);
}
