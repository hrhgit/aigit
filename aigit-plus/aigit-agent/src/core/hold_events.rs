//! Event-driven hold transitions (`BeforeModel`, `TurnStart`, `AfterTool`,
//! `TurnEnd` background confirmation, and cross-dir visitor release).
//!
//! Separated from `hold.rs` (keys, kernel IPC, primitive acquire/drain) to keep
//! each module focused and concise.

use super::hold::{
    BgSource, DEFAULT_BG_ACTIVE_SECS, acquire_background, bg_key, drain_agent_foreground,
    expire_stale, kernel_acquire, kernel_release, release_agent_background, release_matching,
    remove_tool_id, tool_key,
};
use super::place::Place;
use super::state::{DirState, HoldKind};
use crate::contract::{AsyncToolPolicy, BackgroundTaskUpdate, HookEvent, Host, Tool};
use std::path::Path;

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
/// - `PromoteOnBeforeModel` (agy `PreInvocation`): upgrade unclosed async-capable
///   foreground holds into `agent`'s tracked `Background` (acquire before release!),
///   confirm speculative `Background` holds, and drain plain foreground holds (S-08).
/// - `DrainOnBeforeModel` (Claude `PostToolBatch`, dsh `agent/pre-step`): drain
///   `agent`'s unclosed foreground holds and speculative background holds.
pub fn on_before_model(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    policy: AsyncToolPolicy,
    at: u64,
    bg_secs: impl FnOnce() -> u64,
) {
    expire_stale(state, at);
    if policy == AsyncToolPolicy::DrainOnBeforeModel {
        release_matching(state, place, at, |h| {
            h.agent == agent
                && matches!(
                    h.kind,
                    HoldKind::ForegroundTool { .. }
                        | HoldKind::Background {
                            provisional: true,
                            ..
                        }
                )
        });
        return;
    }

    let to_promote = collect_promotable_foreground(state, agent);
    if !to_promote.is_empty() {
        let secs = bg_secs();
        for (tool_id, task_id) in to_promote {
            acquire_background(
                state,
                place,
                agent,
                BgSource::Tracked { tool_id, task_id },
                at,
                secs,
            );
        }
    }
    for h in &mut state.session.holds {
        if h.agent == agent
            && let HoldKind::Background { provisional, .. } = &mut h.kind
            && *provisional
        {
            *provisional = false;
        }
    }
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `TurnStart` for `agent`: drain leftover foreground and speculative bg holds.
pub fn on_turn_start(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    expire_stale(state, at);
    release_matching(state, place, at, |h| {
        h.agent == agent
            && matches!(
                h.kind,
                HoldKind::ForegroundTool { .. }
                    | HoldKind::Background {
                        provisional: true,
                        ..
                    }
            )
    });
}

/// Promote any unclosed async-capable foreground holds for `agent` and confirm
/// `agent`'s background lease at `TurnEnd(background: true)` with zero unheld gap (S-05).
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
        for (tool_id, task_id) in to_promote {
            acquire_background(
                state,
                place,
                agent,
                BgSource::Tracked { tool_id, task_id },
                at,
                secs,
            );
        }
    }
    drain_agent_foreground(state, place, agent, at);
}

/// Handle `AfterTool` hold transitions for `agent` (S-02, S-03, S-07, S-08, M-02, M-03, M-06).
#[allow(clippy::too_many_arguments)]
pub fn on_after_tool(
    state: &mut DirState,
    place: &Place,
    host: &dyn Host,
    event: &HookEvent,
    tool: &Tool,
    agent: &str,
    late_after_end: bool,
    at: u64,
    bg_secs: impl FnOnce() -> u64,
) {
    expire_stale(state, at);
    let mut bg_secs_opt = Some(bg_secs);
    let mut get_bg_secs = || bg_secs_opt.take().map_or(DEFAULT_BG_ACTIVE_SECS, |f| f());

    apply_task_update(
        state,
        place,
        agent,
        host.background_task_update(event),
        late_after_end,
        at,
        &mut get_bg_secs,
    );

    let fg_key = tool_key(agent, tool.id.as_deref());
    if tool.background && tool.ok != Some(false) {
        if !late_after_end {
            acquire_background(
                state,
                place,
                agent,
                BgSource::ConfirmedAfterTool {
                    tool_id: tool.id.clone(),
                },
                at,
                get_bg_secs(),
            );
        }
        release_matching(state, place, at, |h| {
            h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
        });
        return;
    }

    let had_matching_fg = state.session.holds.iter().any(|h| {
        h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
    });
    if had_matching_fg {
        release_matching(state, place, at, |h| {
            h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
        });
    } else if !host.emits_before_model() {
        // M-06(1): hosts without `BeforeModel` (Codex) serialize mutating tools, so a
        // later unrelated tool completing reclaims any denied foreground hold immediately.
        drain_agent_foreground(state, place, agent, at);
    }

    retire_tracked_tool_id(state, place, agent, tool.id.as_deref(), at);
}

/// Retire `tool_id` from `agent`'s tracked `Background` lease; release once all
/// tracked `tool_ids` drain and `!untracked` (S-03 parallel provisional, S-08 agy).
fn retire_tracked_tool_id(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    at: u64,
) {
    let clean_id = tool_id.map(str::trim).filter(|s| !s.is_empty());
    let mut should_release_bg = false;
    for h in &mut state.session.holds {
        if h.agent != agent {
            continue;
        }
        if let HoldKind::Background {
            provisional,
            untracked,
            tool_ids,
            task_ids,
        } = &mut h.kind
        {
            let removed = clean_id.is_some_and(|id| remove_tool_id(id, tool_ids, task_ids));
            if (removed && tool_ids.is_empty() && !*untracked)
                || (*provisional && tool_ids.is_empty())
            {
                should_release_bg = true;
            }
        }
    }
    if should_release_bg {
        release_agent_background(state, place, agent, at);
    }
}

fn apply_task_update(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    update: BackgroundTaskUpdate,
    late_after_end: bool,
    at: u64,
    get_bg_secs: &mut impl FnMut() -> u64,
) {
    match update {
        BackgroundTaskUpdate::None => {}
        BackgroundTaskUpdate::Running => {
            if late_after_end {
                return;
            }
            let needs_refresh = state
                .session
                .holds
                .iter()
                .any(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }));
            if needs_refresh {
                let secs = get_bg_secs();
                let key = bg_key(agent);
                let active_until = at.saturating_add(secs.max(DEFAULT_BG_ACTIVE_SECS));
                if let Some(h) = state
                    .session
                    .holds
                    .iter_mut()
                    .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
                {
                    h.since = at;
                    h.active_until = h.active_until.max(active_until);
                    if secs > 0 && h.kernel_until.is_none_or(|u| u <= at + secs / 2) {
                        h.kernel_until = kernel_acquire(&place.root, &key, secs);
                    }
                }
            }
        }
        BackgroundTaskUpdate::Finished(done_ids) => {
            let mut should_release = false;
            for h in &mut state.session.holds {
                if h.agent != agent {
                    continue;
                }
                if let HoldKind::Background {
                    untracked,
                    tool_ids,
                    task_ids,
                    ..
                } = &mut h.kind
                {
                    let mut changed = false;
                    for done in &done_ids {
                        if let Some(tid) = task_ids.remove(done) {
                            tool_ids.remove(&tid);
                            changed = true;
                        } else if remove_tool_id(done, tool_ids, task_ids) {
                            changed = true;
                        }
                    }
                    if changed && tool_ids.is_empty() && !*untracked {
                        should_release = true;
                    }
                }
            }
            if should_release {
                release_agent_background(state, place, agent, at);
            }
        }
        BackgroundTaskUpdate::NoneRunning => {
            release_agent_background(state, place, agent, at);
        }
    }
}

/// Release a foreground hold matching `(agent, tool_id)` stored on the caller's
/// `cwd` state when `AfterTool` routed to `Target::Visitor` (S-04).
pub fn release_foreground_for_visitor(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    at: u64,
) {
    let key = tool_key(agent, tool_id);
    release_matching(state, place, at, |h| {
        h.agent == agent && h.key == key && matches!(h.kind, HoldKind::ForegroundTool { .. })
    });
}

/// Direct kernel release fallback when a cross-dir visitor write came from a `cwd`
/// outside any aigit worktree (no caller `DirState` exists, S-04).
pub fn release_direct_foreground(target_dir: &Path, agent: &str, tool_id: Option<&str>) {
    let key = tool_key(agent, tool_id);
    let _ = kernel_release(target_dir, &key);
}
