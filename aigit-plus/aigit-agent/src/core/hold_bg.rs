//! Per-source background hold management (`BgSource`, per-source expiry
//! `source_until`, single-call batch promotion, selective refresh, and TTL
//! tightening so adding a new task never extends an older unclosed source).

use super::super::place::Place;
use super::super::state::{BgState, DirState, Hold, HoldKind};
use super::{
    bg_key, clean_opt, expire_stale_with_place, fg_matches, kernel_acquire,
    release_agent_background, release_by_tool_or_task,
};
use std::collections::{BTreeMap, BTreeSet};

const TURN_END_SOURCE: &str = "turn-end";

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

/// Remove expired sources from a `Background` hold; returns `true` when empty.
pub(super) fn prune_bg_sources(h: &mut Hold, at: u64) -> bool {
    let fallback = h.until;
    let HoldKind::Background {
        sources,
        task_ids,
        source_until,
    } = &mut h.kind
    else {
        return false;
    };
    sources.retain(|k, _| source_expiry(source_until, k, fallback).saturating_add(1) > at);
    source_until.retain(|k, _| sources.contains_key(k));
    task_ids.retain(|_, src| sources.contains_key(src));
    sources.is_empty()
}

/// Own expiry of background source `key`; entries without one (older state
/// files) fall back to the hold's shared `until`.
fn source_expiry(source_until: &BTreeMap<String, u64>, key: &str, fallback: u64) -> u64 {
    source_until.get(key).copied().unwrap_or(fallback)
}

fn bg_live_max_until(state: &DirState, agent: &str, at: u64) -> u64 {
    state
        .session
        .holds
        .iter()
        .filter(|h| h.agent == agent && h.is_live(at))
        .filter_map(|h| match &h.kind {
            HoldKind::Background {
                sources,
                source_until,
                ..
            } => sources
                .keys()
                .map(|k| source_expiry(source_until, k, h.until))
                .filter(|u| u.saturating_add(1) > at)
                .max(),
            HoldKind::ForegroundTool { .. } => None,
        })
        .max()
        .unwrap_or(0)
}

fn acquire_bg_window(
    state: &DirState,
    place: &Place,
    agent: &str,
    at: u64,
    secs: u64,
) -> Option<(String, u64, u64)> {
    let key = bg_key(agent);
    let target_secs = bg_live_max_until(state, agent, at)
        .saturating_sub(at)
        .max(secs);
    let kernel_until = kernel_acquire(&place.root, &key, target_secs)?;
    let entry_until = if target_secs == secs {
        kernel_until
    } else {
        at.saturating_add(secs).min(kernel_until)
    };
    Some((key, kernel_until, entry_until))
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
    expire_stale_with_place(state, place, at);
    if secs == 0 {
        release_agent_background(state, place, agent, at);
        return;
    }
    let Some((key, kernel_until, entry_until)) = acquire_bg_window(state, place, agent, at, secs)
    else {
        return;
    };
    upsert_bg_hold(
        state,
        agent,
        key,
        at,
        kernel_until,
        |sources, task_ids, source_until| {
            apply_bg_source(source, entry_until, sources, task_ids, source_until);
        },
    );
}

/// Promote `K` foreground holds into `agent`'s background hold using ONE
/// `aigit hold` call for `bg_key(agent)`. When `confirm_pending` is true
/// (at `TurnEnd(background: true)`), any existing `Pending` sources on that
/// hold are also upgraded to `Confirmed` in the same call. `secs == 0` releases
/// instead.
pub(in super::super) fn promote_to_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    items: Vec<(String, Option<String>)>,
    confirm_pending: bool,
    at: u64,
    secs: u64,
) {
    if items.is_empty() {
        return;
    }
    expire_stale_with_place(state, place, at);
    if secs == 0 {
        release_agent_background(state, place, agent, at);
        return;
    }
    let Some((key, kernel_until, entry_until)) = acquire_bg_window(state, place, agent, at, secs)
    else {
        return;
    };
    upsert_bg_hold(
        state,
        agent,
        key,
        at,
        kernel_until,
        |sources, task_ids, source_until| {
            if confirm_pending {
                for (k, st) in sources.iter_mut() {
                    if *st == BgState::Pending {
                        *st = BgState::Confirmed;
                        source_until.insert(k.clone(), entry_until);
                    }
                }
            }
            for (tool_id, task_id) in items {
                insert_source(
                    tool_id,
                    BgState::Confirmed,
                    task_id,
                    entry_until,
                    sources,
                    task_ids,
                    source_until,
                );
            }
        },
    );
}

/// Refresh an existing task or background hold for `agent`. When `task_id` is
/// given, refreshes only the matching task/source without extending unrelated
/// tasks. `secs == 0` releases the target hold instead.
pub(in super::super) fn refresh_background(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    task_id: Option<&str>,
    at: u64,
    secs: u64,
) {
    expire_stale_with_place(state, place, at);
    let clean_tid = clean_opt(task_id);
    if secs == 0 {
        if clean_tid.is_some() {
            release_by_tool_or_task(state, place, agent, None, clean_tid, at);
        } else {
            release_agent_background(state, place, agent, at);
        }
        return;
    }
    if let Some(tid) = clean_tid {
        if refresh_bg_source(state, place, agent, tid, at, secs) {
            return;
        }
        if let Some(h) = state
            .session
            .holds
            .iter_mut()
            .find(|h| fg_matches(h, agent, None, Some(tid)))
            && let Some(until) = kernel_acquire(&place.root, &h.key, secs)
        {
            h.since = at;
            h.until = until;
        }
        return;
    }
    let exists = state
        .session
        .holds
        .iter()
        .any(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }));
    if !exists {
        return;
    }
    let Some((_, kernel_until, entry_until)) = acquire_bg_window(state, place, agent, at, secs)
    else {
        return;
    };
    if let Some(h) = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
    {
        h.since = at;
        h.until = kernel_until;
        if let HoldKind::Background {
            sources,
            source_until,
            ..
        } = &mut h.kind
        {
            for k in sources.keys() {
                source_until.insert(k.clone(), entry_until);
            }
        }
    }
}

fn refresh_bg_source(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tid: &str,
    at: u64,
    secs: u64,
) -> bool {
    let matched_key = state.session.holds.iter().find_map(|h| {
        if h.agent != agent {
            return None;
        }
        let HoldKind::Background {
            sources, task_ids, ..
        } = &h.kind
        else {
            return None;
        };
        task_ids
            .get(tid)
            .filter(|src| sources.contains_key(*src))
            .cloned()
            .or_else(|| sources.contains_key(tid).then(|| tid.to_string()))
            .or_else(|| {
                sources
                    .contains_key(TURN_END_SOURCE)
                    .then(|| TURN_END_SOURCE.to_string())
            })
    });
    let Some(src_key) = matched_key else {
        return false;
    };
    let Some((_, kernel_until, entry_until)) = acquire_bg_window(state, place, agent, at, secs)
    else {
        return true;
    };
    if let Some(h) = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
    {
        h.since = at;
        h.until = kernel_until;
        if let HoldKind::Background { source_until, .. } = &mut h.kind {
            source_until.insert(src_key, entry_until);
        }
    }
    true
}

fn upsert_bg_hold(
    state: &mut DirState,
    agent: &str,
    key: String,
    at: u64,
    until: u64,
    update: impl FnOnce(
        &mut BTreeMap<String, BgState>,
        &mut BTreeMap<String, String>,
        &mut BTreeMap<String, u64>,
    ),
) {
    if let Some(h) = state
        .session
        .holds
        .iter_mut()
        .find(|h| h.agent == agent && matches!(h.kind, HoldKind::Background { .. }))
    {
        h.since = at;
        h.until = until;
        if let HoldKind::Background {
            sources,
            task_ids,
            source_until,
        } = &mut h.kind
        {
            update(sources, task_ids, source_until);
        }
        return;
    }
    let mut sources = BTreeMap::new();
    let mut task_ids = BTreeMap::new();
    let mut source_until = BTreeMap::new();
    update(&mut sources, &mut task_ids, &mut source_until);
    state.session.holds.push(Hold {
        agent: agent.to_string(),
        key,
        kind: HoldKind::Background {
            sources,
            task_ids,
            source_until,
        },
        since: at,
        until,
    });
}

fn apply_bg_source(
    source: BgSource,
    entry_until: u64,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
    source_until: &mut BTreeMap<String, u64>,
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
            insert_source(
                key,
                BgState::Pending,
                task_id,
                entry_until,
                sources,
                task_ids,
                source_until,
            );
        }
        BgSource::ConfirmedAfterTool {
            tool_id,
            task_id,
            call_seq,
        } => {
            let key = clean_opt(tool_id.as_deref())
                .map(str::to_string)
                .unwrap_or_else(|| format!("after:{call_seq}"));
            insert_source(
                key,
                BgState::Confirmed,
                task_id,
                entry_until,
                sources,
                task_ids,
                source_until,
            );
        }
        BgSource::ConfirmedTurnEnd => {
            for (k, st) in sources.iter_mut() {
                *st = BgState::Confirmed;
                source_until.insert(k.clone(), entry_until);
            }
            if sources.is_empty() {
                sources.insert(TURN_END_SOURCE.to_string(), BgState::Confirmed);
                source_until.insert(TURN_END_SOURCE.to_string(), entry_until);
            }
        }
    }
}

fn insert_source(
    source_key: String,
    bg_state: BgState,
    task_id: Option<String>,
    entry_until: u64,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
    source_until: &mut BTreeMap<String, u64>,
) {
    let next = match (sources.get(&source_key).copied(), bg_state) {
        (Some(BgState::Confirmed), _) | (_, BgState::Confirmed) => BgState::Confirmed,
        _ => BgState::Pending,
    };
    sources.insert(source_key.clone(), next);
    source_until.insert(source_key.clone(), entry_until);
    if let Some(task) = clean_opt(task_id.as_deref()) {
        task_ids.insert(task.to_string(), source_key);
    }
}

fn remove_source(
    source_key: &str,
    sources: &mut BTreeMap<String, BgState>,
    task_ids: &mut BTreeMap<String, String>,
    source_until: &mut BTreeMap<String, u64>,
) -> bool {
    let removed = sources.remove(source_key).is_some();
    if removed {
        source_until.remove(source_key);
        task_ids.retain(|_, v| v != source_key);
    }
    removed
}

/// Remove matching `(tool_id, task_id)` source(s) from `agent`'s background
/// hold, tightening or releasing the kernel hold as needed.
pub(super) fn remove_bg_by_tool_or_task(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool_id: Option<&str>,
    task_id: Option<&str>,
    at: u64,
) -> bool {
    let clean_tool = clean_opt(tool_id);
    let clean_task = clean_opt(task_id);
    if clean_tool.is_none() && clean_task.is_none() {
        return false;
    }
    let mut matched = false;
    for h in &mut state.session.holds {
        if h.agent != agent {
            continue;
        }
        if let HoldKind::Background {
            sources,
            task_ids,
            source_until,
        } = &mut h.kind
        {
            if let Some(id) = clean_tool {
                matched |= remove_source(id, sources, task_ids, source_until);
            }
            if let Some(tid) = clean_task {
                if let Some(src_key) = task_ids.remove(tid) {
                    matched |= remove_source(&src_key, sources, task_ids, source_until);
                } else {
                    matched |= remove_source(tid, sources, task_ids, source_until);
                }
            }
        }
    }
    if matched {
        sync_bg_hold_ttl(state, place, agent, at);
    }
    matched
}

/// Tighten or release `agent`'s `Background` hold after removing/pruning sources.
pub(super) fn sync_bg_hold_ttl(state: &mut DirState, place: &Place, agent: &str, at: u64) {
    let mut should_release = false;
    let mut shrink_to: Option<(String, u64)> = None;
    for h in &mut state.session.holds {
        if h.agent != agent || !matches!(h.kind, HoldKind::Background { .. }) {
            continue;
        }
        if prune_bg_sources(h, at) {
            should_release = true;
            continue;
        }
        let fallback = h.until;
        let HoldKind::Background {
            sources,
            source_until,
            ..
        } = &h.kind
        else {
            continue;
        };
        // Pruning left only live sources; tighten the shared kernel expiry to
        // the latest of them so a finished newer task stops extending older ones.
        let max_until = sources
            .keys()
            .map(|k| source_expiry(source_until, k, fallback))
            .max()
            .unwrap_or(0);
        if max_until < h.until {
            if max_until <= at {
                should_release = true;
            } else {
                shrink_to = Some((h.key.clone(), max_until));
            }
        }
    }
    if should_release {
        release_agent_background(state, place, agent, at);
    } else if let Some((key, target_until)) = shrink_to
        && let Some(shrunk) = kernel_acquire(&place.root, &key, target_until.saturating_sub(at))
        && let Some(h) = state
            .session
            .holds
            .iter_mut()
            .find(|h| h.agent == agent && h.key == key)
    {
        h.until = shrunk.min(target_until);
    }
}

/// Strip `BgState::Pending` entries from matching agents' background holds,
/// tightening or releasing any affected background hold.
pub(in super::super) fn strip_pending_bg(
    state: &mut DirState,
    place: &Place,
    at: u64,
    pred: impl Fn(&str) -> bool,
) {
    let mut touched = BTreeSet::new();
    for h in &mut state.session.holds {
        if !pred(&h.agent) {
            continue;
        }
        if let HoldKind::Background {
            sources,
            task_ids,
            source_until,
        } = &mut h.kind
        {
            let before = sources.len();
            sources.retain(|_, st| *st == BgState::Confirmed);
            source_until.retain(|k, _| sources.contains_key(k));
            task_ids.retain(|_, src| sources.contains_key(src));
            if sources.len() != before || sources.is_empty() {
                touched.insert(h.agent.clone());
            }
        }
    }
    for agent in touched {
        sync_bg_hold_ttl(state, place, &agent, at);
    }
}
