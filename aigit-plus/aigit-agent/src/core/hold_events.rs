//! Event-driven hold transitions (`BeforeModel`, `TurnStart`, `AfterTool`,
//! `TaskUpdate`, and `TurnEnd` background confirmation).

use super::config::Config;
use super::hold::{
    BgSource, acquire_background, drain_agent_foreground, expire_stale, promote_to_background,
    refresh_background, release_agent_background, release_by_tool_id, release_matching,
    remove_source, strip_provisional_bg, tool_key,
};
use super::place::Place;
use super::state::{DirState, HoldKind};
use crate::contract::{Host, TaskState, Tool};

fn collect_promotable_foreground(state: &DirState, agent: &str) -> Vec<(String, Option<String>)> {
    state
        .session
        .holds
        .iter()
        .filter(|h| h.agent == agent)
        .filter_map(|h| match &h.kind {
            HoldKind::ForegroundTool {
                tool_id,
                may_promote_async: true,
                task_id,
            } => Some((
                tool_id.clone().unwrap_or_else(|| h.key.clone()),
                task_id.clone(),
            )),
            _ => None,
        })
        .collect()
}

/// Handle `BeforeModel` for `agent`:
/// - Unclosed foreground holds marked `may_promote_async` (from `Tool.background == None`)
///   upgrade into `agent`'s confirmed `Background` sources in ONE `aigit hold` call,
///   then foreground holds are drained (acquire before release).
/// - Strictly foreground holds (`may_promote_async == false`) and unconfirmed
///   `Provisional` background sources are drained.
pub fn on_before_model(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    expire_stale(state, at);
    let to_promote = collect_promotable_foreground(state, agent);
    if !to_promote.is_empty() {
        let secs = Config::load_for(place).background_hold;
        promote_to_background(state, place, agent, to_promote, at, secs);
    }
    strip_provisional_bg(state, place, at, |a| a == agent);
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `TurnStart` for `agent`: drain leftover foreground holds and
/// provisional background sources.
pub fn on_turn_start(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    expire_stale(state, at);
    drain_agent_foreground(state, place, agent, at);
    strip_provisional_bg(state, place, at, |a| a == agent);
}

/// Promote any unclosed async-capable foreground holds for `agent` and confirm
/// `agent`'s background lease at `TurnEnd(background: true)` in ONE `aigit hold`
/// call with zero unheld gap (S-05).
pub fn confirm_turn_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    at: u64,
    secs: u64,
) {
    let to_promote = collect_promotable_foreground(state, agent);
    if to_promote.is_empty() {
        acquire_background(state, place, agent, BgSource::ConfirmedTurnEnd, at, secs);
    } else {
        promote_to_background(state, place, agent, to_promote, at, secs);
    }
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `AfterTool` hold transitions for `agent` (local or visitor).
/// Releases by `tool_id` uniformly across foreground and background holds.
pub fn on_after_tool(
    state: &mut DirState,
    place: &Place,
    host: &dyn Host,
    tool: &Tool,
    agent: &str,
    at: u64,
    call_seq: u64,
) {
    expire_stale(state, at);
    let fg_key = tool_key(agent, tool.id.as_deref());
    if tool.background == Some(true) && tool.ok != Some(false) {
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
        release_matching(state, place, at, |h| {
            h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
        });
        return;
    }

    let released_fg = release_by_tool_id(state, place, agent, tool.id.as_deref(), at);
    if !released_fg && !host.capabilities().before_model {
        // M-06(1): hosts without `BeforeModel` (Codex) serialize mutating tools,
        // so a later unrelated tool completing reclaims any denied foreground hold.
        drain_agent_foreground(state, place, agent, at);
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
    expire_stale(state, at);
    match task_state {
        TaskState::Unknown => {}
        TaskState::Running => {
            let secs = Config::load_for(place).background_hold;
            refresh_background(state, place, agent, at, secs);
        }
        TaskState::Finished => match task_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => release_agent_background(state, place, agent, at),
            Some(done_id) => {
                let mut should_release = false;
                for h in &mut state.session.holds {
                    if h.agent != agent {
                        continue;
                    }
                    if let HoldKind::Background { sources, task_ids } = &mut h.kind {
                        let changed = if let Some(src_key) = task_ids.remove(done_id) {
                            remove_source(&src_key, sources, task_ids)
                        } else {
                            remove_source(done_id, sources, task_ids)
                        };
                        if changed && sources.is_empty() {
                            should_release = true;
                        }
                    }
                }
                if should_release {
                    release_agent_background(state, place, agent, at);
                }
            }
        },
    }
}
