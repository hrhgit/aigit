//! `AfterTool` hook handling: hold release, version recording, lazy `.seen.json`
//! loading, explicit landing signals, HEAD observation, word delivery, and read/look
//! tracking.

use super::config::Config;
use super::conflict;
use super::delivery;
use super::delivery::note::{agent_of, recipient_of};
use super::hold;
use super::hook::{Call, has_due_landing_failure, record_agent_head};
use super::landing;
use super::looklog;
use super::origin;
use super::record;
use super::snapshot::Snapshot;
use super::state::{DirState, Locked};
use super::who;
use crate::contract::{Reply, Tool};

/// Whether `refresh` on `snap` could read `session.seen` or `session.writers`.
fn needs_seen_for_refresh(state: &DirState, snap: &Snapshot) -> bool {
    let caught_up_pending = match (&snap.caught_up_from, &snap.base) {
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
        || !snap.main_conflict.is_empty()
        || !snap.peers.is_empty()
        || snap.last_entry.is_some()
        || state.inbox.stirred.is_some()
}

fn need_seen_for_after_tool(
    call: &Call,
    state: &DirState,
    reads: &[String],
    read_ranges: &[(String, usize, usize)],
    step: &record::Step,
    moved: bool,
) -> bool {
    moved
        || state.session.has_origins
        || !reads.is_empty()
        || !read_ranges.is_empty()
        || !step.files.is_empty()
        || state.inbox.stirred.is_some()
        || step
            .snapshot
            .as_ref()
            .is_some_and(|s| needs_seen_for_refresh(state, s))
        || landing::needs_seen_after_tool(state, step.touched, || {
            Config::load_for(&call.place).idle_steps
        })
}

fn collect_reads(call: &Call, tool: &Tool) -> (Vec<String>, Vec<(String, usize, usize)>) {
    if tool.ok != Some(true) {
        return (Vec::new(), Vec::new());
    }
    let reads = tool
        .reads
        .iter()
        .filter_map(|p| call.place.relative(p))
        .collect();
    let ranges = tool
        .read_ranges
        .iter()
        .filter_map(|r| {
            call.place
                .relative(&r.path)
                .map(|rel| (rel, r.start, r.end))
        })
        .collect();
    (reads, ranges)
}

/// After a tool: update holds before any landing `enqueue` (M-02), record the
/// version, lazily load `.seen.json` only when needed (M-24), evaluate explicit
/// landing boundaries, record HEAD for this agent, and deliver words.
pub(super) fn after_tool(
    call: &Call,
    locked: &mut Locked,
    at: u64,
    main_warnings: &[String],
) -> Result<(Reply, Vec<origin::Origin>), String> {
    let Some(tool) = call.event.tool.as_ref() else {
        return Ok((Reply::Nothing, Vec::new()));
    };
    let agent = agent_of(call.event);
    let prev_agent_head = locked.state.session.agent_heads.get(&agent).cloned();
    let call_seq = locked.state.session.hook_seq;
    let held_before = hold::has_open_task(&locked.state, at);
    hold::on_after_tool(
        &mut locked.state,
        &call.place,
        call.before_model,
        tool,
        &agent,
        at,
        call_seq,
    );
    let freed = held_before && !hold::has_open_task(&locked.state, at);

    let (reads, read_ranges) = collect_reads(call, tool);
    let step = record::after_tool(&locked.state, &call.place, &call.aigit, tool);
    if let Err(e) = who::record(&call.place, &step, call.event) {
        eprintln!("aigit-agent: {e}");
    }
    let head = step.snapshot.as_ref().and_then(|snap| snap.head.clone());
    let fast_head = if head.is_none() {
        call.place.head_fast()
    } else {
        None
    };
    let current = head.as_deref().or(fast_head.as_deref());
    let moved = matches!((current, locked.state.repo.head.as_deref()), (Some(new), Some(old)) if new != old);
    if need_seen_for_after_tool(call, &locked.state, &reads, &read_ranges, &step, moved) {
        locked.ensure_seen_loaded()?;
    }
    note_looks(call, &mut locked.state, &agent, tool);

    let state = &mut locked.state;
    let actor = state.actor_role(call.event, at);
    state.wrote(&agent, &step.files);
    let mut snap = resolve_after_tool_snapshot(
        call,
        state,
        &agent,
        &step,
        &reads,
        &read_ranges,
        current,
        moved,
    );
    let observed_head = head
        .or_else(|| snap.as_ref().and_then(|s| s.head.clone()))
        .or_else(|| fast_head.clone());
    let commit_boundary = landing::after_tool(
        call,
        locked,
        &actor,
        &agent,
        tool,
        &step,
        prev_agent_head.as_deref(),
        observed_head.as_deref(),
        &mut snap,
        freed,
        || Config::load_for(&call.place),
    );
    let state = &mut locked.state;
    // Landing may have followed main first (`missed_landing`): `snap` is then
    // the status after following, and its `HEAD` is newer than the one seen
    // after the tool.
    let observed_head = snap.as_ref().and_then(|s| s.head.clone()).or(observed_head);
    if let Some(snap) = &snap {
        record::observe(state, snap, observed_head.clone());
    } else if let Some(h) = &observed_head {
        state.repo.head = Some(h.clone());
    }
    let final_head = state.repo.head.clone().or(observed_head);
    record_agent_head(state, &agent, final_head.as_deref());

    let recipient = recipient_of(call.event);
    let reply = deliver_after_tool(
        call,
        state,
        recipient,
        &step.files,
        commit_boundary,
        &reads,
        &read_ranges,
        main_warnings,
    );
    let hits = if call.replies.context {
        origin::collect(&call.place, tool, state, &agent, &step.files)
    } else {
        Vec::new()
    };
    record_seen(
        call,
        state,
        &agent,
        snap.as_ref(),
        fast_head.as_deref(),
        &reads,
        &step.files,
    );
    state.set_last_files(&agent, step.files);
    Ok((reply, hits))
}

#[allow(clippy::too_many_arguments)]
fn deliver_after_tool(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    step_files: &[String],
    commit_boundary: bool,
    reads: &[String],
    read_ranges: &[(String, usize, usize)],
    main_warnings: &[String],
) -> Reply {
    for warn in main_warnings {
        state.queue_unattached_note(agent, warn.clone());
    }
    delivery::hook::say_read(
        state,
        call.carry(),
        call.event,
        agent,
        step_files,
        reads,
        read_ranges,
        commit_boundary,
        || Config::load_for(&call.place).wait,
    )
}

/// Fetch `Snapshot` for a read-only tool when events marked the directory or HEAD
/// moved since a read file was last seen, then refresh notes and peers.
fn resolve_after_tool_snapshot(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    step: &record::Step,
    reads: &[String],
    read_ranges: &[(String, usize, usize)],
    cur_head: Option<&str>,
    moved: bool,
) -> Option<Snapshot> {
    let mut snap = step.snapshot.clone();
    let reread_after_move = snap.is_none()
        && cur_head.is_some_and(|h| {
            state.session.seen.get(agent).is_some_and(|seen| {
                reads
                    .iter()
                    .map(String::as_str)
                    .chain(read_ranges.iter().map(|(p, _, _)| p.as_str()))
                    .any(|p| seen.get(p).is_some_and(|old| old != h))
            })
        });
    if snap.is_none()
        && (state.inbox.stirred.is_some()
            || moved
            || reread_after_move
            || has_due_landing_failure(state))
    {
        snap = call.aigit.status().ok().map(|v| Snapshot::from(&v));
    }
    if let Some(snap) = &snap {
        delivery::refresh::refresh(state, &call.place, &call.aigit, snap);
        conflict::peers(state, &call.place, &call.aigit, snap, &step.files);
    }
    snap
}

/// Record what this step read or wrote AFTER `refresh` and `say_read`, so
/// files first read after a catch-up record the new HEAD and never trigger
/// a false "changed since you read it" note later.
fn record_seen(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    snap: Option<&Snapshot>,
    fast_head: Option<&str>,
    reads: &[String],
    files: &[String],
) {
    if reads.is_empty() && files.is_empty() {
        return;
    }
    let seen_head = snap
        .and_then(|s| s.head.as_deref())
        .or(fast_head)
        .or(state.repo.head.as_deref())
        .map(str::to_string)
        .or_else(|| record::head(&call.place));
    if let Some(h) = seen_head.as_deref() {
        state.note_seen(agent, h, reads);
        state.note_seen(agent, h, files);
    }
}

/// Record what a reading or searching tool looked in, relative to the workdir;
/// paths outside it, and the whole directory, are not recorded.
/// A call that failed looked at nothing.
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
    if let Err(e) = looklog::record(&call.place.data(), state, &looks) {
        eprintln!("aigit-agent: {e}");
    }
}
