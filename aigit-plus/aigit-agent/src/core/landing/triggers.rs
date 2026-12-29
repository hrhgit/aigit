//! Unified landing gate (`may_land`), after-tool triggers (clean commit,
//! passing check, Signal 4 new area, Signal 5 idle steps), task-update
//! deferred landing, and turn-end landing coordination.
//!
//! All six landing triggers (commit, turn end, passing check, new area, idle
//! steps, plus any unblocked retry when main moves) share `may_land` and
//! `decide::land_version` -> `decide::land`. While a background task is open in
//! the directory (`hold::has_open_task`) only commits land, and turn ends when the
//! open tasks are the ending agent's own; a check that passed then lands when the last open task ends.

use super::CompilerHint;
use super::decide::{Ask, Landing, land_version, land_with_subject};
use super::inherited::Failure;
use super::outcome;
use super::request;
use super::state as landing_state;
use crate::contract::{HookEvent, Moment, Tool};
use crate::core::agents::ActorRole;
use crate::core::area::{self, is_new_area};
use crate::core::check_cmd::{self, CheckRun};
use crate::core::config::Config;
use crate::core::delivery::note::CORE;
use crate::core::delivery::refresh::refresh;
use crate::core::delivery::turn::mark_due_next_turn;
use crate::core::hold;
use crate::core::hook::Call;
use crate::core::record::{self, Step};
use crate::core::run::now;
use crate::core::snapshot::{LandingView, Snapshot};
use crate::core::state::{DirState, Locked};

/// Turn-end landing outcome returned to `turn.rs` so turn-end orchestration
/// does not match internal `Landing` variants or inspect queue entries directly.
pub(in crate::core) struct TurnEndLanding {
    pub(in crate::core) wait_entry: Option<i64>,
    pub(in crate::core) settle_view: Option<LandingView>,
}

/// Single landing gate shared by every landing entry point (`AfterTool`,
/// `TaskUpdate`, and `TurnEnd`). Every actor gets the same gate. The actor
/// role carries identity metadata only and does not impose a hierarchy.
fn may_land(actor: &ActorRole, event: &HookEvent) -> bool {
    let _ = actor;
    matches!(
        event.moment,
        Moment::AfterTool | Moment::TaskUpdate { .. } | Moment::TurnEnd
    )
}

/// Evaluate turn-end landing once `turn.rs` has updated holds and published
/// `snap`. Computes any active kernel entry to wait on from the post-landing
/// snapshot so catch-up updates never leave a stale entry id.
pub(in crate::core) fn at_turn_end(
    call: &Call,
    locked: &mut Locked,
    actor: &ActorRole,
    snap: &mut Snapshot,
    should_land: bool,
    can_continue: bool,
) -> TurnEndLanding {
    let allowed = may_land(actor, call.event);
    // Another agent's open task means its work here is half done, and its own
    // turn end follows.
    let (ActorRole::Lead { id, .. } | ActorRole::Helper(id)) = actor;
    let ask = if hold::has_open_task_outside(&locked.state, id, now()) {
        Ask::Timing
    } else {
        Ask::TurnEnd
    };
    let (wait_entry, skip_settle) = if should_land && allowed && snap.version.is_some() {
        match land_with_subject(call, locked, snap, None, ask) {
            Landing::Asked(entry) => (Some(entry), false),
            Landing::Nothing | Landing::CheckFailed => (active_entry_for_current(snap), false),
            Landing::Held if super::active_rejection(&snap.landing_view()).is_some() => {
                (None, false)
            }
            Landing::SameAsMain | Landing::Held | Landing::Unconfirmed => (None, true),
            Landing::Done | Landing::Refused | Landing::Missed | Landing::Blocked => (None, false),
        }
    } else if can_continue {
        (active_entry_for_current(snap), false)
    } else {
        (None, false)
    };
    let settle_view = if wait_entry.is_none() && !skip_settle {
        Some(snap.landing_view())
    } else {
        None
    };
    TurnEndLanding {
        wait_entry,
        settle_view,
    }
}

fn active_entry_for_current(snap: &Snapshot) -> Option<i64> {
    snap.last_entry
        .as_ref()
        .filter(|e| e.is_active_landing() && snap.version.as_ref() == Some(&e.version))
        .map(|e| e.entry)
}

/// Evaluate after-tool landing triggers:
/// - Signal 4 (new area): lands `step.before` before counting the new writes;
/// - Signal 1 (clean commit): boundary; lands immediately and settles active rejection;
/// - Signal 3 (passing check): updates `checked_version` and lands immediately, or,
///   when another background task was still open, at the hook that closes the
///   last one (`freed`); a failing check clears `checked_version`;
/// - Signal 5 (idle steps): lands current version once `idle_steps >= idleSteps`.
///
/// Returns whether a clean commit boundary was handled (W28) and any candidate
/// for a same-tool compiler note.
#[allow(clippy::too_many_arguments)]
pub(in crate::core) fn after_tool<'a>(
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
) -> (bool, Option<CompilerHint>) {
    let state = &mut locked.state;
    let tool_key = hold::tool_key(agent, tool.id.as_deref());
    let (start_ver, start_head, review_start) = if tool.background == Some(true) {
        (None, None, None)
    } else {
        (
            state.landing.take_check_start(&tool_key),
            state.landing.take_tool_head(&tool_key),
            state.landing.review_starts.remove(&tool_key),
        )
    };
    let allowed = may_land(actor, call.event)
        && !tool
            .command
            .as_deref()
            .is_some_and(check_cmd::is_public_check);
    let completed = completed_check(call, state, tool, &tool_key, step, || &config().checks);
    let check = completed.as_ref().map(|(run, _)| run);
    let compiler_hint = completed.as_ref().and_then(|(run, unit)| {
        if tool.ok != Some(false) || !run.failure_proven {
            return None;
        }
        CompilerHint::capture(
            call,
            tool,
            step,
            unit.as_ref(),
            start_ver.as_deref(),
            start_head.as_deref(),
        )
    });
    let review = (|| {
        let (run, unit) = completed.as_ref()?;
        let current = step.snapshot.as_ref().or(snap.as_ref())?;
        if tool.ok != Some(false)
            || !run.failure_proven
            || start_ver.is_none()
            || current.version != start_ver
        {
            return None;
        }
        Failure::capture(call, tool, current, unit.as_ref(), review_start?)
    })();
    let failed_check = update_check_outcome(
        state,
        tool,
        step,
        snap.as_ref(),
        start_ver.as_deref(),
        check,
        review.as_ref(),
    );

    if snap.is_none() {
        *snap = step.snapshot.clone();
    }
    let area = allowed && should_land_new_area(state, agent, step);
    let mut blocked = false;
    if area && let (Some(before), Some(cur_snap)) = (step.before.as_deref(), snap.as_mut()) {
        blocked =
            land_version(call, locked, cur_snap, before, None, Ask::Timing) == Landing::Blocked;
    }

    let state = &mut locked.state;
    count_step(state, agent, step);

    let mut check_due = false;
    if !failed_check && let Some(cur_snap) = step.snapshot.as_ref().filter(|_| !blocked) {
        if allowed && is_verified_check(tool, step, cur_snap, start_ver.as_deref(), check) {
            state.landing.checked_version = cur_snap.version.clone();
            check_due = cur_snap.version.is_some();
        } else if step.touched || !step.files.is_empty() {
            state.landing.checked_version = None;
        }
    }
    check_due |= freed && state.landing.checked_version.is_some();

    if !allowed || blocked {
        return (false, compiler_hint);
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
        let landing = land_with_subject(call, locked, land_snap, Some(&subject), Ask::Commit);
        let state = &mut locked.state;
        if !landing.waits()
            && let Some(h) = land_snap.head.as_deref().or(head)
        {
            state.landing.last_commit_head = Some(h.to_string());
        }
        return (
            settle_commit_boundary(call, state, land_snap, landing),
            compiler_hint,
        );
    }

    if check_due && land_checked_version(call, locked, snap) {
        return (false, compiler_hint);
    }

    if !failed_check && !area {
        maybe_land_idle(call, locked, snap, config);
    }
    (false, compiler_hint)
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
    check: Option<&CheckRun>,
    review: Option<&Failure>,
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
        if step.snapshot.is_some() {
            for scope in &check.passed_scopes {
                landing_state::clear_check_kind(state, scope);
            }
        }
        if check.failure_proven {
            let cur_snap = step.snapshot.as_ref().or(snap);
            let has_change = cur_snap.map_or(state.repo.change.is_some(), |s| s.change.is_some());
            if has_change {
                let last_landed = cur_snap
                    .and_then(|s| s.last_landed.as_ref())
                    .map(|ll| ll.version.as_str());
                for scope in &check.scopes {
                    state.landing.mark_check_failed(scope, last_landed, review);
                    if !state.landing.review.contains_key(scope) {
                        state.withdraw(CORE, &super::inherited::review_key(scope));
                    }
                }
            }
        }
        return true;
    }
    if tool.ok == Some(true) && step.snapshot.is_some() {
        for kind in &check.scopes {
            landing_state::clear_check_kind(state, kind);
        }
    }
    false
}

/// Land a pending `checked_version` (or resume an unconfirmed request) when a
/// `TaskUpdate` (`manage_task`) closes the directory's last open background task.
pub(in crate::core) fn on_task_update_freed(call: &Call, locked: &mut Locked, actor: &ActorRole) {
    if !may_land(actor, call.event) {
        return;
    }
    let mut snap = None;
    let handled = locked.state.landing.checked_version.is_some()
        && land_checked_version(call, locked, &mut snap);
    if !handled {
        resume_pending(call, locked, &mut snap);
    }
    if let Some(snap) = &snap {
        record::observe(&mut locked.state, snap, snap.head.clone());
    }
}

/// Land `checked_version` if it still matches the current directory version.
/// Clears stale `checked_version` when a newer version is observed, returning
/// `false` so callers may fall through to pending recovery or idle landing.
fn land_checked_version(call: &Call, locked: &mut Locked, snap: &mut Option<Snapshot>) -> bool {
    ensure_snapshot(call, &mut locked.state, snap);
    let Some(land_snap) = snap.as_mut() else {
        return false;
    };
    if land_snap.version.is_none() || land_snap.version != locked.state.landing.checked_version {
        locked.state.landing.checked_version = None;
        return false;
    }
    if !land_with_subject(call, locked, land_snap, None, Ask::Timing).waits() {
        locked.state.landing.checked_version = None;
    }
    true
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
    request::report_boundary(state);
    let view = land_snap.landing_view();
    if !matches!(
        landing,
        Landing::Asked(_) | Landing::SameAsMain | Landing::Unconfirmed
    ) {
        outcome::settle_boundary(state, &call.place, &view, true);
    }
    mark_due_next_turn(state, |w| w.from == CORE, false);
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
    ensure_snapshot(call, state, snap);
    if let Some(cur_snap) = snap.as_mut() {
        if cur_snap.version.is_some() {
            if land_with_subject(call, locked, cur_snap, None, Ask::Timing) == Landing::Held {
                return;
            }
        } else {
            state.landing.clear_batch();
        }
    }
    locked.state.landing.idle_steps = 0;
}

/// Only a lead hook without a newer signal may retry. Do not publish again or
/// catch up to a different target on behalf of an interrupted request.
fn resume_pending(call: &Call, locked: &mut Locked, snap: &mut Option<Snapshot>) {
    let Some(commit) = locked.state.landing.pending.as_ref().map(|p| p.commit) else {
        return;
    };
    let ask = if commit { Ask::Commit } else { Ask::Timing };
    if ask == Ask::Timing && hold::has_open_task(&locked.state, now()) {
        return;
    }
    ensure_snapshot(call, &mut locked.state, snap);
    if let Some(snap) = snap
        && snap.missed_landing.is_none()
        && let Some(pending) = locked.state.landing.pending.clone()
    {
        land_version(call, locked, snap, &pending.version, None, ask);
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

fn completed_check<'a>(
    call: &Call,
    state: &mut DirState,
    tool: &Tool,
    tool_key: &str,
    step: &Step,
    checks: impl FnOnce() -> &'a [String],
) -> Option<(CheckRun, Option<super::local::Unit>)> {
    if tool.command.as_deref().is_some_and(check_cmd::is_local) {
        return super::local::result(state, &call.place, tool, tool_key, step);
    }
    let mut run = analyze_tool_check(tool, checks)?;
    if !crate::core::place::same_dir(&call.place.cwd, &call.place.root) {
        let cwd = call.place.cwd.to_string_lossy();
        let hash = aigit_plugin_kit::util::fnv1a64(cwd.as_bytes());
        for key in &mut run.scopes {
            key.push_str(&format!(" @{hash:016x}"));
        }
    }
    Some((run, None))
}

/// Parse `tool.command` once when `tool` completed in the foreground with a
/// known exit status (`Some(true)` or `Some(false)`).
fn analyze_tool_check<'a>(tool: &Tool, checks: impl FnOnce() -> &'a [String]) -> Option<CheckRun> {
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
    check: Option<&CheckRun>,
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
#[path = "triggers_tests.rs"]
mod tests;
