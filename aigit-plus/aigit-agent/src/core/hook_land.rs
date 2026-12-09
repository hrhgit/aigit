//! Explicit-boundary landing gate (`may_land`), after-tool verification and
//! clean-commit landing, and unified landing message resolution (#97).
//!
//! Only two boundaries trigger landing:
//! 1. Turn end (`turn.rs`): `TurnDisposition::Complete`, or `TurnDisposition::Unverified`
//!    when the current version matches `checked_version`.
//! 2. Clean agent commit (`AfterTool`): HEAD moved from this agent's previous
//!    admitted hook with a non-catch-up local commit and clean working tree.

use super::agents::ActorRole;
use super::config::Config;
use super::hold;
use super::hook::Call;
use super::record::{self, Step};
use super::run::now;
use super::snapshot::Snapshot;
use super::state::DirState;
use super::timing::{self, Landing};
use crate::contract::{HookEvent, Moment, Tool};

/// Single landing gate shared by every landing entry point (`AfterTool` and `TurnEnd`):
/// a shared-directory subagent (`Helper`) can never land anywhere.
pub fn may_land(actor: &ActorRole, event: &HookEvent) -> bool {
    match actor {
        ActorRole::Helper(_) => false,
        ActorRole::Lead { .. } => matches!(event.moment, Moment::AfterTool | Moment::TurnEnd),
    }
}

/// After a tool call:
/// 1. Update `checked_version` when a foreground check command enters via `BeforeTool`,
///    succeeds, and leaves the version unchanged (cleared on any write).
/// 2. Land when `may_land` allows, no background work is active, and this tool made a
///    clean local commit.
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
    snap: &Option<Snapshot>,
    config: impl Fn() -> &'a Config,
) {
    let start_ver = state
        .landing
        .take_check_start(&hold::tool_key(agent, tool.id.as_deref()));
    let allowed = may_land(actor, call.event);

    if let Some(cur_snap) = step.snapshot.as_ref() {
        if allowed
            && is_verified_check(tool, step, cur_snap, start_ver.as_deref(), || {
                &config().checks
            })
        {
            state.landing.checked_version = cur_snap.version.clone();
        } else if step.touched || !step.files.is_empty() {
            state.landing.checked_version = None;
        }
    }

    if !allowed
        || tool.background == Some(true)
        || hold::any_confirmed_background_active(state, now())
    {
        return;
    }
    let Some(cur_snap) = step.snapshot.as_ref() else {
        return;
    };
    let Some(subject) = record::committed_subject(
        prev_agent_head,
        &call.place,
        cur_snap,
        head,
        tool.writes.is_none(),
    ) else {
        return;
    };
    let land_snap = snap.as_ref().unwrap_or(cur_snap);
    if land_snap.version.is_some() {
        land_with_subject(call, state, land_snap, Some(&subject));
    }
}

/// Ask to land the version of this moment (turn end).
pub fn land_now(call: &Call, state: &mut DirState, snap: &Snapshot) -> Landing {
    land_with_subject(call, state, snap, None)
}

fn land_with_subject(
    call: &Call,
    state: &mut DirState,
    snap: &Snapshot,
    subject: Option<&str>,
) -> Landing {
    let Some(version) = snap.version.as_deref() else {
        return Landing::Nothing;
    };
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
    );
    if matches!(landing, Landing::Asked(_))
        && state.landing.checked_version.as_deref() == Some(version)
    {
        state.landing.checked_version = None;
    }
    landing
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
            .is_some_and(|c| timing::is_check_lazy(c, checks))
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
            reads: vec![],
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
        // Without BeforeTool snapshot (e.g. foregroundHold == 0), never verified.
        assert!(!is_verified_check(
            &sample_tool(false),
            &step,
            &snap,
            None,
            || &[]
        ));
        // Background command never verified.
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
        // Matching start_ver -> verified.
        assert!(is_verified_check(
            &sample_tool(false),
            &step,
            &snap,
            Some("v1"),
            || &[]
        ));
        // Pure catch-up base bump from start_ver -> verified.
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
