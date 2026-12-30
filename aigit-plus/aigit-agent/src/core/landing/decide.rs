//! Unified landing decision (`land_version` -> `land`) and queue waiting.
//!
//! Landing asks the kernel for one exact version (`enqueue` with `version`),
//! keeping the exact intent until a reply or a kernel read confirms its fate.

use super::outcome;
use super::request;
use super::state::{self, CHECK_FAILED_NOTE};
use crate::core::conflict;
use crate::core::delivery::note::{CORE, Note};
use crate::core::delivery::refresh::refresh;
use crate::core::hold;
use crate::core::hook::Call;
use crate::core::place::Place;
use crate::core::record;
use crate::core::run::{MAIN_REF, now};
use crate::core::snapshot::Snapshot;
use crate::core::state::{DirState, Locked};
use crate::core::texts;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::short_id;
use std::time::Duration;

/// Which moment asks to land, and so what it lands past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    /// A passing check, a new area, idle steps, or a turn end while another
    /// agent's task is open. There will be a later chance.
    Timing,
    /// A turn end with at most the ending agent's own tasks open.
    TurnEnd,
    /// The agent committed.
    Commit,
}

impl Ask {
    fn past_open_task(self) -> bool {
        self != Ask::Timing
    }

    fn past_failed_check(self) -> bool {
        self == Ask::Commit
    }
}

/// What asking to land came to.
#[derive(Debug, PartialEq)]
pub(super) enum Landing {
    /// In conflict with main: not asked; counted.
    Blocked,
    /// No request needed for this snapshot.
    Nothing,
    /// Version tree already matches main: nothing to land and prior failures cleared.
    SameAsMain,
    /// A task (for `Ask::Timing`) or an external timed hold occupies the
    /// directory. Keep the landing signal for the next opportunity.
    Held,
    /// A landing of this directory is not followed yet and following it did
    /// not get through: not asked, and the moment stays pending.
    Missed,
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
    /// Why this moment did not land, for the log. `None` for a landing that
    /// went ahead or had nothing to do.
    fn held_back(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Landing::Blocked => Some(("blocked", "和主干有冲突")),
            Landing::Held => Some(("held", "目录里还有任务没完，或正被别的会话或程序占着")),
            Landing::Missed => Some(("missed", "自己上一次落地的内容还没跟上")),
            Landing::CheckFailed => Some(("check_failed", "最近一次检查没通过")),
            Landing::Refused => Some(("refused", "落地请求被拒或已取消")),
            Landing::Unconfirmed => Some(("unconfirmed", "落地请求还没确认")),
            Landing::Nothing | Landing::SameAsMain | Landing::Asked(_) | Landing::Done => None,
        }
    }

    /// Not asked for a reason that passes (an open background task, or the
    /// directory's own landing not followed yet): the moment that asked
    /// (a commit, a passing check) is kept for a later chance, not used up.
    pub(super) fn waits(&self) -> bool {
        matches!(self, Landing::Held | Landing::Missed)
    }
}

/// Ask to land the current version of `snap`.
pub(super) fn land_with_subject(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Snapshot,
    subject: Option<&str>,
    ask: Ask,
) -> Landing {
    if !ask.past_open_task() && hold::has_open_task(&locked.state, now()) {
        return Landing::Held;
    }
    let Some(version) = snap.version.clone() else {
        return Landing::Nothing;
    };
    land_version(call, locked, snap, &version, subject, ask)
}

/// Ask to land `version`. A landing of this directory that it has not
/// followed yet (`missed_landing`) is followed first (`publish --catch-up`);
/// `snap` then becomes the status after following, so callers record the new
/// `HEAD` and version instead of the ones from before. Only the directory's own
/// landing still not followed holds the moment back (`MissedLanding`); other
/// commits main brought in along the way land as usual with the new version.
pub(super) fn land_version(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Snapshot,
    version: &str,
    subject: Option<&str>,
    ask: Ask,
) -> Landing {
    let landing = decide_landing(call, locked, snap, version, subject, ask);
    if let Some((code, why)) = landing.held_back() {
        let version = short_id(version);
        aigit_plugin_kit::note!(code, "版本 {version} 这次没落地（{ask:?}）：{why}");
    }
    landing
}

fn decide_landing(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Snapshot,
    version: &str,
    subject: Option<&str>,
    ask: Ask,
) -> Landing {
    let state = &mut locked.state;
    if state.session.other_writer(now()) {
        return Landing::Held;
    }
    if !ask.past_open_task() && hold::has_open_task(state, now()) {
        return Landing::Held;
    }
    let mut version = version.to_string();
    if snap.missed_landing.is_some() {
        // An area switch names an earlier version: after following it is no
        // longer the directory's content, and landing it would bring back what
        // the followed landing removed.
        let earlier = snap.version.as_deref() != Some(version.as_str());
        let Ok(value) = hold::publish_past_open_tasks(state, &call.place, &call.aigit) else {
            return Landing::Missed;
        };
        *snap = Snapshot::from(&value);
        refresh(state, &call.place, &call.aigit, snap);
        if snap.missed_landing.is_some() {
            return Landing::Missed;
        }
        match snap.version.clone() {
            Some(v) if !earlier => version = v,
            _ => return Landing::Nothing,
        }
    }
    let version = version.as_str();
    let landing = land(
        locked,
        &call.place,
        &call.aigit,
        snap,
        version,
        subject,
        ask,
    );
    if landing == Landing::CheckFailed {
        hang_check_failed_note(call, &mut locked.state, version);
    }
    landing
}

fn describe(
    state: &DirState,
    place: &Place,
    snap: &Snapshot,
    subject: Option<&str>,
) -> (String, Option<i64>) {
    let (mut message, files) = match subject
        .map(str::to_owned)
        .or_else(|| record::unlanded_branch_subject(state, place, snap))
    {
        Some(title) => (title, None),
        None => {
            // Ask the center to append up to three changed file names.
            let name = place.root.file_name().unwrap_or_default().to_string_lossy();
            (name.into_owned(), Some(3))
        }
    };
    if let Some(line) = texts::unverified_line(&state.landing.unverified) {
        message.push_str("\n\n");
        message.push_str(&line);
    }
    (message, files)
}

/// Ask to land `version` of the directory's change.
pub(super) fn land(
    locked: &mut Locked,
    place: &Place,
    aigit: &Client,
    snap: &mut Snapshot,
    version: &str,
    subject: Option<&str>,
    ask: Ask,
) -> Landing {
    let state = &mut locked.state;
    if !ask.past_open_task() && hold::has_open_task(state, now()) {
        return Landing::Held;
    }
    let Some(change) = snap.change.clone() else {
        return Landing::Nothing;
    };
    if snap.missed_landing.is_some() {
        return Landing::Missed;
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
    if !ask.past_failed_check() && !pending_commit && state.landing.has_failed_checks() {
        return skip_if_unneeded(state, place, snap, version).unwrap_or_else(|| {
            state.landing.skipped_version = Some(version.to_owned());
            Landing::CheckFailed
        });
    }
    if conflict::blocked(state) {
        return Landing::Blocked;
    }
    if let Some(skipped) = skip_if_unneeded(state, place, snap, version) {
        return skipped;
    }
    if externally_held(aigit) {
        return Landing::Held;
    }
    state.landing.skipped_version = None;
    let result = request::submit(
        locked,
        place,
        aigit,
        snap,
        request::Target {
            change: &change,
            version,
            commit: ask == Ask::Commit,
        },
        |state, snap| describe(state, place, snap, subject),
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

fn externally_held(aigit: &Client) -> bool {
    let Ok(report) = aigit.json(&["hold", "--list"]) else {
        return false;
    };
    report["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| {
            item["until"].as_i64().is_some()
                && item["key"].as_str().is_some_and(|key| !hold::owns_key(key))
        })
}

fn skip_if_unneeded(
    state: &mut DirState,
    place: &Place,
    snap: &Snapshot,
    version: &str,
) -> Option<Landing> {
    if already_handled(snap, version) {
        if state.landing.skipped_version.as_deref() == Some(version) {
            state.landing.skipped_version = None;
        }
        return Some(Landing::Nothing);
    }
    if same_as_main(state, place, snap, version) {
        state::clear_progress(state);
        return Some(Landing::SameAsMain);
    }
    None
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

/// Hang a once-only plain note on the files of `version` when auto-landing is
/// skipped due to a prior failed check. Never repeats once already spoken.
fn hang_check_failed_note(call: &Call, state: &mut DirState, version: &str) {
    if let Some(existing) = state.note(CORE, CHECK_FAILED_NOTE)
        && existing.finished()
    {
        return;
    }
    let files = outcome::version_files_at(&call.place, version);
    if files.is_empty() {
        return;
    }
    if let Some(i) = state.find(CORE, CHECK_FAILED_NOTE) {
        let note = &mut state.inbox.notes[i];
        for f in files {
            if !note.paths.contains(&f) {
                note.paths.push(f);
            }
        }
        return;
    }
    let mut note = Note::new(
        state.responsible(&files),
        CORE,
        CHECK_FAILED_NOTE,
        false,
        files,
        texts::CHECK_FAILED_NO_AUTO_LAND.to_string(),
    );
    note.keep = true;
    note.once = true;
    state.put(note, false);
}

/// Wait once. The boundary reads the current directory snapshot after relocking.
pub(in crate::core) fn wait(aigit: &Client, entry: i64, limit: Duration) {
    let timeout = if limit.is_zero() {
        0
    } else {
        limit.as_secs().max(1)
    };
    let _ = aigit.queue_wait(entry, timeout, true);
}
