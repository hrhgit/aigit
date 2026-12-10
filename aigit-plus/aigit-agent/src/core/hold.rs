//! Keeping main out of a busy workdir via kernel `aigit hold`:
//!
//! All foreground tool holds, per-agent background holds, and cross-directory
//! visitor holds live in one unified [`Session::holds`] table in the target
//! directory's `DirState`:
//! - **Single expiry (`until`)**: local state and kernel `aigit hold` share one
//!   expiry timestamp; liveness is checked in one place ([`Hold::is_live`]);
//!   `secs == 0` releases any existing hold instead of keeping local-only state.
//! - **Source-tracked background holds**: each background hold maps
//!   `source_id -> BgState::{Pending, Confirmed}` (with optional `task_id`
//!   aliases). Any remaining live source keeps the hold alive; releasing by
//!   `tool_id` removes only that source; id-less pending `BeforeTool` calls
//!   key by call sequence so unrelated `AfterTool` calls cannot drop them.
//! - **Single `aigit hold` per promotion**: promoting `K` unclosed foreground
//!   holds into `agent`'s background hold calls `aigit hold` once.
//! - **Unified visitor holds**: cross-directory visitors (from another workdir
//!   or outside any repository, foreground or background) record holds directly
//!   in the target directory's `DirState` under `"visitor:..."` and share the
//!   exact same release and expiry functions.

use super::place::Place;
use super::run::now;
use super::state::{BgState, DirState, Hold, HoldKind};
use aigit_plugin_kit::util::{fnv1a64, fnv1a64_pair};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub use super::hold_events::{
    confirm_turn_background, on_after_tool, on_before_model, on_task_update, on_turn_start,
};

const BG_KEY_PREFIX: &str = "aigit-agent-bg";
const TOOL_KEY_PREFIX: &str = "aigit-agent-tool";
const VISITOR_PREFIX: &str = "visitor";
const TURN_END_SOURCE: &str = "turn-end";

/// Whether `agent` represents a cross-directory visitor hold stored in this
/// directory's `DirState`.
pub fn is_visitor_agent(agent: &str) -> bool {
    agent == VISITOR_PREFIX || agent.starts_with("visitor:")
}

/// Source of a background hold acquisition or refresh.
pub enum BgSource {
    /// Speculative `BeforeTool` launch before `AfterTool` / `TurnEnd` confirms it.
    Pending {
        tool_id: Option<String>,
        task_id: Option<String>,
        call_seq: u64,
    },
    /// Confirmed `AfterTool(background: Some(true))` with optional `tool_id`/`task_id`.
    ConfirmedAfterTool {
        tool_id: Option<String>,
        task_id: Option<String>,
        call_seq: u64,
    },
    /// Confirmed `TurnEnd(background: Some(true))`; keeps existing sources intact
    /// and adds `"turn-end"` only when no sources are tracked yet.
    ConfirmedTurnEnd,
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
    let id = clean_opt(tool_id);
    match (agent.is_empty(), id) {
        (_, Some(id)) => format!("{TOOL_KEY_PREFIX}-{:016x}", fnv1a64_pair(agent, id)),
        (true, None) => TOOL_KEY_PREFIX.to_string(),
        (false, None) => format!("{TOOL_KEY_PREFIX}-a{:016x}", fnv1a64(agent.as_bytes())),
    }
}

pub(super) fn clean_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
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

/// Drop every expired hold using the single [`Hold::is_live`] check.
pub fn expire_stale(state: &mut DirState, at: u64) {
    state.session.holds.retain(|h| h.is_live(at));
}

/// Whether this directory has any live local open task (an unclosed foreground
/// shell/multi-file tool or a background task hold). Visitor holds belong to
/// sessions working elsewhere. Because `AfterTool`, `TaskUpdate`, and `TurnEnd`
/// release the finishing tool's or turn's own holds before landing, any live
/// local hold still present belongs to another task still running here (such as
/// a sibling parallel command before `BeforeModel` promotes it). While any task
/// is open, nothing lands from this directory.
pub fn has_open_task(state: &DirState, at: u64) -> bool {
    state
        .session
        .holds
        .iter()
        .any(|h| !is_visitor_agent(&h.agent) && h.is_open_task(at))
}

/// Whether `actor` or any of its local descendants currently has a live
/// confirmed background hold (visitor holds belong to external callers).
pub fn has_confirmed_background_in_subtree(state: &DirState, actor: &str, at: u64) -> bool {
    state.session.holds.iter().any(|h| {
        h.is_live(at)
            && h.has_confirmed_background()
            && !is_visitor_agent(&h.agent)
            && state.hears(actor, Some(&h.agent))
    })
}

fn subtree_hold_agents(state: &DirState, actor: &str) -> BTreeSet<String> {
    state
        .session
        .holds
        .iter()
        .map(|h| h.agent.as_str())
        .filter(|a| !is_visitor_agent(a) && state.hears(actor, Some(a)))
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
            if h.is_live(at) && !kernel_release(&place.root, &h.key) {
                kept.push(h);
            }
        } else if h.is_live(at) {
            kept.push(h);
        }
    }
    state.session.holds = kept;
}

/// Acquire a foreground tool hold in `place`'s `DirState`. `secs == 0` releases
/// any existing matching foreground hold instead of storing a hold.
#[allow(clippy::too_many_arguments)]
pub fn acquire_foreground(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    may_promote_async: bool,
    task_id: Option<String>,
    at: u64,
    secs: u64,
) {
    expire_stale(state, at);
    let key = tool_key(agent, tool_id);
    if secs == 0 {
        release_matching(state, place, at, |h| h.agent == agent && h.key == key);
        return;
    }
    let Some(until) = kernel_acquire(&place.root, &key, secs) else {
        return;
    };
    let clean_id = clean_opt(tool_id).map(str::to_string);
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
        until,
    });
}

/// Acquire or refresh `agent`'s background hold. `secs == 0` releases any
/// existing background hold for `agent` instead of keeping local-only state.
pub fn acquire_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    source: BgSource,
    at: u64,
    secs: u64,
) {
    expire_stale(state, at);
    if secs == 0 {
        release_agent_background(state, place, agent, at);
        return;
    }
    let key = bg_key(agent);
    let Some(until) = kernel_acquire(&place.root, &key, secs) else {
        return;
    };
    upsert_bg_hold(state, agent, key, at, until, |sources, task_ids| {
        apply_bg_source(source, sources, task_ids);
    });
}

/// Promote `K` foreground holds into `agent`'s background hold using ONE
/// `aigit hold` call for `bg_key(agent)`. `secs == 0` releases instead.
pub(super) fn promote_to_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    items: Vec<(String, Option<String>)>,
    at: u64,
    secs: u64,
) {
    if items.is_empty() {
        return;
    }
    expire_stale(state, at);
    if secs == 0 {
        release_agent_background(state, place, agent, at);
        return;
    }
    let key = bg_key(agent);
    let Some(until) = kernel_acquire(&place.root, &key, secs) else {
        return;
    };
    upsert_bg_hold(state, agent, key, at, until, |sources, task_ids| {
        for (tool_id, task_id) in items {
            insert_source(tool_id, BgState::Confirmed, task_id, sources, task_ids);
        }
    });
}

/// Refresh an existing background hold for `agent` (updating both kernel and
/// local `until` together). `secs == 0` releases the hold.
pub(super) fn refresh_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    at: u64,
    secs: u64,
) {
    expire_stale(state, at);
    let exists = state
        .session
        .holds
        .iter()
        .any(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }));
    if !exists {
        return;
    }
    if secs == 0 {
        release_agent_background(state, place, agent, at);
        return;
    }
    let key = bg_key(agent);
    let Some(until) = kernel_acquire(&place.root, &key, secs) else {
        return;
    };
    if let Some(h) = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
    {
        h.since = at;
        h.until = until;
    }
}

fn upsert_bg_hold(
    state: &mut DirState,
    agent: &str,
    key: String,
    at: u64,
    until: u64,
    update: impl FnOnce(&mut BTreeMap<String, BgState>, &mut BTreeMap<String, String>),
) {
    if let Some(h) = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
    {
        h.since = at;
        h.until = until;
        if let HoldKind::Background { sources, task_ids } = &mut h.kind {
            update(sources, task_ids);
        }
        return;
    }
    let mut sources = BTreeMap::new();
    let mut task_ids = BTreeMap::new();
    update(&mut sources, &mut task_ids);
    state.session.holds.push(Hold {
        agent: agent.to_string(),
        key,
        kind: HoldKind::Background { sources, task_ids },
        since: at,
        until,
    });
}

fn apply_bg_source(
    source: BgSource,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
) {
    match source {
        BgSource::Pending {
            tool_id,
            task_id,
            call_seq,
        } => {
            let key = clean_opt(tool_id.as_deref())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call:{call_seq}"));
            insert_source(key, BgState::Pending, task_id, sources, task_ids);
        }
        BgSource::ConfirmedAfterTool {
            tool_id,
            task_id,
            call_seq,
        } => {
            let key = clean_opt(tool_id.as_deref())
                .map(str::to_string)
                .unwrap_or_else(|| format!("after:{call_seq}"));
            insert_source(key, BgState::Confirmed, task_id, sources, task_ids);
        }
        BgSource::ConfirmedTurnEnd => {
            for state in sources.values_mut() {
                *state = BgState::Confirmed;
            }
            if sources.is_empty() {
                sources.insert(TURN_END_SOURCE.to_string(), BgState::Confirmed);
            }
        }
    }
}

fn insert_source(
    source_key: String,
    bg_state: BgState,
    task_id: Option<String>,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
) {
    let next = match (sources.get(&source_key).copied(), bg_state) {
        (Some(BgState::Confirmed), _) | (_, BgState::Confirmed) => BgState::Confirmed,
        _ => BgState::Pending,
    };
    sources.insert(source_key.clone(), next);
    if let Some(task) = clean_opt(task_id.as_deref()) {
        task_ids.insert(task.to_string(), source_key);
    }
}

/// Remove `source_key` from `sources` (and any `task_ids` pointing to it).
pub(super) fn remove_source(
    source_key: &str,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
) -> bool {
    let removed = sources.remove(source_key).is_some();
    if removed {
        task_ids.retain(|_, v| v != source_key);
    }
    removed
}

/// Release `tool_id` for `agent` across BOTH foreground and background holds.
/// Returns `true` if a matching foreground hold was released.
pub(super) fn release_by_tool_id(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    at: u64,
) -> bool {
    let fg_key = tool_key(agent, tool_id);
    let had_fg = state.session.holds.iter().any(|h| {
        h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
    });
    if had_fg {
        release_matching(state, place, at, |h| {
            h.agent == agent && h.key == fg_key && matches!(h.kind, HoldKind::ForegroundTool { .. })
        });
    }
    if let Some(id) = clean_opt(tool_id) {
        let mut should_release_bg = false;
        for h in &mut state.session.holds {
            if h.agent != agent {
                continue;
            }
            if let HoldKind::Background { sources, task_ids } = &mut h.kind
                && remove_source(id, sources, task_ids)
                && sources.is_empty()
            {
                should_release_bg = true;
            }
        }
        if should_release_bg {
            release_agent_background(state, place, agent, at);
        }
    }
    had_fg
}

/// Strip `BgState::Pending` entries from matching agents' background holds,
/// releasing any background hold whose `sources` becomes empty.
pub(super) fn strip_pending_bg(
    state: &mut DirState,
    place: &Place,
    at: u64,
    pred: impl Fn(&str) -> bool,
) {
    let mut empty_agents = BTreeSet::new();
    for h in &mut state.session.holds {
        if !pred(&h.agent) {
            continue;
        }
        if let HoldKind::Background { sources, task_ids } = &mut h.kind {
            sources.retain(|_, st| *st == BgState::Confirmed);
            task_ids.retain(|_, src| sources.contains_key(src));
            if sources.is_empty() {
                empty_agents.insert(h.agent.clone());
            }
        }
    }
    if !empty_agents.is_empty() {
        release_matching(state, place, at, |h| {
            empty_agents.contains(&h.agent) && matches!(h.kind, HoldKind::Background { .. })
        });
    }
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

/// Release every local hold owned by `actor` or any of its descendants.
pub fn drain_subtree_all(state: &mut DirState, place: &Place, actor: &str, at: u64) {
    let agents = subtree_hold_agents(state, actor);
    if !agents.is_empty() {
        release_matching(state, place, at, |h| agents.contains(&h.agent));
    }
}

/// Release foreground holds and strip pending background sources owned by
/// `actor` or any of its local descendants, keeping confirmed background sources.
pub fn drain_subtree_non_confirmed_bg(state: &mut DirState, place: &Place, actor: &str, at: u64) {
    let agents = subtree_hold_agents(state, actor);
    if agents.is_empty() {
        return;
    }
    release_matching(state, place, at, |h| {
        agents.contains(&h.agent) && matches!(h.kind, HoldKind::ForegroundTool { .. })
    });
    strip_pending_bg(state, place, at, |agent| agents.contains(agent));
}

/// Release all local (non-visitor) holds in this directory (session end / switch).
pub fn drain_all(state: &mut DirState, place: &Place, at: u64) {
    release_matching(state, place, at, |h| !is_visitor_agent(&h.agent));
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
            bg_key("visitor:s1"),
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
