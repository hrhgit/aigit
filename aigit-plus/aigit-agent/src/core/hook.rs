//! What the core does at each moment a host calls.

use super::config::Config;
use super::delivery;
use super::delivery::note::CORE;
use super::delivery::premise::Wait;
use super::delivery::receipt::Ticket;
use super::hold;
use super::hook_after::after_tool;
use super::hook_before::{before_tool, visitor_after_tool};
use super::landing;
use super::overwrite;
use super::place::Place;
use super::record;
use super::run::now;
use super::session;
use super::snapshot::Snapshot;
use super::state::{self, DirState, Locked};
use super::where_dir::{self, Target};
use super::{turn, turns};
use crate::contract::{HookEvent, HookInput, HookResolvers, Moment, Reply, ReplyCapabilities};
use aigit_plugin_kit::center::Client;

/// One hook call in one workdir.
pub struct Call<'a> {
    pub event: &'a HookEvent,
    pub replies: ReplyCapabilities,
    /// Only a successful native write may settle the notes on this ticket.
    pub ticket: &'a Ticket,
    pub before_model: bool,
    pub background_cwd_unknown: bool,
    /// The host's records just closed the directory's last open task.
    pub freed: bool,
    pub diagnostics: &'a [aigit_diagnostics_kit::Diagnostic],
    pub failed_cargo_packages: &'a [String],
    pub place: Place,
    pub aigit: Client,
}

/// Decide once, retaining every note on the caller's write ticket.
pub(super) fn decide_with(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    ticket: &Ticket,
) -> Result<Reply, String> {
    let event = &input.event;
    let observed_at = turns::records(event).then(now);
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(input, cwd) else {
        return Ok(Reply::Nothing);
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(place) => (place, true),
        Target::OutsideMainWrite if event.moment == Moment::BeforeTool => {
            return Ok(Reply::Nothing);
        }
        Target::OutsideMainWrite => {
            return Ok(delivery::hook::inline_warnings(
                input.replies,
                Reply::Nothing,
                &resolved.main_warnings,
            ));
        }
    };
    let mut call = Call {
        event,
        replies: input.replies,
        ticket,
        before_model: input.before_model,
        background_cwd_unknown: input.background_cwd_unknown,
        freed: false,
        diagnostics: &input.diagnostics,
        failed_cargo_packages: &input.failed_cargo_packages,
        aigit: Client::new(&place.root),
        place,
    };
    if event.moment == Moment::BeforeTool {
        return match event.tool.as_ref() {
            Some(tool) => before_tool(&call, input, resolvers, tool, visitor),
            None => Ok(Reply::Nothing),
        };
    }
    if let Some(at) = observed_at {
        turns::before_decision(&call.place, event, at);
    }
    let reply = decide_in_place(
        &mut call,
        input,
        resolvers,
        visitor,
        resolved.cwd_place.as_ref(),
        &resolved.main_warnings,
    );
    if let Some(at) = observed_at {
        turns::after_decision(&call.place, event, at, reply.as_ref().ok());
    }
    let reply = reply?;
    if let Some(at) = observed_at {
        let notes = match event.moment {
            Moment::TurnStart if input.replies.context => {
                super::turn_start::ask(&call.place, event, at)
            }
            Moment::TurnEnd if !visitor => super::turn_start::at_end(&call.place, event, at),
            _ => return Ok(reply),
        };
        return Ok(delivery::hook::inline_warnings(
            input.replies,
            reply,
            &notes,
        ));
    }
    Ok(reply)
}

fn decide_in_place(
    call: &mut Call,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    visitor: bool,
    cwd_place: Option<&Place>,
    main_warnings: &[String],
) -> Result<Reply, String> {
    let event = call.event;
    let dir = call.place.root.to_string_lossy().into_owned();
    // Use `lock_light` by default and lazily load `<key>.seen.json` only on
    // paths that read or write `seen`/`writers`.
    let mut locked = state::lock_light(&call.place.data(), &dir).inspect_err(|_| {
        if matches!(event.moment, Moment::AfterTool | Moment::TurnEnd) {
            record_without_state(call);
        }
    })?;
    let at = now();
    if visitor {
        return Ok(decide_visitor(
            call,
            locked,
            at,
            cwd_place,
            resolvers.binding(),
            main_warnings,
        ));
    }
    call.ticket.bind(&call.place);
    hold::expire_stale(&mut locked.state, at);
    let Some(locked) = session::enter(locked, &call.place, input, resolvers, at)? else {
        return Ok(Reply::Nothing);
    };
    let Some((locked, freed)) =
        session::settle_ended_tools(locked, &call.place, event, resolvers, at)?
    else {
        return Ok(Reply::Nothing);
    };
    call.freed = freed;
    call.aigit
        .set_agent(session::agent_env_for(&locked.state, event));
    let reply = dispatch_moment(call, locked, at, main_warnings);
    if event.moment == Moment::SessionStart && event.subagent.is_none() {
        session::prune_stale_dirs(&call.place, &dir);
    }
    Ok(reply)
}

fn record_without_state(call: &mut Call) {
    let event = call.event;
    // An explicit empty value clears attribution inherited from the caller.
    let agent = session::agent_env(event, event.session.as_deref()).unwrap_or_default();
    call.aigit.set_agent(Some(agent));
    if let Err(error) = call.aigit.publish_snapshot(&[], false) {
        aigit_plugin_kit::warn!("aigit-agent: 目录状态打不开，记版本也失败：{error}");
    }
}

fn decide_visitor(
    call: &mut Call,
    mut locked: Locked,
    at: u64,
    cwd_place: Option<&Place>,
    binding: Option<&crate::contract::HostBinding>,
    main_warnings: &[String],
) -> Reply {
    if let Err(e) = locked.ensure_seen_loaded() {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    call.aigit.set_agent(session::agent_env(
        call.event,
        call.event.session.as_deref(),
    ));
    let reply = visitor_after_tool(call, &mut locked.state, at);
    if let Err(e) = locked.save(false) {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
    }
    drop(locked);
    delivery::hook::deliver_notes(call, reply, cwd_place, binding, main_warnings)
}

fn dispatch_moment(call: &Call, mut locked: Locked, at: u64, main_warnings: &[String]) -> Reply {
    let mut context = None;
    let mut compiler_hint = None;
    let mut after_write_paths = Vec::new();
    let reply = match &call.event.moment {
        Moment::SessionStart => match session::on_start(call, &mut locked) {
            Ok(reply) => reply,
            Err(e) => {
                aigit_plugin_kit::warn!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::SessionEnd | Moment::BeforeTool => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel | Moment::AfterTool => {
            let result = if call.event.moment == Moment::AfterTool {
                after_tool(call, &mut locked, at, main_warnings).map(
                    |(context, hint, write_paths)| {
                        compiler_hint = hint;
                        after_write_paths = write_paths;
                        context
                    },
                )
            } else {
                due(call, &mut locked, at)
            };
            match result {
                Ok(message) => context = Some(message),
                Err(e) => {
                    aigit_plugin_kit::warn!("aigit-agent: {e}");
                    return Reply::Nothing;
                }
            }
            Reply::Nothing
        }
        Moment::TaskUpdate { task_id, state } => {
            let agent = locked.state.session.actor(call.event);
            let freed = hold::released_last_task(&mut locked.state, at, |dir| {
                hold::on_task_update(dir, &call.place, &agent, task_id.as_deref(), *state, at);
            });
            if freed && landing::has_deferred_on_task_free(&locked.state) {
                if let Err(e) = locked.ensure_seen_loaded() {
                    aigit_plugin_kit::warn!("aigit-agent: {e}");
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
        aigit_plugin_kit::warn!("aigit-agent: {e}");
    }
    drop(locked);
    let reply = context.map_or(reply, |context| context.reply(&call.place, call.ticket));
    let reply = match compiler_hint.and_then(|hint| hint.note(call)) {
        Some(hint) => delivery::hook::inline_warnings(call.replies, reply, &[hint.to_owned()]),
        None => reply,
    };
    if !after_write_paths.is_empty() {
        let notes =
            super::turn_start::on_write(&call.place, call.event, at, "after", &after_write_paths);
        if !notes.is_empty() && call.replies.context {
            return delivery::hook::inline_warnings(call.replies, reply, &notes);
        }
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
fn due(call: &Call, locked: &mut Locked, at: u64) -> Result<delivery::access::Context, String> {
    let agent = locked.state.session.actor(call.event);
    if call.event.moment == Moment::TurnStart {
        hold::on_turn_start(&mut locked.state, &call.place, &agent, at);
    } else {
        hold::on_before_model(&mut locked.state, &call.place, &agent, at);
    }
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
    if locked
        .state
        .inbox
        .notes
        .iter()
        .any(|note| (note.access.is_some() || overwrite::is_first(note)) && !note.finished())
    {
        locked.ensure_seen_loaded()?;
    }
    Ok(delivery::hook::say_files(
        &mut locked.state,
        call,
        &[],
        &[],
        &[],
        false,
    ))
}

pub(super) fn has_due_landing_failure(state: &DirState) -> bool {
    state.inbox.notes.iter().any(|w| {
        w.todo && ((!w.finished() && w.due_next_turn) || (w.from == CORE && !w.due.is_empty()))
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
