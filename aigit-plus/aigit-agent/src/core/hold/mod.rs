//! Keeping main out of a busy workdir via kernel `aigit hold`:
//!
//! All foreground tool holds, per-agent background holds, and cross-directory
//! visitor holds live in one unified [`Session::holds`] table in the target
//! directory's `DirState`:
//! - **Single expiry (`until`)**: local state and kernel `aigit hold` share one
//!   expiry timestamp; liveness is checked in one place ([`Hold::is_live`]);
//!   `secs == 0` releases any existing hold instead of keeping local-only state.
//! - **Per-source expiry & isolation**: each foreground hold has its own `until`
//!   and kernel key; each background hold maps `source_id -> Pending | Confirmed`
//!   plus per-source expiry `source_until` (with optional `task_id` aliases) so
//!   releasing one task never drops another and adding a new task never extends
//!   an older unclosed source endlessly.
//! - **Reliable-identity promotion & retention**: async-capable foreground holds
//!   (`may_promote_async: true`) with a reliable `tool_id` or `task_id` promote
//!   in ONE `aigit hold` call on `BeforeModel`/`TurnEnd(bg: true)` and stay
//!   retained across `TurnEnd(bg: None)` / `TurnStart` until matching completion,
//!   explicit idle, session end, or independent expiry. Scoped M-06 reclaim on
//!   `!before_model` hosts only touches unidentified (`tool_id: None`, `task_id: None`)
//!   foreground holds.
//! - **Unified visitor holds**: cross-directory visitors (from another workdir
//!   or outside any repository, foreground or background) record holds directly
//!   in the target directory's `DirState` under `"visitor:..."` and share the
//!   exact same release and expiry functions.

mod background;
mod events;

use super::place::Place;
use super::run::now;
use super::state::{BgState, DirState, Hold, HoldKind};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::util::{fnv1a64, fnv1a64_pair};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) use background::{BgSource, acquire_background};
pub(super) use events::{
    confirm_turn_background, on_after_tool, on_before_model, on_task_update, on_turn_start,
};

const BG_KEY_PREFIX: &str = "aigit-agent-bg";
const TOOL_KEY_PREFIX: &str = "aigit-agent-tool";
const VISITOR_PREFIX: &str = "visitor";

/// Whether `agent` represents a cross-directory visitor hold stored in this
/// directory's `DirState`.
pub fn is_visitor_agent(agent: &str) -> bool {
    agent == VISITOR_PREFIX || agent.starts_with("visitor:")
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

pub(in crate::core) fn owns_key(key: &str) -> bool {
    fn hashed(key: &str) -> bool {
        key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit())
    }
    let suffix = |prefix| {
        key.strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('-'))
    };
    [BG_KEY_PREFIX, TOOL_KEY_PREFIX].contains(&key)
        || suffix(BG_KEY_PREFIX).is_some_and(hashed)
        || suffix(TOOL_KEY_PREFIX)
            .is_some_and(|s| hashed(s) || s.strip_prefix('a').is_some_and(hashed))
}

fn clean_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

/// Process holds cover the wait for a landing and have no expiry timestamp.
pub(super) fn any_timed(aigit: &Client, matches: impl Fn(&str) -> bool) -> bool {
    let Ok(report) = aigit.json(&["hold", "--list"]) else {
        return false;
    };
    report["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["until"].as_i64().is_some() && item["key"].as_str().is_some_and(&matches))
}

fn kernel_acquire(dir: &Path, key: &str, secs: u64) -> Option<u64> {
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
            aigit_plugin_kit::warn!(
                code = e.code,
                "aigit-agent: 没能占住目录、挡住主干并入：{}",
                e.message
            );
            None
        }
    }
}

/// Follow main although tasks of this directory are still running: their holds
/// step aside for this one publish and are taken again for the time they had
/// left. Landing needs it when an earlier own landing is not followed yet.
pub(super) fn publish_past_open_tasks(
    state: &DirState,
    place: &Place,
    aigit: &Client,
) -> aigit_plugin_kit::Result<serde_json::Value> {
    let at = now();
    let open: Vec<&Hold> = state
        .session
        .holds
        .iter()
        .filter(|h| !is_visitor_agent(&h.agent) && h.is_live(at))
        .collect();
    let keys: Vec<&str> = open.iter().map(|h| h.key.as_str()).collect();
    let published = aigit.publish_releasing(&keys);
    for h in open {
        kernel_acquire(&place.root, &h.key, h.until.saturating_sub(now()));
    }
    published
}

fn kernel_release(dir: &Path, key: &str) -> bool {
    match aigit_plugin_kit::aigit::hold(dir, key, None) {
        Ok(_) => true,
        Err(e) => {
            aigit_plugin_kit::warn!(
                code = e.code,
                "aigit-agent: 没能放开目录占用 {key}：{}",
                e.message
            );
            false
        }
    }
}

/// Whether `h` is a `ForegroundTool` carrying a reliable call or task identity
/// (`tool_id` or `task_id`) that can be matched individually on completion.
fn has_reliable_identity(h: &Hold) -> bool {
    matches!(
        &h.kind,
        HoldKind::ForegroundTool {
            tool_id,
            task_id,
            ..
        } if clean_opt(tool_id.as_deref()).is_some() || clean_opt(task_id.as_deref()).is_some()
    )
}

/// Whether `h` is an async-capable `ForegroundTool` with a reliable identity:
/// eligible for background promotion on `BeforeModel`/`TurnEnd(bg: true)` and
/// retained across unverified `TurnEnd(bg: None)` / `TurnStart`.
fn is_promotable_async_fg(h: &Hold) -> bool {
    matches!(
        &h.kind,
        HoldKind::ForegroundTool {
            may_promote_async: true,
            ..
        } if has_reliable_identity(h)
    )
}

fn fg_matches(h: &Hold, agent: &str, tool_id: Option<&str>, task_id: Option<&str>) -> bool {
    if h.agent != agent {
        return false;
    }
    let HoldKind::ForegroundTool {
        tool_id: h_tool,
        task_id: h_task,
        ..
    } = &h.kind
    else {
        return false;
    };
    let clean_tool = clean_opt(tool_id);
    let clean_task = clean_opt(task_id);
    if let Some(id) = clean_tool
        && clean_opt(h_tool.as_deref()) == Some(id)
    {
        return true;
    }
    if let Some(tid) = clean_task
        && (clean_opt(h_task.as_deref()) == Some(tid) || clean_opt(h_tool.as_deref()) == Some(tid))
    {
        return true;
    }
    clean_tool.is_none()
        && clean_task.is_none()
        && clean_opt(h_tool.as_deref()).is_none()
        && clean_opt(h_task.as_deref()).is_none()
}

/// Drop expired holds and prune expired per-source background entries.
pub fn expire_stale(state: &mut DirState, at: u64) {
    state.session.writing.retain(|_, until| *until >= at);
    state.session.holds.retain_mut(|h| {
        if !h.is_live(at) {
            return false;
        }
        if matches!(h.kind, HoldKind::Background { .. }) {
            let _ = background::prune_bg_sources(h, at);
        }
        true
    });
}

/// Drop expired holds/sources and release any kernel background hold whose
/// sources have all expired while its shared kernel `until` is still ahead.
fn expire_stale_with_place(state: &mut DirState, place: &Place, at: u64) {
    expire_stale(state, at);
    let has_empty_bg = state
        .session
        .holds
        .iter()
        .any(|h| matches!(&h.kind, HoldKind::Background { sources, .. } if sources.is_empty()));
    if has_empty_bg {
        release_matching(
            state,
            place,
            at,
            |h| matches!(&h.kind, HoldKind::Background { sources, .. } if sources.is_empty()),
        );
    }
}

/// Whether this directory has any live local open task (an unclosed foreground
/// shell/multi-file tool or a background task hold). Visitor holds belong to
/// sessions working elsewhere. Because `AfterTool`, `TaskUpdate`, and `TurnEnd`
/// release the finishing tool's or turn's own holds before landing, any live
/// local hold still present belongs to another task still running here (such as
/// a sibling parallel command before `BeforeModel` promotes it). While any task
/// is open, only commits land, and turn ends when the open tasks are the ending
/// agent's own (`has_open_task_outside`).
pub fn has_open_task(state: &DirState, at: u64) -> bool {
    state
        .session
        .holds
        .iter()
        .any(|h| !is_visitor_agent(&h.agent) && h.is_open_task(at))
}

/// Whether an open task here belongs to an agent outside `actor`'s subtree:
/// that agent is still in the middle of its own work in this directory.
pub(super) fn has_open_task_outside(state: &DirState, actor: &str, at: u64) -> bool {
    state.session.holds.iter().any(|h| {
        !is_visitor_agent(&h.agent)
            && h.is_open_task(at)
            && !belongs_to_subtree(state, actor, &h.agent)
    })
}

/// Compare the live holds at the same instant on both sides of a local event.
/// Visitor events update their holds without triggering local landing.
pub(super) fn released_last_task(
    state: &mut DirState,
    at: u64,
    update: impl FnOnce(&mut DirState),
) -> bool {
    let held = has_open_task(state, at);
    update(state);
    held && !has_open_task(state, at)
}

/// Whether `actor` or any of its local descendants holds a live confirmed
/// background hold or a live retained async-capable foreground hold
/// (`may_promote_async` with reliable identity).
pub fn has_retained_task_in_subtree(state: &DirState, actor: &str, at: u64) -> bool {
    state.session.holds.iter().any(|h| {
        h.is_live(at)
            && !is_visitor_agent(&h.agent)
            && belongs_to_subtree(state, actor, &h.agent)
            && (has_live_confirmed_source(h, at) || is_promotable_async_fg(h))
    })
}

fn belongs_to_subtree(state: &DirState, actor: &str, agent: &str) -> bool {
    if crate::core::state::Session::actor_slot(actor)
        != crate::core::state::Session::actor_slot(agent)
    {
        return false;
    }
    if actor == agent {
        return true;
    }
    let mut current = agent;
    for _ in 0..512 {
        let parent = state
            .session
            .agents
            .entry(current)
            .map(|entry| entry.parent.as_str())
            .unwrap_or("");
        if parent == actor {
            return true;
        }
        if crate::core::state::Session::local_actor(parent).is_empty() || parent == current {
            return crate::core::state::Session::local_actor(actor).is_empty();
        }
        current = parent;
    }
    false
}

/// Whether `h` is a background hold with at least one confirmed source whose
/// own expiry (`source_until`, falling back to `until`) has not passed.
fn has_live_confirmed_source(h: &Hold, at: u64) -> bool {
    matches!(
        &h.kind,
        HoldKind::Background { sources, .. }
            if sources
                .iter()
                .any(|(k, s)| *s == BgState::Confirmed && h.source_is_live(k, at))
    )
}

fn subtree_hold_agents(state: &DirState, actor: &str) -> BTreeSet<String> {
    state
        .session
        .holds
        .iter()
        .map(|h| h.agent.as_str())
        .filter(|a| !is_visitor_agent(a) && belongs_to_subtree(state, actor, a))
        .map(str::to_string)
        .collect()
}

/// Release every hold matching `pred`. Holds whose kernel `--release` fails stay
/// in `state.session.holds` so a later hook retries cleanly (S-01).
fn release_matching(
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
    expire_stale_with_place(state, place, at);
    let key = tool_key(agent, tool_id);
    if secs == 0 {
        release_matching(state, place, at, |h| h.agent == agent && h.key == key);
        return;
    }
    let Some(until) = kernel_acquire(&place.root, &key, secs) else {
        return;
    };
    let clean_id = clean_opt(tool_id).map(str::to_string);
    let clean_task = clean_opt(task_id.as_deref()).map(str::to_string);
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
            task_id: clean_task,
        },
        since: at,
        until,
    });
}

/// Release only the foreground hold(s) matching `(agent, tool_id, task_id)`.
fn release_matching_fg(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    task_id: Option<&str>,
    at: u64,
) {
    release_matching(state, place, at, |h| fg_matches(h, agent, tool_id, task_id));
}

/// Release matching `(tool_id, task_id)` for `agent` across BOTH foreground and
/// background holds without touching any sibling task. Returns `true` if any
/// foreground hold or background source matched.
fn release_by_tool_or_task(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    task_id: Option<&str>,
    at: u64,
) -> bool {
    let matched_fg = state
        .session
        .holds
        .iter()
        .any(|h| fg_matches(h, agent, tool_id, task_id));
    if matched_fg {
        release_matching_fg(state, place, agent, tool_id, task_id, at);
    }
    let matched_bg =
        background::remove_bg_by_tool_or_task(state, place, agent, tool_id, task_id, at);
    matched_fg || matched_bg
}

/// Calls of `agent` still held because the host has not reported their end,
/// with the earliest start among them. `current` is reported by this very hook.
pub(super) fn unreported_calls(
    state: &DirState,
    agent: &str,
    current: Option<&str>,
    at: u64,
) -> Option<(Vec<String>, u64)> {
    let mut since = u64::MAX;
    let mut ids = Vec::new();
    for h in &state.session.holds {
        if h.agent == agent
            && h.is_live(at)
            && is_promotable_async_fg(h)
            && let HoldKind::ForegroundTool { tool_id, .. } = &h.kind
            && let Some(id) = clean_opt(tool_id.as_deref())
            && Some(id) != clean_opt(current)
        {
            since = since.min(h.since);
            ids.push(id.to_string());
        }
    }
    (!ids.is_empty()).then_some((ids, since))
}

/// Release the calls of `agent` that the host's records show as ended.
/// Returns whether that closed the directory's last open task.
pub(super) fn release_ended(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    ended: &[String],
    at: u64,
) -> bool {
    released_last_task(state, at, |state| {
        for id in ended {
            release_matching_fg(state, place, agent, Some(id), None, at);
        }
    })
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

/// Scoped M-06 reclaim: release only foreground holds of `agent` that carry no
/// reliable `tool_id` or `task_id`, never touching identified tasks.
fn drain_unidentified_agent_foreground(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    release_matching(state, place, at, |h| {
        h.agent == agent
            && matches!(h.kind, HoldKind::ForegroundTool { .. })
            && !has_reliable_identity(h)
    });
}

/// Release strictly foreground or unidentified holds of `agent`, retaining
/// identified async-capable holds across `TurnStart`.
fn drain_agent_non_promotable_foreground(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    at: u64,
) {
    release_matching(state, place, at, |h| {
        h.agent == agent
            && matches!(h.kind, HoldKind::ForegroundTool { .. })
            && !is_promotable_async_fg(h)
    });
}

/// Release retained async-capable foreground holds of `agent` when the host
/// explicitly reports zero running background tasks (`TaskUpdate(None, Finished)`).
fn drain_agent_async_foreground(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    release_matching(state, place, at, |h| {
        h.agent == agent && is_promotable_async_fg(h)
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

/// Release non-retained foreground holds and strip pending background sources
/// owned by `actor` or any of its local descendants, keeping confirmed
/// background sources and retained identified async holds intact.
pub fn drain_subtree_non_confirmed_bg(state: &mut DirState, place: &Place, actor: &str, at: u64) {
    expire_stale_with_place(state, place, at);
    let agents = subtree_hold_agents(state, actor);
    if agents.is_empty() {
        return;
    }
    release_matching(state, place, at, |h| {
        agents.contains(&h.agent)
            && matches!(h.kind, HoldKind::ForegroundTool { .. })
            && !is_promotable_async_fg(h)
    });
    background::strip_pending_bg(state, place, at, |agent| agents.contains(agent));
}

/// Release all local (non-visitor) holds in this directory (session end / switch).
pub fn drain_all(state: &mut DirState, place: &Place, at: u64) {
    release_matching(state, place, at, |h| !is_visitor_agent(&h.agent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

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

    #[test]
    fn identity_promotion_and_per_source_expiry_predicates() {
        let fg = |id: Option<&str>, async_ok: bool, task: Option<&str>| Hold {
            agent: String::new(),
            key: tool_key("", id),
            kind: HoldKind::ForegroundTool {
                tool_id: id.map(str::to_string),
                may_promote_async: async_ok,
                task_id: task.map(str::to_string),
            },
            since: 100,
            until: 200,
        };
        assert!(is_promotable_async_fg(&fg(Some("c1"), true, None)));
        assert!(is_promotable_async_fg(&fg(None, true, Some("t1"))));
        assert!(!is_promotable_async_fg(&fg(None, true, None)));
        assert!(!is_promotable_async_fg(&fg(Some("c1"), false, None)));
        assert!(has_reliable_identity(&fg(Some("c1"), false, None)));
        assert!(!has_reliable_identity(&fg(None, false, None)));

        let mut state = DirState::fresh("/wt/test");
        let mut sources = BTreeMap::new();
        sources.insert("old".into(), BgState::Confirmed);
        sources.insert("new".into(), BgState::Confirmed);
        let mut source_until = BTreeMap::new();
        source_until.insert("old".into(), 105);
        source_until.insert("new".into(), 120);
        state.session.holds.push(Hold {
            agent: String::new(),
            key: bg_key(""),
            kind: HoldKind::Background {
                sources,
                task_ids: BTreeMap::new(),
                source_until,
            },
            since: 100,
            until: 120,
        });
        assert!(has_retained_task_in_subtree(&state, "", 110));
        expire_stale(&mut state, 110);
        let HoldKind::Background { sources, .. } = &state.session.holds[0].kind else {
            panic!("expected bg hold");
        };
        assert!(!sources.contains_key("old"));
        assert!(sources.contains_key("new"));
    }
}
