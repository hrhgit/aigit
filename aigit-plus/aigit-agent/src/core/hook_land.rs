//! Unified landing gate (`may_land`), after-tool triggers (clean commit,
//! passing check, Signal 4 new area, Signal 5 idle steps), and unified landing
//! message resolution (#97).
//!
//! All six landing triggers (commit, turn end, passing check, new area, idle
//! steps, plus any unblocked retry when main moves) share `may_land` and
//! `land_version` -> `timing::land`. While a background task is open in the
//! directory (`hold::has_open_task`) nothing lands; a check that passed then
//! lands when the last open task ends.

use super::agents::ActorRole;
use super::area::{self, is_new_area};
use super::check_cmd::{self, CheckRun};
use super::config::Config;
use super::deliver::refresh;
use super::hold;
use super::hook::Call;
use super::landing_request;
use super::note::{CORE, Note};
use super::outcome;
use super::record::{self, Step};
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{DirState, Locked};
use super::texts;
use super::timing::{self, Landing};
use super::turn_wait::settle_boundary;
use crate::contract::{HookEvent, Moment, Tool};

/// Key of the once-only plain note hung when a failed check blocks auto-landing.
pub const CHECK_FAILED_NOTE: &str = "check-failed";

/// Single landing gate shared by every landing entry point (`AfterTool`,
/// `TaskUpdate`, and `TurnEnd`): a shared-directory subagent (`Helper`) can
/// never land anywhere.
pub fn may_land(actor: &ActorRole, event: &HookEvent) -> bool {
    match actor {
        ActorRole::Helper(_) => false,
        ActorRole::Lead { .. } => matches!(
            event.moment,
            Moment::AfterTool | Moment::TaskUpdate { .. } | Moment::TurnEnd
        ),
    }
}

/// Evaluate after-tool landing triggers:
/// - Signal 4 (new area): lands `step.before` before counting the new writes;
/// - Signal 1 (clean commit): boundary; lands immediately and settles active rejection;
/// - Signal 3 (passing check): updates `checked_version` and lands immediately, or,
///   when another background task was still open, at the hook that closes the
///   last one (`freed`); a failing check clears `checked_version`;
/// - Signal 5 (idle steps): lands current version once `idle_steps >= idleSteps`.
///
/// Returns whether a clean commit boundary was handled on this tool call (W28).
#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_land_after_tool<'a>(
    call: &Call,
    locked: &mut Locked,
    actor: &ActorRole,
    agent: &str,
    tool: &Tool,
    step: &Step,
    prev_agent_head: Option<&str>,
    head: Option<&str>,
    snap: &mut Option<Snapshot>,
    freed: bool,
    config: impl Fn() -> &'a Config,
) -> bool {
    let state = &mut locked.state;
    let tool_key = hold::tool_key(agent, tool.id.as_deref());
    let (start_ver, start_head) = if tool.background == Some(true) {
        (None, None)
    } else {
        (
            state.landing.take_check_start(&tool_key),
            state.landing.take_tool_head(&tool_key),
        )
    };
    let allowed = may_land(actor, call.event);
    let check = analyze_tool_check(tool, || &config().checks);
    let failed_check = update_check_outcome(
        state,
        tool,
        step,
        snap.as_ref(),
        start_ver.as_deref(),
        check.as_ref(),
    );

    if snap.is_none() {
        *snap = step.snapshot.clone();
    }
    let area = allowed && should_land_new_area(state, agent, step);
    let mut blocked = false;
    if area && let (Some(before), Some(cur_snap)) = (step.before.as_deref(), snap.as_mut()) {
        blocked = land_version(call, locked, cur_snap, before, None, false) == Landing::Blocked;
    }

    let state = &mut locked.state;
    count_step(state, agent, step);

    let mut check_due = false;
    if !failed_check && let Some(cur_snap) = step.snapshot.as_ref().filter(|_| !blocked) {
        if allowed && is_verified_check(tool, step, cur_snap, start_ver.as_deref(), check.as_ref())
        {
            state.landing.checked_version = cur_snap.version.clone();
            check_due = cur_snap.version.is_some();
        } else if step.touched || !step.files.is_empty() {
            state.landing.checked_version = None;
        }
    }
    check_due |= freed && state.landing.checked_version.is_some();

    if !allowed || blocked {
        return false;
    }

    if let Some(subject) = commit_subject(
        call,
        state,
        tool,
        step,
        start_head.as_deref().or(prev_agent_head),
        state.landing.last_commit_head.as_deref(),
        head,
    ) && let Some(land_snap) = snap.as_mut()
    {
        let landing = land_with_subject(call, locked, land_snap, Some(&subject), true);
        let state = &mut locked.state;
        if !landing.waits()
            && let Some(h) = land_snap.head.as_deref().or(head)
        {
            state.landing.last_commit_head = Some(h.to_string());
        }
        return settle_commit_boundary(call, state, land_snap, landing);
    }

    if check_due {
        land_checked_version(call, locked, snap);
        return false;
    }

    if !failed_check && !area {
        maybe_land_idle(call, locked, snap, config);
    }
    false
}

/// Update `check_failed` / `checked_version` / `idle_steps` from a completed
/// check command (`AfterTool`). Returns whether `tool` was a non-stale failed
/// check (either a proved single check kind or an ambiguous compound failure).
fn update_check_outcome(
    state: &mut DirState,
    tool: &Tool,
    step: &Step,
    snap: Option<&Snapshot>,
    start_ver: Option<&str>,
    check: Option<&CheckRun<'_>>,
) -> bool {
    let Some(check) = check else {
        return false;
    };
    if !matches_check_version(state, step, snap, start_ver) {
        return false;
    }
    if tool.ok == Some(false) {
        state.landing.checked_version = None;
        state.landing.idle_steps = 0;
        if let Some(kind) = check.on_fail {
            let cur_snap = step.snapshot.as_ref().or(snap);
            let has_change = cur_snap.map_or(state.repo.change.is_some(), |s| s.change.is_some());
            if has_change {
                let last_landed = cur_snap
                    .and_then(|s| s.last_landed.as_ref())
                    .map(|ll| ll.version.as_str());
                state.landing.mark_check_failed(kind, last_landed);
            }
        }
        return true;
    }
    if tool.ok == Some(true) && step.snapshot.is_some() {
        for kind in &check.on_pass {
            state.clear_check_kind(kind);
        }
    }
    false
}

/// Land a pending `checked_version` when a `TaskUpdate` (`manage_task`) closes
/// the directory's last open background task.
pub(super) fn maybe_land_checked_on_task_update(
    call: &Call,
    locked: &mut Locked,
    actor: &ActorRole,
) {
    if !may_land(actor, call.event) {
        return;
    }
    let mut snap = None;
    if locked.state.landing.checked_version.is_some() {
        land_checked_version(call, locked, &mut snap);
    } else {
        resume_pending(call, locked, &mut snap);
    }
    if let Some(snap) = &snap {
        record::observe(&mut locked.state, snap, snap.head.clone());
    }
}

fn land_checked_version(call: &Call, locked: &mut Locked, snap: &mut Option<Snapshot>) {
    ensure_snapshot(call, &mut locked.state, snap);
    if let Some(land_snap) = snap.as_mut()
        && land_snap.version.is_some()
        && land_snap.version == locked.state.landing.checked_version
        && !land_with_subject(call, locked, land_snap, None, false).waits()
    {
        locked.state.landing.checked_version = None;
    }
}

fn should_land_new_area(state: &DirState, agent: &str, step: &Step) -> bool {
    if state.landing.batch.is_empty() || state.landing.same_model_step(agent) {
        return false;
    }
    let mut non_test = step
        .writes
        .iter()
        .filter(|w| area::kind(w) != area::Kind::Test)
        .peekable();
    non_test.peek().is_some() && non_test.all(|w| is_new_area(&state.landing.batch, w))
}

fn commit_subject(
    call: &Call,
    state: &DirState,
    tool: &Tool,
    step: &Step,
    prev_head: Option<&str>,
    handled_head: Option<&str>,
    head: Option<&str>,
) -> Option<String> {
    if tool.background == Some(true) {
        return None;
    }
    let cur_snap = step.snapshot.as_ref()?;
    record::committed_subject(
        state,
        prev_head,
        handled_head,
        &call.place,
        cur_snap,
        head,
        tool.writes.is_none(),
    )
}

fn settle_commit_boundary(
    call: &Call,
    state: &mut DirState,
    land_snap: &Snapshot,
    landing: Landing,
) -> bool {
    if landing == Landing::Held {
        return false;
    }
    landing_request::report_boundary(state);
    let view = land_snap.landing_view();
    if !matches!(
        landing,
        Landing::Asked(_) | Landing::SameAsMain | Landing::Unconfirmed
    ) {
        settle_boundary(call, state, &view, true);
    }
    let has_main_conflict = state.repo.main_conflict.is_some();
    for w in &mut state.inbox.notes {
        let suppressed = has_main_conflict && outcome::is_conflict_land_failed(w);
        if w.from == CORE && w.todo && !w.finished() && !suppressed {
            w.due_next_turn = true;
        }
    }
    true
}

fn maybe_land_idle<'a>(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Option<Snapshot>,
    config: impl Fn() -> &'a Config,
) {
    let state = &mut locked.state;
    if state.landing.batch.is_empty()
        || state.landing.idle_steps == 0
        || state.landing.idle_steps < config().idle_steps
    {
        resume_pending(call, locked, snap);
        return;
    }
    if hold::has_open_task(state, now()) {
        return;
    }
    state.landing.idle_steps = 0;
    ensure_snapshot(call, state, snap);
    if let Some(cur_snap) = snap.as_mut() {
        if cur_snap.version.is_some() {
            land_with_subject(call, locked, cur_snap, None, false);
        } else {
            state.landing.clear_batch();
        }
    }
}

/// Only a lead hook without a newer signal may retry. Do not publish again or
/// catch up to a different target on behalf of an interrupted request.
fn resume_pending(call: &Call, locked: &mut Locked, snap: &mut Option<Snapshot>) {
    if locked.state.landing.pending.is_none() || hold::has_open_task(&locked.state, now()) {
        return;
    }
    ensure_snapshot(call, &mut locked.state, snap);
    if let Some(snap) = snap
        && snap.missed_landing.is_none()
        && let Some(pending) = locked.state.landing.pending.clone()
    {
        land_version(call, locked, snap, &pending.version, None, pending.commit);
    }
}

/// Fetch the directory's status when this step has no snapshot yet.
fn ensure_snapshot(call: &Call, state: &mut DirState, snap: &mut Option<Snapshot>) {
    if snap.is_some() {
        return;
    }
    *snap = call.aigit.status().ok().map(|v| Snapshot::from(&v));
    if let Some(fresh) = snap.as_ref() {
        refresh(state, &call.place, &call.aigit, fresh);
        record::switch(state, fresh);
    }
}

/// Count a step toward Signal 5 and add written files to the current batch.
fn count_step(state: &mut DirState, agent: &str, step: &Step) {
    if step.touched || !step.files.is_empty() {
        state.landing.idle_steps = 0;
    } else if !state.landing.batch.is_empty() {
        state.landing.idle_steps = state.landing.idle_steps.saturating_add(1);
    }
    if step.snapshot.as_ref().is_some_and(|s| s.change.is_none()) {
        state.landing.clear_batch();
        state.landing.idle_steps = 0;
        return;
    }
    for file in &step.files {
        if !state.landing.batch.contains(file) {
            state.landing.batch.push(file.clone());
        }
        if area::kind(file) != area::Kind::Test {
            state.landing.record_batch_step(agent);
        }
    }
}

/// Ask to land the version of this moment (turn end). `snap` becomes the
/// directory's status after following main when that had to come first.
pub fn land_now(call: &Call, locked: &mut Locked, snap: &mut Snapshot) -> Landing {
    land_with_subject(call, locked, snap, None, false)
}

fn land_with_subject(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Snapshot,
    subject: Option<&str>,
    allow_after_failed_check: bool,
) -> Landing {
    if hold::has_open_task(&locked.state, now()) {
        return Landing::Held;
    }
    let Some(version) = snap.version.clone() else {
        return Landing::Nothing;
    };
    land_version(
        call,
        locked,
        snap,
        &version,
        subject,
        allow_after_failed_check,
    )
}

/// Ask to land `version`. A landing of this directory that it has not
/// followed yet (`missed_landing`) is followed first (`publish --catch-up`);
/// `snap` then becomes the status after following, so callers record the new
/// `HEAD` and version instead of the ones from before. Only the directory's own
/// landing still not followed holds the moment back (`MissedLanding`); other
/// commits main brought in along the way land as usual with the new version.
fn land_version(
    call: &Call,
    locked: &mut Locked,
    snap: &mut Snapshot,
    version: &str,
    subject: Option<&str>,
    allow_after_failed_check: bool,
) -> Landing {
    let state = &mut locked.state;
    if hold::has_open_task(state, now()) {
        return Landing::Held;
    }
    let mut version = version.to_string();
    if snap.missed_landing.is_some() {
        // An area switch names an earlier version: after following it is no
        // longer the directory's content, and landing it would bring back what
        // the followed landing removed.
        let earlier = snap.version.as_deref() != Some(version.as_str());
        let Ok(value) = call.aigit.json(&["publish", "--catch-up"]) else {
            return Landing::MissedLanding;
        };
        *snap = Snapshot::from(&value);
        refresh(state, &call.place, &call.aigit, snap);
        if snap.missed_landing.is_some() {
            return Landing::MissedLanding;
        }
        match snap.version.clone() {
            Some(v) if !earlier => version = v,
            _ => return Landing::Nothing,
        }
    }
    let version = version.as_str();
    let (place, aigit) = (&call.place, &call.aigit);
    let landing = timing::land(
        locked,
        place,
        aigit,
        snap,
        version,
        allow_after_failed_check,
        |state, snap| {
            let title = subject
                .map(str::to_owned)
                .or_else(|| record::unlanded_branch_subject(state, place, snap));
            if let Some(title) = title {
                return (title, None);
            }
            // Ask the center to append up to three changed file names.
            let name = place.root.file_name().unwrap_or_default().to_string_lossy();
            (name.into_owned(), Some(3))
        },
    );
    if landing == Landing::CheckFailed {
        hang_check_failed_note(call, &mut locked.state, version);
    }
    landing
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
        CORE,
        CHECK_FAILED_NOTE,
        false,
        files,
        texts::CHECK_FAILED_NO_AUTO_LAND.to_string(),
    );
    note.keep = true;
    note.once = true;
    state.put(note, false);
    if let Some(i) = state.find(CORE, CHECK_FAILED_NOTE) {
        state.inbox.notes[i].due.clear();
        state.inbox.notes[i].set_due_tree(None);
    }
}

/// Parse `tool.command` once when `tool` completed in the foreground with a
/// known exit status (`Some(true)` or `Some(false)`).
fn analyze_tool_check<'a>(
    tool: &Tool,
    checks: impl FnOnce() -> &'a [String],
) -> Option<CheckRun<'a>> {
    if tool.background == Some(true) || tool.ok.is_none() {
        return None;
    }
    tool.command
        .as_deref()
        .and_then(|c| check_cmd::analyze_lazy(c, checks))
}

/// Whether a completed check command has a valid `BeforeTool` snapshot that
/// still applies to the current version (excluding calls missing `BeforeTool`,
/// calls whose `check_starts` entry was cleared across a change/session switch,
/// or background checks superseded by edits in between).
fn matches_check_version(
    state: &DirState,
    step: &Step,
    snap: Option<&Snapshot>,
    start_ver: Option<&str>,
) -> bool {
    let Some(sv) = start_ver else {
        return false;
    };
    let cur_snap = step.snapshot.as_ref().or(snap);
    let cur_ver = match cur_snap {
        Some(s) => s.version.as_deref(),
        None => state.repo.version.as_deref(),
    };
    if sv.is_empty() {
        if cur_ver.is_none() {
            return true;
        }
        return step.touched
            && step.before.is_none()
            && cur_snap.is_some_and(|s| s.version_seq == 1);
    }
    match cur_ver {
        Some(cv) if cv == sv => true,
        Some(_) => step.before.as_deref() == Some(sv) && (step.catch_up_only || step.touched),
        None => false,
    }
}

/// Whether `tool` verified the current version:
/// 1. Foreground shell tool that entered `BeforeTool` with an active version;
/// 2. Recognized check command (`check.is_some()`);
/// 3. Succeeded (`ok == Some(true)`);
/// 4. Version unchanged from `BeforeTool` (allowing pure catch-up base bump whose
///    predecessor `step.before` equals `start_ver` and changed zero user files).
fn is_verified_check(
    tool: &Tool,
    step: &Step,
    snap: &Snapshot,
    start_ver: Option<&str>,
    check: Option<&CheckRun<'_>>,
) -> bool {
    let Some(sv) = start_ver.filter(|s| !s.is_empty()) else {
        return false;
    };
    if tool.background == Some(true) || tool.ok != Some(true) || check.is_none() {
        return false;
    }
    match snap.version.as_deref() {
        Some(cv) if cv == sv => true,
        Some(_) if step.catch_up_only && step.before.as_deref() == Some(sv) => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "hook_land_tests.rs"]
mod tests;
