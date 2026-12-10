//! `AfterTool` hook handling: hold release, version recording, lazy `.seen.json`
//! loading, explicit landing signals, HEAD observation, word delivery, and read/look
//! tracking.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold;
use super::hook::{Call, has_due_landing_failure, record_agent_head};
use super::hook_land::maybe_land_after_tool;
use super::looklog;
use super::note::agent_of;
use super::record;
use super::reverted;
use super::snapshot::Snapshot;
use super::state::{DirState, Locked};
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
        || !state.landing.reverted.is_empty()
        || state.inbox.stirred.is_some()
}

fn need_seen_for_after_tool(
    call: &Call,
    state: &DirState,
    reads: &[String],
    read_ranges: &[(String, usize, usize)],
    step: &record::Step,
) -> bool {
    !reads.is_empty()
        || !read_ranges.is_empty()
        || !step.files.is_empty()
        || state.inbox.stirred.is_some()
        || step
            .snapshot
            .as_ref()
            .is_some_and(|s| needs_seen_for_refresh(state, s))
        || (!step.touched
            && !state.landing.batch.is_empty()
            && state.landing.idle_steps.saturating_add(1)
                >= Config::load_for(&call.place).idle_steps)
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
) -> Result<Reply, String> {
    let Some(tool) = call.event.tool.as_ref() else {
        return Ok(Reply::Nothing);
    };
    let agent = agent_of(call.event);
    let prev_agent_head = locked.state.session.agent_heads.get(&agent).cloned();
    let call_seq = locked.state.session.hook_seq;
    let held_before = hold::has_open_task(&locked.state, at);
    hold::on_after_tool(
        &mut locked.state,
        &call.place,
        call.host,
        tool,
        &agent,
        at,
        call_seq,
    );
    let freed = held_before && !hold::has_open_task(&locked.state, at);

    let (reads, read_ranges) = collect_reads(call, tool);
    let step = record::after_tool(&locked.state, &call.place, &call.aigit, tool);
    if need_seen_for_after_tool(call, &locked.state, &reads, &read_ranges, &step) {
        locked.ensure_seen_loaded()?;
    }
    note_looks(call, &mut locked.state, &agent, tool);

    let state = &mut locked.state;
    let actor = state.actor_role(call.event, at);
    state.wrote(&agent, &step.files);
    if state.landing.revert_hold
        && (step.touched || !step.files.is_empty())
        && !step.catch_up_only
        && reverted::all_told(state)
    {
        state.landing.clear_revert_hold();
    }
    let head = step.snapshot.as_ref().and_then(|snap| snap.head.clone());
    let (mut snap, fast_head) = resolve_after_tool_snapshot(
        call,
        state,
        &agent,
        &step,
        &reads,
        &read_ranges,
        head.as_deref(),
    );
    let observed_head = head
        .or_else(|| snap.as_ref().and_then(|s| s.head.clone()))
        .or_else(|| fast_head.clone());
    let boundary_files = maybe_land_after_tool(
        call,
        state,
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
    if let Some(snap) = &snap {
        record::observe(
            state,
            snap,
            observed_head.clone().or_else(|| snap.head.clone()),
        );
    } else if let Some(h) = &observed_head {
        state.repo.head = Some(h.clone());
    }
    let final_head = state.repo.head.clone().or(observed_head);
    record_agent_head(state, &agent, final_head.as_deref());

    let reply = deliver_after_tool(
        call,
        state,
        &agent,
        &step.files,
        &boundary_files,
        &reads,
        &read_ranges,
        main_warnings,
    );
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
    Ok(reply)
}

#[allow(clippy::too_many_arguments)]
fn deliver_after_tool(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    step_files: &[String],
    boundary_files: &[String],
    reads: &[String],
    read_ranges: &[(String, usize, usize)],
    main_warnings: &[String],
) -> Reply {
    for warn in main_warnings {
        state.queue_unattached_note(agent, warn.clone());
    }
    let combined: Vec<String>;
    let changed = if boundary_files.is_empty() {
        step_files
    } else {
        combined = step_files
            .iter()
            .chain(boundary_files.iter())
            .cloned()
            .collect();
        combined.as_slice()
    };
    deliver::say_read(
        state,
        call.host,
        call.event,
        agent,
        changed,
        reads,
        read_ranges,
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
    head: Option<&str>,
) -> (Option<Snapshot>, Option<String>) {
    let mut snap = step.snapshot.clone();
    let fast_head = if head.is_some() {
        None
    } else {
        call.place.head_fast()
    };
    let cur_head = head.or(fast_head.as_deref());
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
        && (state.inbox.stirred.is_some() || reread_after_move || has_due_landing_failure(state))
    {
        snap = call.aigit.status().ok().map(|v| Snapshot::from(&v));
    }
    if let Some(snap) = &snap {
        refresh(state, &call.place, &call.aigit, snap);
        conflict::peers(state, &call.aigit, snap, &step.files);
    }
    (snap, fast_head)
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
