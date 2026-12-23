//! `BeforeTool` whole-file overwrite guard, hold pre-acquisition,
//! verification-start version snapshots, and unified cross-directory visitor
//! hold/write handling.

use super::caught_up;
use super::config::Config;
use super::conflict;
use super::delivery;
use super::delivery::note::{CORE, agent_of, path_matches, recipient_of};
use super::hold::{self, BgSource};
use super::hook::{Call, record_agent_head, snapshot_now_at};
use super::origin;
use super::place::Place;
use super::record;
use super::run::now;
use super::session;
use super::state::{self, DirState};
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
pub(super) fn before_tool(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    tool: &Tool,
) -> Result<Reply, String> {
    let event = &input.event;
    let needs_hold = tool.background != Some(false) || input.foreground_hold;
    let has_whole_write = input.replies.deny && !tool.whole_file_writes.is_empty();
    if !needs_hold && !has_whole_write {
        return Ok(Reply::Nothing);
    }

    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return Ok(Reply::Nothing);
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(target_place) => (target_place, true),
        Target::OutsideMainWrite => return Ok(Reply::Nothing),
    };

    let existing_writes = if !visitor && has_whole_write {
        existing_whole_file_writes(&place, tool)
    } else {
        Vec::new()
    };
    if existing_writes.is_empty() && !needs_hold {
        return Ok(Reply::Nothing);
    }

    prepare_tool(
        input,
        resolvers,
        tool,
        &place,
        visitor,
        needs_hold,
        &existing_writes,
    )
}

/// If an existing file needs a new snapshot, record this hook before
/// refreshing it. Otherwise a hold, if requested, records the hook once.
fn prepare_tool(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    tool: &Tool,
    place: &Place,
    visitor: bool,
    needs_hold: bool,
    existing_writes: &[String],
) -> Result<Reply, String> {
    let event = &input.event;
    let at = now();
    let mut locked = state::lock_light(&place.data(), &place.root.to_string_lossy())?;
    hold::expire_stale(&mut locked.state, at);
    let agent = if visitor {
        visitor_agent(event)
    } else {
        let Some(next) = session::preflight(locked, place, event, resolvers.binding(), at)? else {
            return Ok(Reply::Nothing);
        };
        locked = next;
        let agent = agent_of(event);
        let mut entered = false;
        if !existing_writes.is_empty() {
            match locked.ensure_seen_loaded() {
                Err(e) => eprintln!("aigit-agent: {e}"),
                Ok(()) => {
                    let refresh = needs_snapshot(&locked.state, place, &agent, existing_writes);
                    if refresh {
                        let Some(next) = session::enter(locked, place, input, resolvers, at, true)?
                        else {
                            return Ok(Reply::Nothing);
                        };
                        locked = next;
                        entered = true;
                        let aigit = Client::new(&place.root);
                        let _ = snapshot_now_at(place, &aigit, &mut locked.state);
                    }
                    let before = locked.state.inbox.notes.len();
                    locked.state.prune_missing_note_paths();
                    let denied = caught_up_block_reason(&locked.state, &agent, existing_writes);
                    if denied.is_some() || !needs_hold {
                        if (refresh || before != locked.state.inbox.notes.len())
                            && let Err(e) = locked.save(false)
                        {
                            eprintln!("aigit-agent: {e}");
                        }
                        return Ok(denied.map_or(Reply::Nothing, |reason| Reply::Deny { reason }));
                    }
                }
            }
        }
        if !needs_hold {
            return Ok(Reply::Nothing);
        }
        if !entered {
            let Some(next) = session::enter(locked, place, input, resolvers, at, false)? else {
                return Ok(Reply::Nothing);
            };
            locked = next;
        }
        if let Some(head) = place.head_fast() {
            record_agent_head(&mut locked.state, &agent, Some(&head));
            super::landing::on_tool_head(&mut locked.state, &agent, tool.id.as_deref(), head);
        }
        agent
    };
    let mut origins = Vec::new();
    if !visitor
        && input.replies.context
        && let Some(paths) = tool.writes.as_ref().filter(|p| !p.is_empty())
    {
        let moved = locked.state.repo.head.is_some() && place.head_fast() != locked.state.repo.head;
        if moved || locked.state.session.has_origins {
            locked.ensure_seen_loaded()?;
            if moved {
                let _ = snapshot_now_at(place, &Client::new(&place.root), &mut locked.state);
            }
            let writes: Vec<_> = paths.iter().filter_map(|p| place.relative(p)).collect();
            origins = origin::collect(place, tool, &mut locked.state, &agent, &writes);
        }
    }
    acquire_before_tool_hold(&mut locked.state, place, tool, &agent, visitor, at);
    locked.save(false)?;
    drop(locked);
    Ok(origin::append(
        place,
        input.replies,
        Reply::Nothing,
        origins,
    ))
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

fn needs_snapshot(state: &DirState, place: &Place, agent: &str, writes: &[String]) -> bool {
    state.inbox.stirred.is_some()
        || place.head_fast().as_deref().is_none_or(|head| {
            state.session.seen.get(agent).is_some_and(|seen| {
                writes
                    .iter()
                    .any(|p| seen.get(p).is_some_and(|old| old != head))
            })
        })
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
    let record_start = if tool.background == Some(true) {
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
        config.background_hold > 0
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
        config.foreground_hold > 0
    };
    if !visitor && record_start && tool.command.is_some() {
        super::landing::on_check_start(state, agent, tool.id.as_deref());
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
        delivery::refresh::refresh(state, &call.place, &call.aigit, snap);
        conflict::peers(state, &call.place, &call.aigit, snap, &step.files);
        record::observe(state, snap, snap.head.clone());
    }
    let recipient = recipient_of(call.event);
    delivery::hook::say_visitor(state, recipient, call.replies, &step.files, || {
        Config::load_for(&call.place).wait
    })
}
