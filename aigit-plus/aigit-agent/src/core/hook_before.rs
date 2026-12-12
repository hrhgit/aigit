//! `BeforeTool` whole-file overwrite guard, hold pre-acquisition,
//! verification-start version snapshots, and unified cross-directory visitor
//! hold/write handling.

use super::caught_up;
use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold::{self, BgSource};
use super::hook::{
    Call, handle_late_after_end, is_late_after_end, record_agent_head, seen, snapshot_now_at,
};
use super::note::{CORE, agent_of, path_matches};
use super::place::Place;
use super::record;
use super::run::now;
use super::state::{self, DirState, Locked};
use super::texts;
use super::where_dir::{self, Target};
use crate::contract::{HookEvent, HookInput, HookResolvers, Reply, Tool};
use aigit_plugin_kit::center::Client;
use std::collections::BTreeMap;

/// Deterministic agent id under which a cross-directory visitor's holds are
/// stored in the target directory's `DirState`.
pub(super) fn visitor_agent(event: &HookEvent) -> String {
    let raw = agent_of(event);
    if !raw.is_empty() {
        format!("visitor:{raw}")
    } else if let Some(s) = event
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("visitor:{s}")
    } else {
        "visitor".to_string()
    }
}

/// Handle `BeforeTool`:
/// 1. Block whole-file overwrites of existing local files that have an
///    undelivered `caught-up` note for this agent when this call can carry
///    `Reply::Deny` (without acquiring any hold).
/// 2. Pre-acquire kernel `aigit hold` before a background, async-capable, or
///    foreground shell/multi-file tool starts executing, and snapshot the
///    current version for local foreground shell commands.
pub(super) fn before_tool(input: &HookInput, resolvers: &dyn HookResolvers, tool: &Tool) -> Reply {
    let event = &input.event;
    let needs_hold = tool.background != Some(false) || input.foreground_hold;
    let has_whole_write = input.replies.deny && !tool.whole_file_writes.is_empty();
    if !needs_hold && !has_whole_write {
        return Reply::Nothing;
    }

    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return Reply::Nothing;
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(target_place) => (target_place, true),
        Target::OutsideMainWrite => return Reply::Nothing,
    };

    let existing_writes = if !visitor && has_whole_write {
        existing_whole_file_writes(&place, tool)
    } else {
        Vec::new()
    };
    if existing_writes.is_empty() && !needs_hold {
        return Reply::Nothing;
    }

    let at = now();
    let dir = place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock_light(&place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return Reply::Nothing;
        }
    };
    hold::expire_stale(&mut locked.state, at);

    let mut did_seen = false;
    let mut state_dirty = false;
    if !visitor {
        if is_late_after_end(&locked.state, event) {
            handle_late_after_end(&mut locked, &place, event, at);
            return Reply::Nothing;
        }
        if !existing_writes.is_empty() {
            match run_whole_file_guard(
                input,
                resolvers,
                &place,
                locked,
                &existing_writes,
                at,
                &mut did_seen,
                &mut state_dirty,
            ) {
                GuardStep::Deny(reason) => return Reply::Deny { reason },
                GuardStep::Stop => return Reply::Nothing,
                GuardStep::Continue(next) => locked = next,
            }
        }
    }

    if !needs_hold {
        if state_dirty && let Err(e) = locked.save(false) {
            eprintln!("aigit-agent: {e}");
        }
        return Reply::Nothing;
    }

    finish_before_tool_hold(
        locked, &place, input, resolvers, tool, visitor, did_seen, at,
    );
    Reply::Nothing
}

enum GuardStep {
    Deny(String),
    Stop,
    Continue(Locked),
}

#[allow(clippy::too_many_arguments)]
fn run_whole_file_guard(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    place: &Place,
    locked: Locked,
    existing_writes: &[String],
    at: u64,
    did_seen: &mut bool,
    state_dirty: &mut bool,
) -> GuardStep {
    let local_agent = agent_of(&input.event);
    match check_whole_file_guard(
        input,
        resolvers,
        place,
        locked,
        &local_agent,
        existing_writes,
        at,
        did_seen,
        state_dirty,
    ) {
        Ok(Some((mut next_locked, Some(reason)))) => {
            if *state_dirty && let Err(e) = next_locked.save(false) {
                eprintln!("aigit-agent: {e}");
            }
            GuardStep::Deny(reason)
        }
        Ok(Some((next_locked, None))) => GuardStep::Continue(next_locked),
        Ok(None) => GuardStep::Stop,
        Err((next_locked, e)) => {
            eprintln!("aigit-agent: {e}");
            next_locked.map_or(GuardStep::Stop, GuardStep::Continue)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_before_tool_hold(
    mut locked: Locked,
    place: &Place,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    tool: &Tool,
    visitor: bool,
    did_seen: bool,
    at: u64,
) {
    let event = &input.event;
    let agent = if visitor {
        visitor_agent(event)
    } else {
        if !did_seen {
            locked = match seen(locked, place, input, resolvers, at, false) {
                Ok(Some(locked)) => locked,
                Ok(None) => return,
                Err(e) => {
                    eprintln!("aigit-agent: {e}");
                    return;
                }
            };
        }
        let local_agent = agent_of(event);
        if let Some(head) = place.head_fast() {
            record_agent_head(&mut locked.state, &local_agent, Some(&head));
            let key = hold::tool_key(&local_agent, tool.id.as_deref());
            locked.state.landing.record_tool_head(key, head);
        }
        local_agent
    };
    acquire_before_tool_hold(&mut locked.state, place, tool, &agent, visitor, at);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
}

fn existing_whole_file_writes(place: &Place, tool: &Tool) -> Vec<String> {
    let mut existing = Vec::new();
    for path in &tool.whole_file_writes {
        if let Some(rel) = place.relative(path)
            && std::fs::symlink_metadata(place.root.join(&rel)).is_ok()
            && !existing.contains(&rel)
        {
            existing.push(rel);
        }
    }
    existing
}

/// Check whether any existing file in `existing_writes` has an undelivered
/// `caught-up` note for `agent`, lazily refreshing `caught-up` if `HEAD`
/// advanced since `agent` last saw one of these files or events stirred the dir.
#[allow(clippy::too_many_arguments)]
fn check_whole_file_guard(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    place: &Place,
    mut locked: Locked,
    agent: &str,
    existing_writes: &[String],
    at: u64,
    did_seen: &mut bool,
    state_dirty: &mut bool,
) -> Result<Option<(Locked, Option<String>)>, (Option<Locked>, String)> {
    if let Err(e) = locked.ensure_seen_loaded() {
        return Err((Some(locked), e));
    }
    let cur_head = place.head_fast();
    let needs_refresh = locked.state.inbox.stirred.is_some()
        || cur_head.as_deref().is_none_or(|h| {
            locked
                .state
                .session
                .seen
                .get(agent)
                .is_some_and(|seen_map| {
                    existing_writes
                        .iter()
                        .any(|p| seen_map.get(p).is_some_and(|old| old != h))
                })
        });
    if needs_refresh {
        locked = match seen(locked, place, input, resolvers, at, true) {
            Ok(Some(locked)) => locked,
            Ok(None) => return Ok(None),
            Err(e) => return Err((None, e)),
        };
        *did_seen = true;
        let aigit = Client::new(&place.root);
        let _ = snapshot_now_at(place, &aigit, &mut locked.state);
        *state_dirty = true;
    }
    let before_len = locked.state.inbox.notes.len();
    locked.state.prune_missing_note_paths();
    if locked.state.inbox.notes.len() != before_len {
        *state_dirty = true;
    }
    let reason = caught_up_block_reason(&locked.state, agent, existing_writes);
    Ok(Some((locked, reason)))
}

fn caught_up_block_reason(
    state: &DirState,
    agent: &str,
    existing_writes: &[String],
) -> Option<String> {
    let key = caught_up::key_for(agent);
    let note = state.note(CORE, &key)?;
    if note.finished() {
        return None;
    }
    let hit: Vec<String> = note
        .paths
        .iter()
        .filter(|target| {
            !note.told.contains(target) && existing_writes.iter().any(|f| path_matches(f, target))
        })
        .cloned()
        .collect();
    if hit.is_empty() {
        return None;
    }
    let empty = BTreeMap::new();
    let spots = note.per_file.as_ref().map_or(&empty, |pf| &pf.spots);
    Some(texts::whole_file_write_blocked(&hit, spots))
}

fn acquire_before_tool_hold(
    state: &mut DirState,
    place: &Place,
    tool: &Tool,
    agent: &str,
    visitor: bool,
    at: u64,
) {
    let config = Config::load_for(place);
    if tool.background == Some(true) {
        let call_seq = if visitor { at } else { state.session.hook_seq };
        hold::acquire_background(
            state,
            place,
            agent,
            BgSource::Pending {
                tool_id: tool.id.clone(),
                task_id: tool.task_id.clone(),
                call_seq,
            },
            at,
            config.background_hold,
        );
    } else {
        let may_promote_async = !visitor && tool.background.is_none();
        hold::acquire_foreground(
            state,
            place,
            agent,
            tool.id.as_deref(),
            may_promote_async,
            tool.task_id.clone(),
            at,
            config.foreground_hold,
        );
        if !visitor
            && config.foreground_hold > 0
            && tool.command.is_some()
            && let Some(ver) = state.repo.version.clone()
        {
            let key = hold::tool_key(agent, tool.id.as_deref());
            state.landing.record_check_start(key, ver);
        }
    }
}

/// Cross-directory visitor `AfterTool`: update/release visitor holds in the
/// target directory's `DirState` via the same `hold::on_after_tool` path as
/// local calls, record the written file(s) as a version in the target workdir,
/// and report active notes directly hung on those files without modifying the
/// target's session identity or `looklog`.
pub(super) fn visitor_after_tool(call: &Call, state: &mut DirState, at: u64) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let v_agent = visitor_agent(call.event);
    hold::on_after_tool(
        state,
        &call.place,
        call.before_model,
        tool,
        &v_agent,
        at,
        at,
    );
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    if let Some(snap) = &step.snapshot {
        refresh(state, &call.place, &call.aigit, snap);
        conflict::peers(state, &call.place, &call.aigit, snap, &step.files);
        record::observe(state, snap, snap.head.clone());
    }
    deliver::say_visitor(state, call.replies, &step.files, || {
        Config::load_for(&call.place).wait
    })
}
