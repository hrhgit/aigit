//! Keeping main out of a busy work directory via kernel `aigit hold`:
//!
//! All foreground tool holds and per-agent background leases live in one unified
//! [`Session::holds`] table keyed by `agent` (`""` = main, non-empty = subagent):
//! - **Background work** (`aigit-agent-bg` for main, `aigit-agent-bg-<hash>` for
//!   subagents): tracks in-flight `tool_ids` / `task_ids` (supporting agy async
//!   `run_command`, `schedule`, `manage_task`, and parallel provisional launches),
//!   decouples local active state from short `backgroundHold` kernel TTLs (`0`
//!   skips kernel `aigit hold` without losing background state, S-07).
//! - **Foreground shell / multi-file tools** (`aigit-agent-tool` or
//!   `aigit-agent-tool-<hash(agent, id)>`): scoped per agent (M-03), supports
//!   cross-dir visitor writes via `target_dir` without mutating the target
//!   directory's state (S-04), and upgrades eligible tools on `BeforeModel` when
//!   `Host::async_tool_policy()` is `PromoteOnBeforeModel` (S-08).
//!
//! All `aigit hold` calls execute synchronously while the directory state lock
//! is held (always acquire-before-release, and release-before-enqueue) so stale
//! turns never release a newer session's hold (S-01), releases always precede
//! `enqueue` (M-02), kernel `until` is written back verbatim (L-07), and failed
//! releases stay in `state.session.holds` for automatic retry.

use super::place::Place;
use super::run::now;
use super::state::{DirState, Hold, HoldKind};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub use super::hold_events::{
    confirm_turn_background, on_after_tool, on_before_model, on_turn_start,
    release_direct_foreground, release_foreground_for_visitor,
};

const BG_KEY_PREFIX: &str = "aigit-agent-bg";
const TOOL_KEY_PREFIX: &str = "aigit-agent-tool";
/// Minimum local lifetime (seconds) for an active background lease so a short
/// `backgroundHold` kernel TTL (or `backgroundHold = 0`) never drops S-09 mid-turn.
pub(super) const DEFAULT_BG_ACTIVE_SECS: u64 = 7200;

/// Source of a background lease acquisition or refresh.
pub enum BgSource {
    /// Speculative `BeforeTool` launch before `AfterTool` / `TurnEnd` confirms it.
    Provisional {
        tool_id: Option<String>,
        task_id: Option<String>,
    },
    /// Tracked in-flight async tool promoted across `BeforeModel` (agy `run_command`).
    Tracked {
        tool_id: String,
        task_id: Option<String>,
    },
    /// Confirmed `AfterTool(background: true)` (no second `AfterTool` will fire when done).
    ConfirmedAfterTool { tool_id: Option<String> },
    /// Confirmed `TurnEnd(background: true)`; keeps existing tracked `tool_ids` intact.
    ConfirmedTurnEnd,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn fnv1a64_pair(a: &str, b: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in a.as_bytes().iter().chain(b"\0").chain(b.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Deterministic kernel-valid background hold key scoped per `agent` (S-05).
pub fn bg_key(agent: &str) -> String {
    if agent.is_empty() {
        BG_KEY_PREFIX.to_string()
    } else {
        format!("{BG_KEY_PREFIX}-{:016x}", fnv1a64(agent.as_bytes()))
    }
}

/// Deterministic kernel-valid foreground tool hold key scoped per `(agent, tool_id)` (M-03).
pub fn tool_key(agent: &str, tool_id: Option<&str>) -> String {
    let id = tool_id.map(str::trim).filter(|s| !s.is_empty());
    match (agent.is_empty(), id) {
        (_, Some(id)) => format!("{TOOL_KEY_PREFIX}-{:016x}", fnv1a64_pair(agent, id)),
        (true, None) => TOOL_KEY_PREFIX.to_string(),
        (false, None) => format!("{TOOL_KEY_PREFIX}-a{:016x}", fnv1a64(agent.as_bytes())),
    }
}

pub(super) fn kernel_acquire(dir: &Path, key: &str, secs: u64) -> Option<u64> {
    if secs == 0 {
        return None;
    }
    match aigit_plugin_kit::aigit::hold(dir, key, Some(secs)) {
        Ok(val) => {
            let until = val["holds"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|h| h["key"].as_str() == Some(key))
                .and_then(|h| h["until"].as_u64())
                .unwrap_or_else(|| now().saturating_add(secs));
            Some(until)
        }
        Err(e) => {
            eprintln!("aigit-agent: 没能占住目录、挡住主干并入：{}", e.message);
            None
        }
    }
}

pub(super) fn kernel_release(dir: &Path, key: &str) -> bool {
    match aigit_plugin_kit::aigit::hold(dir, key, None) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("aigit-agent: 没能放开目录占用 {key}：{}", e.message);
            false
        }
    }
}

fn kernel_still_held(h: &Hold, at: u64) -> bool {
    // 1-second grace avoids skipping `--release` across Unix second boundaries (L-07).
    h.kernel_until.is_some_and(|u| u.saturating_add(1) > at)
}

fn hold_dir<'a>(h: &'a Hold, place: &'a Place) -> &'a Path {
    h.target_dir
        .as_deref()
        .map(Path::new)
        .unwrap_or(&place.root)
}

/// Remove expired local holds and clear expired `kernel_until` timestamps on
/// background leases without dropping their local active state (S-07).
pub fn expire_stale(state: &mut DirState, at: u64) {
    state.session.holds.retain_mut(|h| {
        if h.active_until <= at {
            return false;
        }
        if matches!(h.kind, HoldKind::Background { .. })
            && h.kernel_until.is_some_and(|u| u.saturating_add(1) <= at)
        {
            h.kernel_until = None;
        }
        true
    });
}

/// Whether ANY agent in this directory has an active confirmed background lease.
pub fn any_confirmed_background_active(state: &DirState, at: u64) -> bool {
    state.session.holds.iter().any(|h| {
        h.active_until > at
            && matches!(
                h.kind,
                HoldKind::Background {
                    provisional: false,
                    ..
                }
            )
    })
}

/// Whether `actor` or any of its descendants currently holds an active
/// confirmed background lease.
pub fn has_confirmed_background_in_subtree(state: &DirState, actor: &str, at: u64) -> bool {
    state.session.holds.iter().any(|h| {
        h.active_until > at
            && state.hears(actor, Some(&h.agent))
            && matches!(
                h.kind,
                HoldKind::Background {
                    provisional: false,
                    ..
                }
            )
    })
}

fn subtree_hold_agents(state: &DirState, actor: &str) -> BTreeSet<String> {
    state
        .session
        .holds
        .iter()
        .map(|h| h.agent.as_str())
        .filter(|a| state.hears(actor, Some(a)))
        .map(str::to_string)
        .collect()
}
/// Release every hold matching `pred`. Holds whose kernel `--release` fails stay
/// in `state.session.holds` so a later hook retries cleanly (S-01).
pub(super) fn release_matching(
    state: &mut DirState,
    place: &Place,
    at: u64,
    mut pred: impl FnMut(&Hold) -> bool,
) {
    if state.session.holds.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(state.session.holds.len());
    for h in std::mem::take(&mut state.session.holds) {
        if pred(&h) {
            if kernel_still_held(&h, at) && !kernel_release(hold_dir(&h, place), &h.key) {
                kept.push(h);
            }
        } else if h.active_until > at {
            kept.push(h);
        }
    }
    state.session.holds = kept;
}

/// Acquire a foreground tool hold at `BeforeTool` (optionally targeting another
/// worktree for cross-dir visitor patches without touching its state, S-04).
#[allow(clippy::too_many_arguments)]
pub fn acquire_foreground(
    state: &mut DirState,
    place: &Place,
    target_dir: Option<&Path>,
    agent: &str,
    tool_id: Option<&str>,
    may_promote_async: bool,
    task_id: Option<String>,
    at: u64,
    secs: u64,
) {
    if secs == 0 {
        return;
    }
    expire_stale(state, at);
    let key = tool_key(agent, tool_id);
    let dir = target_dir.unwrap_or(&place.root);
    let kernel_until = kernel_acquire(dir, &key, secs);
    let active_until = kernel_until.unwrap_or_else(|| at.saturating_add(secs));
    let clean_id = tool_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    state
        .session
        .holds
        .retain(|h| !(h.agent == agent && h.key == key));
    state.session.holds.push(Hold {
        agent: agent.to_string(),
        key,
        kind: HoldKind::ForegroundTool {
            tool_id: clean_id,
            may_promote_async,
            task_id,
        },
        since: at,
        kernel_until,
        active_until,
        target_dir: target_dir.map(|p| p.to_string_lossy().into_owned()),
    });
}

/// Acquire or refresh `agent`'s background lease. When `secs == 0`, skips the
/// kernel `aigit hold` subprocess while preserving local `Background` state (S-07).
pub fn acquire_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    source: BgSource,
    at: u64,
    secs: u64,
) {
    expire_stale(state, at);
    let key = bg_key(agent);
    let kernel_until = kernel_acquire(&place.root, &key, secs);
    let active_until = at.saturating_add(secs.max(DEFAULT_BG_ACTIVE_SECS));

    let existing = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }));
    if let Some(h) = existing {
        h.since = at;
        h.active_until = h.active_until.max(active_until);
        if secs == 0 {
            h.kernel_until = None;
        } else if kernel_until.is_some() {
            h.kernel_until = kernel_until;
        }
        if let HoldKind::Background {
            provisional,
            untracked,
            tool_ids,
            task_ids,
        } = &mut h.kind
        {
            apply_bg_source(source, provisional, untracked, tool_ids, task_ids);
        }
        return;
    }

    let mut provisional = false;
    let mut untracked = false;
    let mut tool_ids = BTreeSet::new();
    let mut task_ids = BTreeMap::new();
    match source {
        BgSource::Provisional { tool_id, task_id } => {
            provisional = true;
            insert_tracked(tool_id, task_id, &mut tool_ids, &mut task_ids);
        }
        BgSource::Tracked { tool_id, task_id } => {
            insert_tracked(Some(tool_id), task_id, &mut tool_ids, &mut task_ids);
        }
        BgSource::ConfirmedAfterTool { .. } | BgSource::ConfirmedTurnEnd => {
            untracked = true;
        }
    }
    state.session.holds.push(Hold {
        agent: agent.to_string(),
        key,
        kind: HoldKind::Background {
            provisional,
            untracked,
            tool_ids,
            task_ids,
        },
        since: at,
        kernel_until,
        active_until,
        target_dir: None,
    });
}

fn apply_bg_source(
    source: BgSource,
    provisional: &mut bool,
    untracked: &mut bool,
    tool_ids: &mut BTreeSet<String>,
    task_ids: &mut BTreeMap<String, String>,
) {
    match source {
        BgSource::Provisional { tool_id, task_id } => {
            insert_tracked(tool_id, task_id, tool_ids, task_ids);
        }
        BgSource::Tracked { tool_id, task_id } => {
            *provisional = false;
            insert_tracked(Some(tool_id), task_id, tool_ids, task_ids);
        }
        BgSource::ConfirmedAfterTool { tool_id } => {
            *provisional = false;
            *untracked = true;
            if let Some(id) = tool_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                remove_tool_id(id, tool_ids, task_ids);
            }
        }
        BgSource::ConfirmedTurnEnd => {
            *provisional = false;
            if tool_ids.is_empty() {
                *untracked = true;
            }
        }
    }
}

fn insert_tracked(
    tool_id: Option<String>,
    task_id: Option<String>,
    tool_ids: &mut BTreeSet<String>,
    task_ids: &mut BTreeMap<String, String>,
) {
    let Some(tid) = tool_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    if let Some(task) = task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        task_ids.insert(task.to_string(), tid.clone());
    }
    tool_ids.insert(tid);
}

pub(super) fn remove_tool_id(
    id: &str,
    tool_ids: &mut BTreeSet<String>,
    task_ids: &mut BTreeMap<String, String>,
) -> bool {
    let removed = tool_ids.remove(id);
    if removed {
        task_ids.retain(|_, v| v != id);
    }
    removed
}

pub fn release_agent_background(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    release_matching(state, place, at, |h| {
        h.agent == agent && matches!(h.kind, HoldKind::Background { .. })
    });
}

pub fn drain_agent_foreground(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    release_matching(state, place, at, |h| {
        h.agent == agent && matches!(h.kind, HoldKind::ForegroundTool { .. })
    });
}

pub fn drain_agent_all(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    release_matching(state, place, at, |h| h.agent == agent);
}

/// Release every hold owned by `actor` or any of its descendants.
pub fn drain_subtree_all(state: &mut DirState, place: &Place, actor: &str, at: u64) {
    let agents = subtree_hold_agents(state, actor);
    if !agents.is_empty() {
        release_matching(state, place, at, |h| agents.contains(&h.agent));
    }
}

/// Release foreground and provisional background holds owned by `actor` or any
/// of its descendants, keeping confirmed background leases intact.
pub fn drain_subtree_non_confirmed_bg(state: &mut DirState, place: &Place, actor: &str, at: u64) {
    let agents = subtree_hold_agents(state, actor);
    if !agents.is_empty() {
        release_matching(state, place, at, |h| {
            agents.contains(&h.agent)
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
}

pub fn drain_all(state: &mut DirState, place: &Place, at: u64) {
    release_matching(state, place, at, |_| true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_kernel_plain_and_scoped_per_agent() {
        assert_eq!(bg_key(""), "aigit-agent-bg");
        let sub_bg = bg_key("sub-1");
        assert!(sub_bg.starts_with("aigit-agent-bg-"));
        assert_ne!(sub_bg, bg_key("sub-2"));

        assert_eq!(tool_key("", None), "aigit-agent-tool");
        assert_eq!(tool_key("", Some("  ")), "aigit-agent-tool");
        assert_ne!(tool_key("", None), tool_key("sub-1", None));
        assert_ne!(tool_key("", Some("1")), tool_key("sub-1", Some("1")));
        for k in [
            bg_key(""),
            bg_key("sub/1: weird!"),
            tool_key("", Some("call/1: weird!")),
            tool_key("sub/1", Some("1")),
            tool_key("sub/1", None),
        ] {
            assert!(
                k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
                "non-plain key {k}"
            );
        }
    }
}
