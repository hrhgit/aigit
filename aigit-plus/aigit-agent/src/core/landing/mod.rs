//! Automatic landing decisions, exact request tracking, and outcome settlement.
//!
//! Only this module mutates `DirState::landing` and landing-failure/queue-alarm
//! notes. External callers in `core/` report observed hook/session/change facts
//! and read status projections without touching `LandingTrack` fields directly.

mod cargo_graph;
mod compiler_hint;
mod decide;
mod inherited;
mod local;
mod outcome;
mod report;
mod request;
mod state;
mod triggers;

use super::hold;
use super::snapshot::LandingView;
use super::state::DirState;
use serde_json::Value;

pub(in crate::core) use compiler_hint::CompilerHint;
pub(in crate::core) use decide::wait;
pub(in crate::core) use inherited::{review_pending, wake_review};
pub(in crate::core) use outcome::{
    MainGuard, SettleAt, active_env_fault, active_rejection, advance_main, is_stale_landing_note,
    is_suppressed_by_main_conflict, prefetch_failure_files, prefetch_queue_alarm_files,
    queue_alarm_key, settle, settle_boundary, settle_precomputed, settle_waited_precomputed,
    sync_queue_alarms, sync_queue_alarms_precomputed, waited_entry_matches, why_entry,
    withdraw_conflict_land_failed,
};
pub(in crate::core) use request::report_boundary;
pub(in crate::core) use state::LandingTrack;
pub(in crate::core) use triggers::{after_tool, at_turn_end, on_task_update_freed};

/// Single entry point to reset session-scoped landing state on session end or
/// session switch (`DirState::close_session` and `DirState::switch_session`).
/// Preserves change-scoped state (`check_failed`, `batch`, `pending`, etc.).
pub(in crate::core) fn on_session_reset(dir: &mut DirState) {
    dir.landing.reset_session();
}

/// Single entry point to clear all change-scoped landing state and notes when
/// a change closes or switches (`DirState::close_change`).
pub(in crate::core) fn on_change_closed(dir: &mut DirState) {
    state::clear_progress(dir);
    dir.landing.check_starts.clear();
    dir.landing.review_starts.clear();
    dir.landing.local_starts.clear();
    dir.landing.reported_env_entry = None;
    outcome::withdraw_queue_alarms(dir);
}

/// Clear in-flight check-start snapshots once a lead turn ends confirmed idle.
pub(in crate::core) fn on_confirmed_idle(dir: &mut DirState) {
    dir.landing.check_starts.clear();
    dir.landing.review_starts.clear();
    dir.landing.local_starts.clear();
}

/// Record a `TurnStart` or `BeforeModel` step boundary for `agent`.
pub(in crate::core) fn on_model_step(dir: &mut DirState, agent: &str, is_before_model: bool) {
    dir.landing.bump_step(agent, is_before_model);
}

/// Record `HEAD` observed when a local tool enters `BeforeTool`.
pub(in crate::core) fn on_tool_head(
    dir: &mut DirState,
    agent: &str,
    tool_id: Option<&str>,
    head: String,
) {
    let key = hold::tool_key(agent, tool_id);
    dir.landing.record_tool_head(key, head);
}

/// Record the current directory version when a local shell command enters `BeforeTool`.
pub(in crate::core) fn on_check_start(
    dir: &mut DirState,
    agent: &str,
    tool: &crate::contract::Tool,
    place: &super::place::Place,
    checks: &[String],
) {
    let key = hold::tool_key(agent, tool.id.as_deref());
    local::start(&mut dir.landing, place, tool, &key);
    let ver = dir.repo.version.clone().unwrap_or_default();
    if !ver.is_empty()
        && super::place::same_dir(&place.root, &place.cwd)
        && let Some(start) = tool
            .command
            .as_deref()
            .and_then(|c| report::start(&place.root, c, checks))
    {
        dir.landing.record_review_start(key.clone(), start);
    }
    dir.landing.record_check_start(key, ver);
}

/// Whether `TaskUpdate` closing the last open task has deferred landing work.
pub(in crate::core) fn has_deferred_on_task_free(dir: &DirState) -> bool {
    dir.landing.checked_version.is_some() || dir.landing.pending.is_some()
}

/// Whether `AfterTool` may land via a pending retry or Signal 5 idle steps and
/// therefore needs `.seen.json` loaded for refresh/ownership.
pub(in crate::core) fn needs_seen_after_tool(
    dir: &DirState,
    touched: bool,
    idle_limit: impl FnOnce() -> u32,
) -> bool {
    dir.landing.pending.is_some()
        || (!touched
            && !dir.landing.batch.is_empty()
            && dir.landing.idle_steps.saturating_add(1) >= idle_limit())
}

/// Whether `aigit agent status` in fast plugin mode must query kernel directory
/// views to reconcile pending requests, request errors, landing notes, or env faults.
pub(in crate::core) fn needs_status_view(dir: &DirState) -> bool {
    dir.landing.pending.is_some()
        || dir.landing.request_error.is_some()
        || dir.inbox.notes.iter().any(outcome::is_landing_failure)
        || (dir.repo.change.is_some() && dir.landing.reported_env_entry.is_some())
}

/// Status projection for `dirs[].unconfirmed`, filtered by the live kernel view.
pub(in crate::core) fn unconfirmed_status(
    dir: &DirState,
    view: Option<&LandingView>,
) -> Option<Value> {
    dir.landing
        .pending
        .as_ref()
        .filter(|p| view.is_none_or(|v| p.current(v)))
        .map(|p| p.status())
}

/// Status projection for `dirs[].request_error`, filtered by the live kernel view.
pub(in crate::core) fn request_error_status(
    dir: &DirState,
    view: Option<&LandingView>,
) -> Option<Value> {
    dir.landing
        .request_error
        .as_ref()
        .filter(|e| view.is_none_or(|v| e.current(v)))
        .map(|e| e.status())
}

/// Status projection for `dirs[].unverified`, filtered by the live kernel view.
pub(in crate::core) fn unverified_status(dir: &DirState, view: Option<&LandingView>) -> Vec<Value> {
    if dir.landing.unverified.is_empty() {
        return Vec::new();
    }
    if let Some(view) = view
        && (view.change.is_none()
            || view.change != dir.repo.change
            || view.last_landed.as_ref().is_some_and(|ll| {
                dir.landing.check_failed_landed.as_deref() != Some(ll.version.as_str())
            }))
    {
        return Vec::new();
    }
    dir.landing
        .unverified
        .iter()
        .map(|(scope, main_commit)| {
            serde_json::json!({
                "scope": scope,
                "main_commit": main_commit,
            })
        })
        .collect()
}
