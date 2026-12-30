//! Event-driven hold transitions (`BeforeModel`, `TurnStart`, `AfterTool`,
//! `TaskUpdate`, and `TurnEnd` background confirmation).

use super::background::{promote_to_background, refresh_background, strip_pending_bg};
use super::{
    BgSource, acquire_background, clean_opt, drain_agent_async_foreground, drain_agent_foreground,
    drain_agent_non_promotable_foreground, drain_unidentified_agent_foreground,
    expire_stale_with_place, is_promotable_async_fg, release_agent_background,
    release_by_tool_or_task, release_matching_fg,
};
use crate::contract::{TaskState, Tool};
use crate::core::config::Config;
use crate::core::hook::Call;
use crate::core::place::Place;
use crate::core::state::{DirState, HoldKind};

/// Collect `ForegroundTool` holds of `agent` eligible for async promotion:
/// `may_promote_async: true` AND carrying a reliable `tool_id` or `task_id`.
/// Unidentified holds are excluded so they cannot become unreleasable entries
/// in `Background::sources`.
fn collect_promotable_foreground(state: &DirState, agent: &str) -> Vec<(String, Option<String>)> {
    state
        .session
        .holds
        .iter()
        .filter(|h| h.agent == agent && is_promotable_async_fg(h))
        .filter_map(|h| match &h.kind {
            HoldKind::ForegroundTool {
                tool_id, task_id, ..
            } => {
                let src = clean_opt(tool_id.as_deref())
                    .or_else(|| clean_opt(task_id.as_deref()))?
                    .to_string();
                Some((src, clean_opt(task_id.as_deref()).map(str::to_string)))
            }
            _ => None,
        })
        .collect()
}

/// Handle `BeforeModel` for `agent`:
/// - Unclosed foreground holds marked `may_promote_async` with reliable identity
///   upgrade into `agent`'s confirmed `Background` sources in ONE `aigit hold`
///   call, then remaining foreground holds are drained (acquire before release).
/// - Strictly foreground holds (`may_promote_async == false`), unidentified holds,
///   and unconfirmed `Pending` background sources are drained.
pub fn on_before_model(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    expire_stale_with_place(state, place, at);
    let to_promote = collect_promotable_foreground(state, agent);
    if !to_promote.is_empty() {
        let secs = Config::load_for(place).background_hold;
        promote_to_background(state, place, agent, to_promote, false, at, secs);
    }
    strip_pending_bg(state, place, at, |a| a == agent);
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `TurnStart` for `agent`: drain strictly foreground / unidentified
/// holds and pending background sources, retaining identified async holds that
/// may finish in this later turn.
pub fn on_turn_start(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    expire_stale_with_place(state, place, at);
    drain_agent_non_promotable_foreground(state, place, agent, at);
    strip_pending_bg(state, place, at, |a| a == agent);
}

/// Promote any unclosed async-capable foreground holds with reliable identity
/// for `agent` and confirm `agent`'s background hold at `TurnEnd(background: true)`
/// in ONE `aigit hold` call with zero unheld gap.
pub fn confirm_turn_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    at: u64,
    secs: u64,
) {
    expire_stale_with_place(state, place, at);
    let to_promote = collect_promotable_foreground(state, agent);
    if to_promote.is_empty() {
        acquire_background(state, place, agent, BgSource::ConfirmedTurnEnd, at, secs);
    } else {
        promote_to_background(state, place, agent, to_promote, true, at, secs);
    }
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `AfterTool` hold transitions for `agent` (local or visitor).
/// Releases strictly by matching `(tool_id, task_id)` across foreground and
/// background holds so finishing one task never drops another. On hosts without
/// `BeforeModel`, scoped M-06 reclaims only unidentified foreground holds
/// (`tool_id: None`, `task_id: None`).
pub fn on_after_tool(
    state: &mut DirState,
    call: &Call,
    tool: &Tool,
    agent: &str,
    at: u64,
    call_seq: u64,
) {
    let place = &call.place;
    expire_stale_with_place(state, place, at);
    if tool.background == Some(true)
        && tool.ok != Some(false)
        && !call.background_cwd_unknown
        && !tool
            .command
            .as_deref()
            .is_some_and(crate::core::check_cmd::runs_test_exec)
    {
        let secs = Config::load_for(place).background_hold;
        acquire_background(
            state,
            place,
            agent,
            BgSource::ConfirmedAfterTool {
                tool_id: tool.id.clone(),
                task_id: tool.task_id.clone(),
                call_seq,
            },
            at,
            secs,
        );
        release_matching_fg(
            state,
            place,
            agent,
            tool.id.as_deref(),
            tool.task_id.as_deref(),
            at,
        );
        return;
    }

    let matched = release_by_tool_or_task(
        state,
        place,
        agent,
        tool.id.as_deref(),
        tool.task_id.as_deref(),
        at,
    );
    if !matched && !call.before_model {
        // Scoped M-06: on hosts without `BeforeModel`, reclaim only foreground
        // holds with no reliable `tool_id`/`task_id`; never drop another
        // identified task on an unrelated `AfterTool`.
        drain_unidentified_agent_foreground(state, place, agent, at);
    }
}

/// Handle `Moment::TaskUpdate { task_id, state }` reported by a host management tool.
pub fn on_task_update(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    task_id: Option<&str>,
    task_state: TaskState,
    at: u64,
) {
    expire_stale_with_place(state, place, at);
    match task_state {
        TaskState::Unknown => {}
        TaskState::Running => {
            let secs = Config::load_for(place).background_hold;
            refresh_background(state, place, agent, task_id, at, secs);
        }
        TaskState::Finished => match clean_opt(task_id) {
            None => {
                release_agent_background(state, place, agent, at);
                drain_agent_async_foreground(state, place, agent, at);
            }
            Some(done_id) => {
                release_by_tool_or_task(state, place, agent, None, Some(done_id), at);
            }
        },
    }
}
