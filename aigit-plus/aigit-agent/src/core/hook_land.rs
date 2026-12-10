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
use super::config::Config;
use super::deliver::refresh;
use super::hold;
use super::hook::Call;
use super::note::{CORE, Note};
use super::outcome;
use super::record::{self, Step};
use super::run::now;
use super::snapshot::Snapshot;
use super::state::DirState;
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
/// Returns paths of any newly hung/unfinished boundary `land-failed` todo so
/// `deliver::say_read` delivers it on the commit tool call itself.
#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_land_after_tool<'a>(
    call: &Call,
    state: &mut DirState,
    actor: &ActorRole,
    agent: &str,
    tool: &Tool,
    step: &Step,
    prev_agent_head: Option<&str>,
    head: Option<&str>,
    snap: &mut Option<Snapshot>,
    freed: bool,
    config: impl Fn() -> &'a Config,
) -> Vec<String> {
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
    let failed_check = update_check_outcome(
        state,
        tool,
        step,
        snap.as_ref(),
        start_ver.as_deref(),
        || &config().checks,
    );

    let mut blocked = false;
    if allowed
        && should_land_new_area(state, agent, step)
        && let (Some(before), Some(cur_snap)) = (step.before.as_deref(), snap.as_ref())
    {
        blocked = land_version(call, state, cur_snap, before, None, false) == Landing::Blocked;
    }

    count_step(state, agent, step);

    let mut check_due = false;
    if !failed_check && let Some(cur_snap) = step.snapshot.as_ref().filter(|_| !blocked) {
        if allowed
            && is_verified_check(tool, step, cur_snap, start_ver.as_deref(), || {
                &config().checks
            })
        {
            state.landing.checked_version = cur_snap.version.clone();
            check_due = cur_snap.version.is_some();
        } else if step.touched || !step.files.is_empty() {
            state.landing.checked_version = None;
        }
    }
    check_due |= freed && state.landing.checked_version.is_some();

    if !allowed || blocked {
        return Vec::new();
    }

    if let Some(subject) = commit_subject(
        call,
        state,
        tool,
        step,
        start_head.as_deref().or(prev_agent_head),
        state.landing.last_commit_head.as_deref(),
        head,
    ) && let Some(land_snap) = snap.as_ref().or(step.snapshot.as_ref())
    {
        let landing = land_with_subject(call, state, land_snap, Some(&subject), true);
        if landing != Landing::Held
            && let Some(h) = head
        {
            state.landing.last_commit_head = Some(h.to_string());
        }
        return settle_commit_boundary(call, state, land_snap, landing);
    }

    if check_due {
        land_checked_version(call, state, snap);
        return Vec::new();
    }

    if !failed_check {
        maybe_land_idle(call, state, snap, config);
    }
    Vec::new()
}

/// Update `check_failed` / `checked_version` / `idle_steps` from a completed
/// check command (`AfterTool`). Returns whether `tool` was a failed check.
fn update_check_outcome<'a>(
    state: &mut DirState,
    tool: &Tool,
    step: &Step,
    snap: Option<&Snapshot>,
    start_ver: Option<&str>,
    checks: impl Fn() -> &'a [String],
) -> bool {
    if let Some(kind) = failed_check(tool, &checks) {
        state.landing.checked_version = None;
        state.landing.idle_steps = 0;
        let cur_snap = step.snapshot.as_ref().or(snap);
        let has_change = cur_snap.map_or(state.repo.change.is_some(), |s| s.change.is_some());
        if has_change {
            let last_landed = cur_snap
                .and_then(|s| s.last_landed.as_ref())
                .map(|ll| ll.version.as_str());
            state.landing.mark_check_failed(kind, last_landed);
        }
        return true;
    }
    if let Some(kind) = passed_check(tool, step, start_ver, &checks) {
        state.clear_check_kind(kind);
    }
    false
}

/// Land a pending `checked_version` when a `TaskUpdate` (`manage_task`) closes
/// the directory's last open background task.
pub(super) fn maybe_land_checked_on_task_update(
    call: &Call,
    state: &mut DirState,
    actor: &ActorRole,
) {
    if !may_land(actor, call.event) || state.landing.checked_version.is_none() {
        return;
    }
    let mut snap = None;
    land_checked_version(call, state, &mut snap);
    if let Some(snap) = &snap {
        let head = record::head_of(&call.place, snap);
        record::observe(state, snap, head);
    }
}

fn land_checked_version(call: &Call, state: &mut DirState, snap: &mut Option<Snapshot>) {
    ensure_snapshot(call, state, snap);
    if let Some(land_snap) = snap.as_ref()
        && land_snap.version.is_some()
        && land_snap.version == state.landing.checked_version
        && land_with_subject(call, state, land_snap, None, false) != Landing::Held
    {
        state.landing.checked_version = None;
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
) -> Vec<String> {
    if matches!(
        landing,
        Landing::Asked(_) | Landing::SameAsMain | Landing::Held
    ) {
        return Vec::new();
    }
    let view = land_snap.landing_view();
    settle_boundary(call, state, &view, true);
    let Some(entry) = outcome::active_rejection(&view) else {
        return Vec::new();
    };
    if entry.is_infra() {
        return Vec::new();
    }
    state
        .note(CORE, &outcome::land_failed_key(entry.entry))
        .filter(|w| !w.finished())
        .map(|w| w.paths.clone())
        .unwrap_or_default()
}

fn maybe_land_idle<'a>(
    call: &Call,
    state: &mut DirState,
    snap: &mut Option<Snapshot>,
    config: impl Fn() -> &'a Config,
) {
    if state.landing.batch.is_empty()
        || state.landing.idle_steps == 0
        || state.landing.idle_steps < config().idle_steps
        || hold::has_open_task(state, now())
    {
        return;
    }
    state.landing.idle_steps = 0;
    ensure_snapshot(call, state, snap);
    if let Some(cur_snap) = snap.as_ref() {
        if cur_snap.version.is_some() {
            land_with_subject(call, state, cur_snap, None, false);
        } else {
            state.landing.clear_batch();
        }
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

/// Ask to land the version of this moment (turn end).
pub fn land_now(call: &Call, state: &mut DirState, snap: &Snapshot) -> Landing {
    land_with_subject(call, state, snap, None, false)
}

fn land_with_subject(
    call: &Call,
    state: &mut DirState,
    snap: &Snapshot,
    subject: Option<&str>,
    allow_after_failed_check: bool,
) -> Landing {
    let Some(version) = snap.version.as_deref() else {
        return Landing::Nothing;
    };
    land_version(
        call,
        state,
        snap,
        version,
        subject,
        allow_after_failed_check,
    )
}

fn land_version(
    call: &Call,
    state: &mut DirState,
    snap: &Snapshot,
    version: &str,
    subject: Option<&str>,
    allow_after_failed_check: bool,
) -> Landing {
    if hold::has_open_task(state, now()) {
        return Landing::Held;
    }
    let (place, aigit) = (&call.place, &call.aigit);
    let (message, use_files_summary) = if let Some(commit_subject) = subject {
        (commit_subject.to_string(), false)
    } else if let Some(branch_msg) = record::unlanded_branch_subject(state, place, snap) {
        (branch_msg, false)
    } else {
        let name = place.root.file_name().unwrap_or_default().to_string_lossy();
        (name.to_string(), true)
    };
    let landing = timing::land(
        state,
        place,
        aigit,
        snap,
        version,
        &message,
        use_files_summary,
        allow_after_failed_check,
    );
    if landing == Landing::CheckFailed {
        hang_check_failed_note(call, state, version);
    }
    if matches!(landing, Landing::Asked(_)) {
        state.landing.clear_batch();
        state.landing.idle_steps = 0;
        if state.landing.checked_version.as_deref() == Some(version) {
            state.landing.checked_version = None;
        }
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

/// Return the check prefix when `tool` is a check command that ran to completion and failed.
fn failed_check<'a>(tool: &Tool, checks: impl FnOnce() -> &'a [String]) -> Option<&'a str> {
    if tool.ok != Some(false) || tool.background == Some(true) {
        return None;
    }
    tool.command
        .as_deref()
        .and_then(|c| timing::is_check_lazy(c, checks))
}

/// Return the check prefix when `tool` is a check command that ran to completion
/// and passed on the current version (excluding stale background checks superseded
/// by another step's edits while running).
fn passed_check<'a>(
    tool: &Tool,
    step: &Step,
    start_ver: Option<&str>,
    checks: impl FnOnce() -> &'a [String],
) -> Option<&'a str> {
    if tool.ok != Some(true) || tool.background == Some(true) || step.snapshot.is_none() {
        return None;
    }
    let cur_ver = step.snapshot.as_ref().and_then(|s| s.version.as_deref());
    let stale_bg = match (start_ver, cur_ver) {
        (Some(sv), Some(cv)) if sv != cv => {
            !step.touched && !(step.catch_up_only && step.before.as_deref() == Some(sv))
        }
        _ => false,
    };
    if stale_bg {
        return None;
    }
    tool.command
        .as_deref()
        .and_then(|c| timing::is_check_lazy(c, checks))
}

/// Whether `tool` verified the current version:
/// 1. Foreground shell tool that entered `BeforeTool` (`start_ver` captured);
/// 2. Check command (`is_check_lazy`);
/// 3. Succeeded (`ok == Some(true)`);
/// 4. Version unchanged from `BeforeTool` (allowing pure catch-up base bump whose
///    predecessor `step.before` equals `start_ver` and changed zero user files).
fn is_verified_check<'a>(
    tool: &Tool,
    step: &Step,
    snap: &Snapshot,
    start_ver: Option<&str>,
    checks: impl FnOnce() -> &'a [String],
) -> bool {
    let Some(sv) = start_ver else {
        return false;
    };
    if tool.background == Some(true) || tool.ok != Some(true) {
        return false;
    }
    let version_unchanged = match snap.version.as_deref() {
        Some(cv) if cv == sv => true,
        Some(_) if step.catch_up_only && step.before.as_deref() == Some(sv) => true,
        _ => false,
    };
    version_unchanged
        && tool
            .command
            .as_deref()
            .and_then(|c| timing::is_check_lazy(c, checks))
            .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_tool(background: bool) -> Tool {
        Tool {
            name: "Bash".into(),
            id: Some("t1".into()),
            writes: None,
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: Some("cargo test".into()),
            ok: Some(true),
            background: Some(background),
            task_id: None,
        }
    }

    #[test]
    fn verified_check_requires_before_tool_snapshot_and_unchanged_version() {
        let snap = Snapshot {
            version: Some("v1".into()),
            ..Snapshot::default()
        };
        let step = Step::default();
        assert!(!is_verified_check(
            &sample_tool(false),
            &step,
            &snap,
            None,
            || &[]
        ));
        assert!(!is_verified_check(
            &sample_tool(true),
            &step,
            &snap,
            Some("v1"),
            || &[]
        ));
        // Concurrent write produced v2 != start_ver v1 -> not verified.
        let snap_v2 = Snapshot {
            version: Some("v2".into()),
            ..Snapshot::default()
        };
        assert!(!is_verified_check(
            &sample_tool(false),
            &step,
            &snap_v2,
            Some("v1"),
            || &[]
        ));
        assert!(is_verified_check(
            &sample_tool(false),
            &step,
            &snap,
            Some("v1"),
            || &[]
        ));
        let catch_up_step = Step {
            before: Some("v1".into()),
            catch_up_only: true,
            ..Step::default()
        };
        assert!(is_verified_check(
            &sample_tool(false),
            &catch_up_step,
            &snap_v2,
            Some("v1"),
            || &[]
        ));
    }

    #[test]
    fn may_land_blocks_helper_at_all_moments() {
        let helper = ActorRole::Helper("sub-1".into());
        let lead = ActorRole::Lead {
            id: String::new(),
            is_subagent: false,
        };
        for moment in [Moment::AfterTool, Moment::TurnEnd] {
            let ev = HookEvent {
                host: "claude".into(),
                moment,
                hook_name: "PostToolUse".into(),
                session: Some("s1".into()),
                subagent: None,
                cwd: None,
                tool: None,
                turn_end: None,
                raw: json!({}),
            };
            assert!(!may_land(&helper, &ev));
            assert!(may_land(&lead, &ev));
        }
    }
}
