//! What the core does at each moment a host calls.

use super::alarms;
use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold;
use super::hook_before::{before_tool_hold, visitor_after_tool};
use super::hook_land::maybe_land_after_tool;
use super::look::Look;
use super::outcome;
use super::place::Place;
use super::premise::Wait;
use super::readlog;
use super::record;
use super::run::{Aigit, now};
use super::state::{self, DirState, IdleState, Locked};
use super::turn;
use super::where_dir::{self, Target};
use super::word::{CORE, agent_of};
use super::words;
use crate::contract::{HookEvent, Host, Moment, Reply, Tool};

pub use super::hook_land::{land_now, may_land};

/// One hook call in one work directory.
pub struct Call<'a> {
    pub host: &'a dyn Host,
    pub event: &'a HookEvent,
    pub place: Place,
    pub aigit: Aigit,
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    if event.moment == Moment::BeforeTool {
        if let Some(tool) = event.tool.as_ref()
            && (tool.background != Some(false) || host.needs_foreground_hold(tool))
        {
            before_tool_hold(host, event, tool);
        }
        return Reply::Nothing;
    }
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return Reply::Nothing;
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(place) => (place, true),
        Target::OutsideMainWrite => {
            let agent = agent_of(event);
            return deliver::deliver_notes(
                host,
                event,
                Reply::Nothing,
                None,
                &agent,
                &resolved.main_warnings,
            );
        }
    };
    let mut call = Call {
        host,
        event,
        aigit: Aigit::new(&place.root),
        place,
    };
    if event.moment == Moment::SessionStart {
        let _ = state::prune_missing(&call.place.data());
    }
    let dir = call.place.root.to_string_lossy().into_owned();
    // Use `lock_light` by default and lazily load `<key>.seen.json` only on
    // paths that read or write `seen`/`writers` (M-24).
    let mut locked = match state::lock_light(&call.place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return Reply::Nothing;
        }
    };
    let at = now();
    if visitor {
        if let Err(e) = locked.ensure_seen_loaded() {
            eprintln!("aigit-agent: {e}");
            return Reply::Nothing;
        }
        call.aigit
            .set_agent(agent_env(host, event, event.session.as_deref()));
        let reply = visitor_after_tool(&call, &mut locked.state, at);
        if let Err(e) = locked.save(false) {
            eprintln!("aigit-agent: {e}");
        }
        drop(locked);
        let agent = agent_of(event);
        return deliver::deliver_notes(
            host,
            event,
            reply,
            resolved.cwd_place.as_ref(),
            &agent,
            &resolved.main_warnings,
        );
    }
    hold::expire_stale(&mut locked.state, at);
    if is_late_after_end(&locked.state, event) {
        handle_late_after_end(&mut locked, &call.place, event, at);
        return Reply::Nothing;
    }
    if let Err(e) = seen(&mut locked, &call.place, host, event, at) {
        eprintln!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    let session_id = locked
        .state
        .session
        .id
        .as_deref()
        .or(event.session.as_deref());
    call.aigit.set_agent(agent_env(host, event, session_id));
    let reply = match &event.moment {
        Moment::SessionStart => {
            if let Err(e) = locked.ensure_seen_loaded() {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
            session_start(&call, &mut locked.state)
        }
        Moment::SessionEnd | Moment::BeforeTool => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel => match due(&call, &mut locked, at) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::AfterTool => match after_tool(&call, &mut locked, at, &resolved.main_warnings) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::TaskUpdate { task_id, state } => {
            let agent = agent_of(event);
            hold::on_task_update(
                &mut locked.state,
                &call.place,
                &agent,
                task_id.as_deref(),
                *state,
                at,
            );
            record_agent_head(&mut locked.state, &agent, call.place.head_fast().as_deref());
            Reply::Nothing
        }
        Moment::TurnEnd => return turn::turn_end(&call, locked, at),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
}

/// Whether `event` is a late arrival for an already-ended session. Handled once
/// at hook entry (`decide` and `before_tool_hold`): releases only this actor's
/// holds without landing, resurrecting `session.ended`, or mutating other state.
pub(super) fn is_late_after_end(state: &DirState, event: &HookEvent) -> bool {
    if state.session.ended.is_none() {
        return false;
    }
    if event.subagent.is_some() {
        return state.session.id.is_some();
    }
    let same_session = event.session.is_none() || event.session == state.session.id;
    same_session
        && matches!(
            event.moment,
            Moment::BeforeTool
                | Moment::BeforeModel
                | Moment::AfterTool
                | Moment::TaskUpdate { .. }
                | Moment::TurnEnd
        )
}

/// Unified late-after-end handler: release only this actor's holds and persist.
pub(super) fn handle_late_after_end(
    locked: &mut Locked,
    place: &Place,
    event: &HookEvent,
    at: u64,
) {
    let agent = agent_of(event);
    hold::drain_agent_all(&mut locked.state, place, &agent, at);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
}

/// Record the HEAD observed by `agent` at an admitted hook (read directly from
/// `.git` with zero subprocesses when `head` comes from `Place::head_fast`).
pub(super) fn record_agent_head(state: &mut DirState, agent: &str, head: Option<&str>) {
    let Some(h) = head.filter(|s| !s.is_empty()) else {
        return;
    };
    state
        .session
        .agent_heads
        .insert(agent.to_string(), h.to_string());
}

/// Value for `AIGIT_AGENT` (`<host>/<session>`) when recording versions.
fn agent_env(host: &dyn Host, event: &HookEvent, session: Option<&str>) -> Option<String> {
    let vendor = if !event.host.is_empty() {
        event.host.as_str()
    } else {
        host.name()
    };
    let plain = vendor.starts_with(|c: char| c.is_ascii_alphanumeric())
        && vendor
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return None;
    }
    let session = session?.trim();
    if session.is_empty() || session.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("{vendor}/{session}"))
}

/// Note which session works here, whether it has ended, and who is above a
/// subagent. Late events after `SessionEnd` have already been intercepted by
/// [`is_late_after_end`] before reaching here.
pub(super) fn seen(
    locked: &mut Locked,
    place: &Place,
    host: &dyn Host,
    event: &HookEvent,
    at: u64,
) -> Result<(), String> {
    let state = &mut locked.state;
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = at;
    state.session.host = Some(event.host.clone());
    state.session.idle = IdleState::Busy;
    state.withdraw(CORE, alarms::WAKE_FAILED);
    if let Some(sub) = &event.subagent {
        let id = agent_of(event);
        let needs_resolve = sub.id.is_some()
            && sub.parent.is_none()
            && !sub.parent_is_root
            && !state.session.agents.contains_key(&id);
        let (parent, is_root, unknown) = if sub.parent_is_root {
            (None, true, false)
        } else if sub.parent.is_some() {
            (sub.parent.clone(), false, false)
        } else if needs_resolve {
            match host.resolve_lineage(event) {
                Some((p, r)) => (p, r, false),
                None => (None, false, true),
            }
        } else {
            (None, false, false)
        };
        state.register_agent(&id, parent.as_deref(), is_root, unknown, at);
    }
    if event.subagent.is_some() {
        // Multi-turn standalone worktree subagent resuming after an earlier exit:
        // reopen `session.ended` only when no main session owns this directory (S-06).
        if state.session.id.is_none() && !event.is_subagent_end() {
            state.session.ended = None;
        }
        return Ok(());
    }
    if event.moment == Moment::SessionEnd {
        if event.session.is_none() || event.session == state.session.id {
            hold::drain_all(state, place, at);
            state.close_session();
            state.landing.check_starts.clear();
        }
        return Ok(());
    }
    if let Some(new_id) = &event.session
        && state.session.id.as_deref() != Some(new_id.as_str())
    {
        // A mid-session main-agent hook arriving before any `SessionStart` (e.g.
        // a shared-dir subagent hook arrived first) attaches `session.id` without
        // ending live subagents; an explicit `SessionStart`, post-`SessionEnd`
        // restart, or genuine session change runs full `switch_session` (S-19).
        let is_attach = state.session.id.is_none()
            && state.session.ended.is_none()
            && event.moment != Moment::SessionStart;
        if is_attach {
            locked.ensure_seen_loaded()?;
            readlog::retag(&place.data(), &mut locked.state, None, Some(new_id))?;
            locked.state.session.id = Some(new_id.clone());
            if !locked.state.session.seen.is_empty() || !locked.state.session.writers.is_empty() {
                locked.state.session.seen_dirty = true;
            }
        } else {
            hold::drain_all(state, place, at);
            state.switch_session(new_id.clone());
        }
    }
    let state = &mut locked.state;
    if let Some(to) = host.wake_address(event) {
        state.session.wake_to = Some(to);
    }
    state.session.ended = None;
    Ok(())
}

/// How the directory is now, and what is to be said brought up to date.
/// This is also the HEAD and version the next step is compared with.
pub fn look_now(call: &Call, state: &mut DirState) -> Option<Look> {
    let look = Look::from(&call.aigit.status().ok()?);
    refresh(state, &call.place, &call.aigit, &look);
    let head = record::head_of(&call.place, &look);
    record::observe(state, &look, head);
    Some(look)
}

/// Start of a session: only the reminder to commit (once a session). What
/// is held is said by the usual rules once the agent is at work.
fn session_start(call: &Call, state: &mut DirState) -> Reply {
    let agent = agent_of(call.event);
    if call.event.subagent.is_some() {
        record_agent_head(state, &agent, call.place.head_fast().as_deref());
        return Reply::Nothing;
    }
    if look_now(call, state).is_some() {
        let h = state.repo.head.clone();
        record_agent_head(state, &agent, h.as_deref());
    } else {
        record_agent_head(state, &agent, call.place.head_fast().as_deref());
    }
    state.session.last_files.clear();
    let session = call.event.session.clone().unwrap_or_default();
    if state.session.reminded.as_deref() == Some(session.as_str()) {
        return Reply::Nothing;
    }
    let reply = Reply::Context {
        text: words::SESSION_START.into(),
    };
    if !call.host.can_reply(call.event, &reply) {
        return Reply::Nothing;
    }
    state.session.reminded = Some(session);
    reply
}

/// Start of a turn, or before a model call: promote/drain holds per host policy,
/// record current HEAD directly from `.git` (so external commits between turns
/// are never misattributed as agent commits), and deliver due words without
/// reading `.seen.json` on ordinary `BeforeModel` calls (M-24, S-08).
fn due(call: &Call, locked: &mut Locked, at: u64) -> Result<Reply, String> {
    let agent = agent_of(call.event);
    if call.event.moment == Moment::TurnStart {
        hold::on_turn_start(&mut locked.state, &call.place, &agent, at);
    } else {
        hold::on_before_model(&mut locked.state, &call.place, &agent, at);
    }
    if call.event.moment == Moment::TurnStart
        || (call.event.moment == Moment::BeforeModel && has_due_landing_failure(&locked.state))
    {
        locked.ensure_seen_loaded()?;
        look_now(call, &mut locked.state);
        let h = locked
            .state
            .repo
            .head
            .clone()
            .or_else(|| call.place.head_fast());
        record_agent_head(&mut locked.state, &agent, h.as_deref());
    } else {
        let h = call.place.head_fast();
        if let Some(h) = h.as_deref() {
            locked.state.repo.head = Some(h.to_string());
            record_agent_head(&mut locked.state, &agent, Some(h));
        }
    }
    Ok(deliver::say(
        &mut locked.state,
        call.host,
        call.event,
        &agent,
        &[],
        || Config::load_for(&call.place).wait,
    ))
}

fn has_due_landing_failure(state: &DirState) -> bool {
    state
        .inbox
        .words
        .iter()
        .any(|w| w.from == CORE && outcome::is_landing_failure_key(&w.key) && !w.due.is_empty())
}

/// How long words wait for their teller (`aigit-agent.confirmWait`,
/// `aigit-agent.checkWait`). The configuration is read only when some word
/// not said yet may wait (see `premise.rs`): most calls have none.
pub fn confirm_wait(call: &Call, state: &DirState) -> Wait {
    if state.inbox.words.iter().any(|w| state.awaits(w)) {
        Config::load_for(&call.place).wait
    } else {
        Wait::default()
    }
}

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
fn after_tool(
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
    note_looks(call, &mut locked.state, tool);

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
    if look.is_none() && (state.inbox.stirred.is_some() || reread_after_move) {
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
fn note_looks(call: &Call, state: &mut DirState, tool: &Tool) {
    if tool.ok == Some(false) {
        return;
    }
    let looks: Vec<String> = tool
        .looks
        .iter()
        .filter_map(|p| call.place.relative(p))
        .collect();
    if let Err(e) = readlog::record(&call.place.data(), state, &looks) {
        eprintln!("aigit-agent: {e}");
    }
}
