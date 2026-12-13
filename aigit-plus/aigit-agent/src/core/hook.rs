//! What the core does at each moment a host calls.

use super::config::Config;
use super::delivery;
use super::hold;
use super::hook_after::after_tool;
use super::hook_before::{before_tool, visitor_after_tool};
use super::landing;
use super::note::{CORE, agent_of};
use super::place::Place;
use super::premise::Wait;
use super::receipt::Ticket;
use super::record;
use super::run::now;
use super::session;
use super::snapshot::Snapshot;
use super::state::{self, DirState, Locked};
use super::turn;
use super::where_dir::{self, Target};
use crate::contract::{
    HookEvent, HookInput, HookResolvers, Host, HostHookResolvers, Moment, Reply, ReplyCapabilities,
};
use aigit_plugin_kit::center::Client;

/// One hook call in one workdir.
pub struct Call<'a> {
    pub event: &'a HookEvent,
    pub replies: ReplyCapabilities,
    /// Set when an external adapter confirms the write (`receipt.rs`).
    pub ticket: Option<&'a Ticket>,
    pub before_model: bool,
    pub place: Place,
    pub aigit: Client,
}

/// Backward-compatible wrapper normalizing a native [`Host`] + [`HookEvent`]
/// into [`decide_input`].
pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    let input = host.normalize(event);
    let resolvers = HostHookResolvers::new(host, event);
    decide_input(&input, &resolvers)
}

/// Core decision entry point taking normalized facts, per-call capabilities,
/// and optional lazy resolvers without depending on native [`Host`].
pub fn decide_input(input: &HookInput, resolvers: &dyn HookResolvers) -> Reply {
    decide_with(input, resolvers, None).unwrap_or_else(|e| {
        eprintln!("aigit-agent: {e}");
        Reply::Nothing
    })
}

/// [`decide_input`], with the notes of the reply held for `ticket` when given.
pub(super) fn decide_with(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    ticket: Option<&Ticket>,
) -> Result<Reply, String> {
    let event = &input.event;
    if event.moment == Moment::BeforeTool {
        return match event.tool.as_ref() {
            Some(tool) => before_tool(input, resolvers, tool),
            None => Ok(Reply::Nothing),
        };
    }
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return Ok(Reply::Nothing);
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(place) => (place, true),
        Target::OutsideMainWrite => {
            let agent = agent_of(event);
            return Ok(delivery::hook::deliver_notes(
                input.replies,
                Reply::Nothing,
                None,
                &agent,
                &resolved.main_warnings,
            ));
        }
    };
    let mut call = Call {
        event,
        replies: input.replies,
        ticket,
        before_model: input.before_model,
        aigit: Client::new(&place.root),
        place,
    };
    if let Some(ticket) = ticket {
        ticket.bind(&call.place);
    }
    let dir = call.place.root.to_string_lossy().into_owned();
    if event.moment == Moment::SessionStart {
        session::prune_stale_dirs(&call.place, &dir);
    }
    // Use `lock_light` by default and lazily load `<key>.seen.json` only on
    // paths that read or write `seen`/`writers`.
    let mut locked = state::lock_light(&call.place.data(), &dir)?;
    let at = now();
    if visitor {
        return Ok(decide_visitor(
            &mut call,
            locked,
            at,
            resolved.cwd_place.as_ref(),
            &resolved.main_warnings,
        ));
    }
    hold::expire_stale(&mut locked.state, at);
    let Some(locked) = session::enter(locked, &call.place, input, resolvers, at, false)? else {
        return Ok(Reply::Nothing);
    };
    call.aigit
        .set_agent(session::agent_env_for(&locked.state, event));
    Ok(dispatch_moment(&call, locked, at, &resolved.main_warnings))
}

fn decide_visitor(
    call: &mut Call,
    mut locked: Locked,
    at: u64,
    cwd_place: Option<&Place>,
    main_warnings: &[String],
) -> Reply {
    if let Err(e) = locked.ensure_seen_loaded() {
        eprintln!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    call.aigit.set_agent(session::agent_env(
        call.event,
        call.event.session.as_deref(),
    ));
    let reply = visitor_after_tool(call, &mut locked.state, at);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    let agent = agent_of(call.event);
    delivery::hook::deliver_notes(call.replies, reply, cwd_place, &agent, main_warnings)
}

fn dispatch_moment(call: &Call, mut locked: Locked, at: u64, main_warnings: &[String]) -> Reply {
    let reply = match &call.event.moment {
        Moment::SessionStart => match session::on_start(call, &mut locked) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::SessionEnd | Moment::BeforeTool => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel => match due(call, &mut locked, at) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::AfterTool => match after_tool(call, &mut locked, at, main_warnings) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::TaskUpdate { task_id, state } => {
            let agent = agent_of(call.event);
            let held_before = hold::has_open_task(&locked.state, at);
            hold::on_task_update(
                &mut locked.state,
                &call.place,
                &agent,
                task_id.as_deref(),
                *state,
                at,
            );
            let freed = held_before && !hold::has_open_task(&locked.state, at);
            if freed && landing::has_deferred_on_task_free(&locked.state) {
                if let Err(e) = locked.ensure_seen_loaded() {
                    eprintln!("aigit-agent: {e}");
                    return Reply::Nothing;
                }
                let actor = locked.state.actor_role(call.event, at);
                landing::on_task_update_freed(call, &mut locked, &actor);
            }
            record_agent_head(&mut locked.state, &agent, call.place.head_fast().as_deref());
            Reply::Nothing
        }
        Moment::TurnEnd => return turn::turn_end(call, locked, at),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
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

/// How the directory is now, and what is to be said caught up.
/// This is also the HEAD and version the next step is compared with.
pub fn snapshot_now(call: &Call, state: &mut DirState) -> Option<Snapshot> {
    snapshot_now_at(&call.place, &call.aigit, state)
}

pub(super) fn snapshot_now_at(
    place: &Place,
    aigit: &Client,
    state: &mut DirState,
) -> Option<Snapshot> {
    let snap = Snapshot::from(&aigit.status().ok()?);
    delivery::refresh::refresh(state, place, aigit, &snap);
    record::observe(state, &snap, snap.head.clone());
    Some(snap)
}

/// Start of a turn, or before a model call: promote/drain holds per host policy,
/// record current HEAD directly from `.git` (so external commits between turns
/// are never misattributed as agent commits), and deliver due notes without
/// reading `.seen.json` on ordinary `BeforeModel` calls.
fn due(call: &Call, locked: &mut Locked, at: u64) -> Result<Reply, String> {
    let agent = agent_of(call.event);
    if call.event.moment == Moment::TurnStart {
        hold::on_turn_start(&mut locked.state, &call.place, &agent, at);
    } else {
        hold::on_before_model(&mut locked.state, &call.place, &agent, at);
    }
    landing::on_model_step(
        &mut locked.state,
        &agent,
        call.event.moment == Moment::BeforeModel,
    );
    if call.event.moment == Moment::TurnStart
        || (call.event.moment == Moment::BeforeModel && has_due_landing_failure(&locked.state))
    {
        locked.ensure_seen_loaded()?;
        snapshot_now(call, &mut locked.state);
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
    Ok(delivery::hook::say(
        &mut locked.state,
        call.carry(),
        call.event,
        &agent,
        &[],
        || Config::load_for(&call.place).wait,
    ))
}

pub(super) fn has_due_landing_failure(state: &DirState) -> bool {
    state.inbox.notes.iter().any(|w| {
        (!w.finished() && w.due_next_turn) || (w.from == CORE && w.todo && !w.due.is_empty())
    })
}

/// How long notes wait for their teller (`aigit-agent.confirmWait`,
/// `aigit-agent.checkWait`). The configuration is read only when some note
/// not delivered yet may wait (see `premise.rs`): most calls have none.
pub fn confirm_wait(call: &Call, state: &DirState) -> Wait {
    if state.inbox.notes.iter().any(|w| state.awaits(w)) {
        Config::load_for(&call.place).wait
    } else {
        Wait::default()
    }
}
