//! `AfterTool` hook handling: hold release, version recording, lazy `.seen.json`
//! loading, explicit landing signals, HEAD observation, word delivery, and read/look
//! tracking.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold;
use super::hook::{Call, has_due_landing_failure, record_agent_head};
use super::hook_land::maybe_land_after_tool;
use super::look::Look;
use super::readlog;
use super::record;
use super::state::{DirState, Locked};
use super::word::agent_of;
use crate::contract::{Reply, Tool};

/// Whether `refresh` on `look` could read `session.seen` or `session.writers`.
fn needs_seen_for_refresh(state: &DirState, look: &Look) -> bool {
    let caught_up_pending = match (&look.caught_up_from, &look.base) {
        (Some(from), Some(base)) => {
            let start = match &state.repo.caught_told {
                Some((told_from, told_to)) if told_from == from => told_to.as_str(),
                _ => from.as_str(),
            };
            start != base.as_str()
        }
        _ => false,
    };
    caught_up_pending
        || !look.main_conflict.is_empty()
        || !look.peers.is_empty()
        || look.last_entry.is_some()
        || state.inbox.stirred.is_some()
}

fn need_seen_for_after_tool(state: &DirState, reads: &[String], step: &record::Step) -> bool {
    !reads.is_empty()
        || !step.files.is_empty()
        || state.inbox.stirred.is_some()
        || step
            .look
            .as_ref()
            .is_some_and(|l| needs_seen_for_refresh(state, l))
}

/// After a tool: update holds before any landing `enqueue` (M-02), record the
/// version, lazily load `.seen.json` only when needed (M-24), evaluate explicit
/// landing boundaries, record HEAD for this agent, and deliver words.
pub(super) fn after_tool(
    call: &Call,
    locked: &mut Locked,
    at: u64,
    main_warnings: &[String],
) -> Result<Reply, String> {
    let Some(tool) = call.event.tool.as_ref() else {
        return Ok(Reply::Nothing);
    };
    let agent = agent_of(call.event);
    let prev_agent_head = locked.state.session.agent_heads.get(&agent).cloned();
    let call_seq = locked.state.session.hook_seq;
    hold::on_after_tool(
        &mut locked.state,
        &call.place,
        call.host,
        tool,
        &agent,
        at,
        call_seq,
    );

    let reads: Vec<String> = tool
        .reads
        .iter()
        .filter(|_| tool.ok == Some(true))
        .filter_map(|p| call.place.relative(p))
        .collect();
    let step = record::after_tool(&locked.state, &call.place, &call.aigit, tool);
    if need_seen_for_after_tool(&locked.state, &reads, &step) {
        locked.ensure_seen_loaded()?;
    }
    note_looks(call, &mut locked.state, &agent, tool);

    let state = &mut locked.state;
    let actor = state.actor_role(call.event, at);
    state.wrote(&agent, &step.files);
    let head = step
        .look
        .as_ref()
        .and_then(|look| record::head_of(&call.place, look));
    let (look, fast_head) =
        resolve_after_tool_look(call, state, &agent, &step, &reads, head.as_deref());
    let cur_head = head
        .as_deref()
        .or_else(|| look.as_ref().and_then(|l| l.head.as_deref()))
        .or(fast_head.as_deref());
    maybe_land_after_tool(
        call,
        state,
        &actor,
        &agent,
        tool,
        &step,
        prev_agent_head.as_deref(),
        cur_head,
        &look,
        || Config::load_for(&call.place),
    );
    let observed_head = cur_head.map(str::to_string);
    if let Some(look) = &look {
        record::observe(
            state,
            look,
            observed_head
                .clone()
                .or_else(|| record::head_of(&call.place, look)),
        );
    } else if let Some(h) = &observed_head {
        state.repo.head = Some(h.clone());
    }
    let final_head = state.repo.head.clone().or(observed_head);
    record_agent_head(state, &agent, final_head.as_deref());

    for warn in main_warnings {
        state.queue_unattached_note(&agent, warn.clone());
    }
    let reply = deliver::say_read(
        state,
        call.host,
        call.event,
        &agent,
        &step.files,
        &reads,
        || Config::load_for(&call.place).wait,
    );
    record_seen(
        call,
        state,
        &agent,
        look.as_ref(),
        fast_head.as_deref(),
        &reads,
        &step.files,
    );
    state.set_last_files(&agent, step.files);
    Ok(reply)
}

/// Fetch `Look` for a read-only tool when events marked the directory or HEAD
/// moved since a read file was last seen, then refresh words and peers.
fn resolve_after_tool_look(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    step: &record::Step,
    reads: &[String],
    head: Option<&str>,
) -> (Option<Look>, Option<String>) {
    let mut look = step.look.clone();
    let fast_head = if head.is_some() {
        None
    } else {
        call.place.head_fast()
    };
    let cur_head = head.or(fast_head.as_deref());
    let reread_after_move = look.is_none()
        && cur_head.is_some_and(|h| {
            state.session.seen.get(agent).is_some_and(|seen| {
                reads
                    .iter()
                    .any(|p| seen.get(p).is_some_and(|old| old != h))
            })
        });
    if look.is_none()
        && (state.inbox.stirred.is_some() || reread_after_move || has_due_landing_failure(state))
    {
        look = call.aigit.status().ok().map(|v| Look::from(&v));
    }
    if let Some(look) = &look {
        refresh(state, &call.place, &call.aigit, look);
        conflict::peers(state, &call.aigit, look, &step.files);
    }
    (look, fast_head)
}

/// Record what this step read or wrote AFTER `refresh` and `say_read`, so
/// files first read after a catch-up record the new HEAD and never trigger
/// a false "changed since you read it" note later.
fn record_seen(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    look: Option<&Look>,
    fast_head: Option<&str>,
    reads: &[String],
    files: &[String],
) {
    if reads.is_empty() && files.is_empty() {
        return;
    }
    let seen_head = look
        .and_then(|l| l.head.as_deref())
        .or(fast_head)
        .or(state.repo.head.as_deref())
        .map(str::to_string)
        .or_else(|| record::head(&call.place));
    if let Some(h) = seen_head.as_deref() {
        state.note_seen(agent, h, reads);
        state.note_seen(agent, h, files);
    }
}

/// Record what a reading or searching tool looked in, relative to the work
/// directory; paths outside it, and the whole directory, are not recorded.
/// A call that failed read nothing.
fn note_looks(call: &Call, state: &mut DirState, agent: &str, tool: &Tool) {
    if tool.ok == Some(false) {
        return;
    }
    let looks: Vec<String> = tool
        .looks
        .iter()
        .filter_map(|p| call.place.relative(p))
        .collect();
    if looks.is_empty() {
        return;
    }
    if state.session.id.is_none() && !agent.is_empty() {
        state.session.look_agent = Some(agent.to_string());
    }
    if let Err(e) = readlog::record(&call.place.data(), state, &looks) {
        eprintln!("aigit-agent: {e}");
    }
}
