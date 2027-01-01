//! `BeforeTool` hold pre-acquisition, verification-start version snapshots,
//! source notes for planned writes, and unified cross-directory visitor
//! hold/write handling. A write is never refused here: what a whole-file
//! write drops is said in its result (`overwrite`).

use super::config::Config;
use super::conflict;
use super::delivery;
use super::delivery::note::{agent_of, recipient_of};
use super::hold::{self, BgSource};
use super::hook::{Call, record_agent_head, snapshot_now_at};
use super::place::Place;
use super::record;
use super::run::now;
use super::session;
use super::state::{self, DirState};
use crate::contract::{HookEvent, HookInput, HookResolvers, Reply, Tool};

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

/// A planned write may trigger a context note without taking a hold. A
/// refused command consumes no notes or holds.
pub(super) fn before_tool(
    call: &Call,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    tool: &Tool,
    visitor: bool,
) -> Result<Reply, String> {
    let place = &call.place;
    let event = call.event;
    let queued = if visitor && input.command_origin.is_none() {
        None
    } else {
        super::test_queue::before(place, input.replies, tool)
    };
    let needs_hold = tool.background != Some(false) || input.foreground_hold;
    let runner_holds = matches!(queued, Some(Reply::Rewrite { .. }))
        || tool
            .command
            .as_deref()
            .is_some_and(super::check_cmd::holds_itself);
    let preview = !visitor && input.replies.context && tool.has_write_paths();
    let write_paths = if !visitor && event.subagent.is_none() {
        planned_write_paths(place, tool)
    } else {
        Vec::new()
    };
    let run_on_write = !write_paths.is_empty() && !Config::load_for(place).on_write.is_empty();
    if !needs_hold && !preview && !run_on_write && queued.is_none() {
        return Ok(Reply::Nothing);
    }
    if visitor && (!needs_hold || runner_holds || queued.is_some()) {
        return Ok(queued.unwrap_or(Reply::Nothing));
    }
    let at = now();
    let mut locked = state::lock_light(&place.data(), &place.root.to_string_lossy())?;
    if visitor {
        hold::expire_stale(&mut locked.state, at);
        acquire_before_tool_hold(
            &mut locked.state,
            place,
            tool,
            &visitor_agent(event),
            true,
            at,
            Config::load_for(place),
        );
        locked.save(false)?;
        return Ok(Reply::Nothing);
    }
    let Some(mut locked) = session::preflight(locked, place, event, resolvers.binding(), at)?
    else {
        return Ok(Reply::Nothing);
    };
    // Refused calls may never have an AfterTool. Only the accepted invocation
    // gets a hold and a verification-start snapshot.
    if let Some(reply @ Reply::Deny { .. }) = queued {
        return Ok(reply);
    }
    let agent = locked.state.session.actor(event);
    if needs_hold {
        hold::expire_stale(&mut locked.state, at);
        let Some(next) = session::enter(locked, place, input, resolvers, at)? else {
            return Ok(Reply::Nothing);
        };
        locked = next;
    }
    // A follow can have written the new file before updating the local HEAD.
    // Read the actual follow interval when either ref has advanced.
    let repo = &locked.state.repo;
    let refresh_files = preview
        && (locked.state.inbox.stirred.is_some()
            || (repo.head.is_some() && place.head_fast() != repo.head)
            || (repo.main.is_some() && place.main_fast() != repo.main));
    if refresh_files {
        locked.ensure_seen_loaded()?;
        snapshot_now_at(place, &call.aigit, &mut locked.state);
    }
    let mut save = needs_hold || refresh_files;
    if needs_hold {
        if let Some(head) = place.head_fast() {
            record_agent_head(&mut locked.state, &agent, Some(&head));
            super::landing::on_tool_head(&mut locked.state, &agent, tool.id.as_deref(), head);
        }
        // A check still needs its starting version even while waiting for a slot.
        let config = Config::load_for(place);
        let record_start = if runner_holds {
            true
        } else {
            acquire_before_tool_hold(&mut locked.state, place, tool, &agent, false, at, config)
        };
        if record_start && tool.command.is_some() {
            super::landing::on_check_start(&mut locked.state, &agent, tool, place, &config.checks);
        }
    }
    let context = if preview && locked.state.session.has_origins {
        locked.ensure_seen_loaded()?;
        call.ticket.bind(place);
        let context = delivery::hook::say_files(&mut locked.state, call, &[], &[], &[], false);
        save |= !context.is_empty();
        context
    } else {
        Default::default()
    };
    if run_on_write && tool.id.is_some() {
        locked.state.session.last_write_hook_tool = tool.id.clone();
        save = true;
    }
    if tool.has_write_paths() && !locked.state.session.peers.is_empty() {
        locked
            .state
            .session
            .mark_writing(&agent, at, Config::load_for(place).foreground_hold);
        save = true;
    }
    if save {
        locked.save(false)?;
    }
    drop(locked);
    let reply = queued.unwrap_or_else(|| context.reply(place, call.ticket));
    if run_on_write {
        let notes = super::turn_start::on_write(place, event, at, "before", &write_paths);
        if !notes.is_empty() && input.replies.context {
            return Ok(delivery::hook::inline_warnings(
                input.replies,
                reply,
                &notes,
            ));
        }
    }
    Ok(reply)
}

fn planned_write_paths(place: &Place, tool: &Tool) -> Vec<String> {
    let mut paths = Vec::new();
    for path in tool
        .writes
        .iter()
        .flatten()
        .chain(tool.whole_file_writes.iter())
    {
        if let Some(rel) = place.relative(path)
            && !paths.contains(&rel)
        {
            paths.push(rel);
        }
    }
    paths
}

fn acquire_before_tool_hold(
    state: &mut DirState,
    place: &Place,
    tool: &Tool,
    agent: &str,
    visitor: bool,
    at: u64,
    config: &Config,
) -> bool {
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
    hold::on_after_tool(state, call, tool, &v_agent, at, at);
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
