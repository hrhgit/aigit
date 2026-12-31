//! The end of a turn: unified decision table over [`ActorRole`] (`Lead` vs `Helper`),
//! [`TurnDisposition`], host `background`, and active confirmed background holds in the
//! actor's subtree (actor + all descendants).
//!
//! All `aigit hold` operations execute synchronously under the directory lock BEFORE
//! `enqueue` and BEFORE any lock-releasing wait; the core never inspects host names.

use super::agents::ActorRole;
use super::config::Config;
use super::conflict;
use super::delivery::note::{CORE, MAIN, Note, is_session_self, recipient_of};
use super::delivery::premise::Wait;
use super::delivery::{refresh::refresh, turn as delivery_turn};
use super::hold;
use super::hook::{Call, confirm_wait, record_agent_head};
use super::landing::{self, SettleAt};
use super::overwrite;
use super::record;
use super::run::now;
use super::snapshot::{LandingView, Snapshot};
use super::state::{DirState, IdleState, Locked};
use super::turn_wait::{main_after_landing, wait_confirmed, wait_for_landing};
use crate::contract::{Reply, TurnDisposition, TurnEnd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnInput {
    /// True for `ActorRole::Lead`, false for `ActorRole::Helper`.
    is_lead: bool,
    /// Unified turn-end classification (`TurnEnd::disposition()`).
    disposition: TurnDisposition,
    /// Host-reported background status (`TurnEnd.background`).
    host_bg: Option<bool>,
    /// The report establishes activity, but does not locate it in this directory.
    background_cwd_unknown: bool,
    /// Whether `actor` or any of its descendants holds a confirmed background
    /// hold or a retained async-capable foreground hold (`may_promote_async`
    /// with reliable identity).
    subtree_bg: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldAction {
    /// Promote unclosed async foreground holds and confirm `actor`'s background hold.
    ConfirmBackground,
    /// Release every hold owned by `actor` and all its descendants.
    ReleaseSubtreeAll,
    /// Release non-retained foreground holds and pending background holds of
    /// `actor` and all its descendants, keeping confirmed background holds and
    /// retained identified async holds intact.
    ReleaseSubtreeNonConfirmedBg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleMark {
    Busy,
    Idle { confirmed: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnPlan {
    holds: HoldAction,
    land: bool,
    can_continue: bool,
    bg_running: bool,
    idle: IdleMark,
}

impl TurnPlan {
    fn bg_running(input: TurnInput) -> bool {
        input.host_bg == Some(true) || (input.host_bg.is_none() && input.subtree_bg)
    }
}

/// Single pure turn-end decision table for both `Lead` and `Helper`:
/// every `Lead` turn end asks to land regardless of settled/failed status,
/// while host facts still govern holds, idle state, and continuation. The
/// holds are updated first. A background task still open after them keeps this
/// turn end from landing only when it is another agent's, whose own turn end
/// follows (`landing::triggers::at_turn_end`).
fn decide_turn(input: TurnInput) -> TurnPlan {
    let holds = match input.host_bg {
        Some(true) if !input.background_cwd_unknown => HoldAction::ConfirmBackground,
        Some(false) => HoldAction::ReleaseSubtreeAll,
        Some(true) | None => HoldAction::ReleaseSubtreeNonConfirmedBg,
    };
    let bg_running = TurnPlan::bg_running(input);
    // Background work and model work are separate facts: an open task keeps its
    // holds, but the model has stopped, so it can take todos and be woken.
    let can_continue = input.disposition != TurnDisposition::Failed;
    let idle = if !input.is_lead || !can_continue {
        IdleMark::Busy
    } else {
        IdleMark::Idle {
            confirmed: input.disposition == TurnDisposition::Complete,
        }
    };
    TurnPlan {
        holds,
        land: input.is_lead,
        can_continue,
        bg_running,
        idle,
    }
}

fn apply_hold_action(
    state: &mut DirState,
    place: &super::place::Place,
    actor: &str,
    action: HoldAction,
    at: u64,
    bg_secs: impl FnOnce() -> u64,
) {
    match action {
        HoldAction::ConfirmBackground => {
            hold::confirm_turn_background(state, place, actor, at, bg_secs());
        }
        HoldAction::ReleaseSubtreeAll => {
            hold::drain_subtree_all(state, place, actor, at);
        }
        HoldAction::ReleaseSubtreeNonConfirmedBg => {
            hold::drain_subtree_non_confirmed_bg(state, place, actor, at);
        }
    }
}

pub fn turn_end(call: &Call, mut locked: Locked, at: u64) -> Reply {
    if let Err(e) = locked.ensure_seen_loaded() {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    let actor = locked.state.actor_role(call.event, at);
    let (is_lead, actor_id, is_subagent) = match &actor {
        ActorRole::Lead { id, is_subagent } => (true, id.clone(), *is_subagent),
        ActorRole::Helper(id) => (false, id.clone(), true),
    };
    let session = &mut locked.state.session;
    if is_subagent {
        session.writing.remove(&actor_id);
    } else {
        let slot = session.slot;
        session
            .writing
            .retain(|id, _| super::state::Session::actor_slot(id) != slot);
    }
    let turn_end = call.event.turn_end.as_ref();
    let input = TurnInput {
        is_lead,
        disposition: turn_end.map_or(TurnDisposition::Unverified, TurnEnd::disposition),
        host_bg: turn_end.and_then(|t| t.background),
        background_cwd_unknown: call.background_cwd_unknown,
        subtree_bg: hold::has_retained_task_in_subtree(&locked.state, &actor_id, at),
    };
    let plan = decide_turn(input);
    let get_config = || Config::load_for(&call.place);

    // All hold updates execute synchronously BEFORE any publish/enqueue/wait.
    apply_hold_action(
        &mut locked.state,
        &call.place,
        &actor_id,
        plan.holds,
        at,
        || get_config().background_hold,
    );

    if !is_lead {
        return finish_helper(call, locked, &actor_id, input, plan);
    }
    finish_lead(
        call,
        locked,
        &actor,
        &actor_id,
        is_subagent,
        plan,
        &get_config,
    )
}

fn finish_helper(
    call: &Call,
    mut locked: Locked,
    agent: &str,
    input: TurnInput,
    plan: TurnPlan,
) -> Reply {
    let bg_running = TurnPlan::bg_running(input);
    let reply = if call.event.is_subagent_end() && !bg_running {
        if plan.can_continue {
            settle_helper_owned_rejection(call, &mut locked.state, agent);
            main_after_landing(&call.place, &mut locked.state);
            let wait = confirm_wait(call, &locked.state);
            let recipient = recipient_of(call.event);
            let its_own = |note: &Note| note.hears_actor(recipient, false);
            let reply = delivery_turn::hand_over(
                &mut locked.state,
                call.carry(),
                call.event,
                its_own,
                wait,
            );
            if reply != Reply::Nothing {
                record_agent_head(&mut locked.state, agent, call.place.head_fast().as_deref());
                if let Err(e) = locked.save(false) {
                    aigit_plugin_kit::warn!("aigit-agent: {e}");
                }
                return reply;
            }
        }
        locked.state.end_agent(agent);
        Reply::Nothing
    } else {
        record_agent_head(&mut locked.state, agent, call.place.head_fast().as_deref());
        Reply::Nothing
    };
    if let Err(e) = locked.save(false) {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
    }
    reply
}

/// At a shared-dir subagent's own turn-end boundary, hang an active rejection
/// only when this subagent owns the blamed files (so main's mid-turn rejections
/// are never prematurely hung during a helper's exit).
fn settle_helper_owned_rejection(call: &Call, state: &mut DirState, agent: &str) {
    if state.repo.change.is_none() {
        return;
    }
    let Ok(raw) = call.aigit.status() else {
        return;
    };
    let view = Snapshot::from(&raw).landing_view();
    let Some(entry) = landing::active_rejection(&view) else {
        return;
    };
    if entry.is_infra() {
        return;
    }
    let Some(files) = landing::prefetch_failure_files(&call.place, &view) else {
        return;
    };
    let _ = agent;
    landing::settle_precomputed(
        state,
        &view,
        Some(&files),
        SettleAt::Boundary,
        landing::MainGuard::Advance(Some(&call.place)),
    );
}

#[allow(clippy::too_many_arguments)]
fn finish_lead<'a>(
    call: &Call,
    mut locked: Locked,
    actor: &ActorRole,
    actor_id: &str,
    is_subagent: bool,
    plan: TurnPlan,
    get_config: &impl Fn() -> &'a Config,
) -> Reply {
    let continued = call.event.turn_end.as_ref().is_some_and(|t| t.continued);
    let sub_ending = is_subagent && call.event.is_subagent_end();
    let confirmed_idle = matches!(plan.idle, IdleMark::Idle { confirmed: true });
    if confirmed_idle && locked.state.session.peers.iter().all(|r| r.ended.is_some()) {
        landing::on_confirmed_idle(&mut locked.state);
    }

    let snap_session = locked.state.session.id.clone();
    let snap_seq = locked.state.session.hook_seq;
    let (asked, settle_view, publish_error) =
        publish_and_land_at_turn_end(call, &mut locked, actor, actor_id, plan);

    if let Some(entry) = asked {
        locked = match wait_for_landing(
            call,
            locked,
            entry,
            &snap_session,
            snap_seq,
            get_config().turn_end_wait,
        ) {
            Some(locked) => locked,
            None => return Reply::Nothing,
        };
    } else {
        if let Some(view) = settle_view {
            landing::settle_boundary(&mut locked.state, &call.place, &view, true);
        }
        main_after_landing(&call.place, &mut locked.state);
    }
    landing::report_boundary(&mut locked.state);

    locked.state.clear_due();
    hang_publish_failed(
        &mut locked.state,
        recipient_of(call.event),
        publish_error.as_deref(),
    );

    let standalone = is_subagent.then_some(actor_id);
    let (mut locked, reply) = match hand_over_turn(
        call,
        locked,
        standalone,
        plan,
        continued,
        &snap_session,
        snap_seq,
        get_config,
    ) {
        Some(pair) => pair,
        // Superseded turn end returns immediately without touching holds or idle.
        None => return Reply::Nothing,
    };

    finalize_turn_state(
        &mut locked.state,
        standalone,
        sub_ending,
        plan,
        continued,
        publish_error.is_none(),
        &reply,
    );
    if let Err(e) = locked.save(false) {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
    }
    reply
}

#[allow(clippy::too_many_arguments)]
fn hand_over_turn<'a>(
    call: &Call,
    mut locked: Locked,
    standalone_agent: Option<&str>,
    plan: TurnPlan,
    continued: bool,
    snap_session: &Option<String>,
    snap_seq: u64,
    get_config: &impl Fn() -> &'a Config,
) -> Option<(Locked, Reply)> {
    let recipient = recipient_of(call.event);
    let self_session = standalone_agent.is_none() && is_session_self(call.event);
    let slot = locked.state.session.slot;
    let mine = |note: &Note| note.for_root(slot) && note.hears_actor(recipient, self_session);
    if !plan.can_continue {
        delivery_turn::mark_due_next_turn(&mut locked.state, mine);
        return Some((locked, Reply::Nothing));
    }
    // On `continued == true`, `hand_over` will not block again: do not put
    // a fresh `main-conflict-again` todo that would trigger a wake loop (M-02).
    if !continued {
        conflict::at_turn_end(&mut locked.state, mine);
        let agent = standalone_agent.map_or_else(|| locked.state.session.scoped(MAIN), Into::into);
        overwrite::at_turn_end(&mut locked.state, &call.place, &agent);
    }
    let wait = if locked
        .state
        .inbox
        .notes
        .iter()
        .any(|w| locked.state.awaits(w))
    {
        get_config().wait
    } else {
        Wait::default()
    };
    if wait != Wait::default() {
        locked = wait_confirmed(call, locked, &mine, wait, snap_session, snap_seq)?;
    }
    let reply = delivery_turn::hand_over(&mut locked.state, call.carry(), call.event, mine, wait);
    if reply == Reply::Nothing {
        delivery_turn::mark_due_next_turn(&mut locked.state, mine);
    }
    Some((locked, reply))
}

/// Key of the todo hung when the turn-end `publish` failed.
pub const PUBLISH_FAILED: &str = "publish-failed";

/// The turn-end `publish` failed: one todo asking to deal with it, the error
/// quoted under it. Handed over like every todo (now, or at the next moment
/// that can carry it when this turn end cannot). Withdrawal on success goes
/// through the single `deliver::maybe_withdraw_publish_failed` check in `refresh`;
/// a conflict with main has its own todo.
fn hang_publish_failed(state: &mut DirState, actor_id: &str, error: Option<&str>) {
    if state.repo.main_conflict.is_some() {
        state.withdraw(CORE, PUBLISH_FAILED);
        return;
    }
    if let Some(error) = error {
        let text = super::texts::publish_failed(error);
        let note = Note::new(
            crate::core::delivery::note::RecipientSpec::one(actor_id),
            CORE,
            PUBLISH_FAILED,
            true,
            Vec::new(),
            text,
        );

        state.put(note, false);
    }
}

fn finalize_turn_state(
    state: &mut DirState,
    standalone_agent: Option<&str>,
    sub_ending: bool,
    plan: TurnPlan,
    continued: bool,
    publish_ok: bool,
    reply: &Reply,
) {
    if let Some(agent) = standalone_agent {
        if sub_ending && !plan.bg_running && *reply == Reply::Nothing {
            state.end_agent(agent);
        }
        return;
    }
    let main_recipient = state.session.id.as_deref().unwrap_or(MAIN);
    let skipped_todos = continued
        && state
            .inbox
            .notes
            .iter()
            .any(|w| w.is_active_todo(&state.repo) && w.hears_actor(main_recipient, true));
    match plan.idle {
        IdleMark::Idle { confirmed }
            if !skipped_todos
                && publish_ok
                && *reply == Reply::Nothing
                && state.session.ended.is_none() =>
        {
            state.session.idle = IdleState::Idle {
                since: now(),
                confirmed,
            };
        }
        _ => {
            state.session.idle = IdleState::Busy;
        }
    }
}

/// Publish the directory at turn end and, when `plan.land` and `may_land` allow,
/// request landing. Returns `(entry_to_wait, boundary_view_if_unwaited, publish_ok)`;
/// `entry_to_wait` includes any active landing request already in the kernel queue.
fn publish_and_land_at_turn_end(
    call: &Call,
    locked: &mut Locked,
    actor: &ActorRole,
    actor_id: &str,
    plan: TurnPlan,
) -> (Option<i64>, Option<LandingView>, Option<String>) {
    let state = &mut locked.state;
    let catch_up = !hold::has_open_task(state, now());
    let published = call.aigit.publish_snapshot(&[], catch_up).or_else(|error| {
        // A previous landing may still be waiting for exec to let the files move.
        // Record this turn now. The normal missed-landing rule defers the follow.
        if catch_up
            && error.is_code("busy")
            && hold::any_timed(&call.aigit, aigit_plugin_kit::aigit::is_exec_hold)
        {
            return call.aigit.publish_snapshot(&[], false);
        }
        Err(error)
    });
    let out = match published {
        Ok(out) => out,
        Err(e) => {
            aigit_plugin_kit::warn!("aigit-agent: 回合结束时没能记下版本：{e}");
            let view = super::hook::snapshot_now(call, state).map(|s| s.landing_view());
            record_agent_head(state, actor_id, call.place.head_fast().as_deref());
            return (None, view, Some(e.message));
        }
    };
    let mut snap = Snapshot::from(&out);
    refresh(state, &call.place, &call.aigit, &snap);
    let landed = landing::at_turn_end(call, locked, actor, &mut snap, plan.land, plan.can_continue);

    let state = &mut locked.state;
    record::observe(state, &snap, snap.head.clone());
    let final_head = state.repo.head.clone().or_else(|| call.place.head_fast());
    record_agent_head(state, actor_id, final_head.as_deref());
    (landed.wait_entry, landed.settle_view, None)
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
