//! The end of a turn: unified decision table over [`ActorRole`] (`Lead` vs `Helper`),
//! [`TurnDisposition`], host `background`, and active confirmed background holds in the
//! actor's subtree (actor + all descendants).
//!
//! All `aigit hold` operations execute synchronously under the directory lock BEFORE
//! `enqueue` and BEFORE any lock-releasing wait; the core never inspects host names.

use super::agents::ActorRole;
use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hold;
use super::hook::{Call, confirm_wait, land_now, may_land, record_agent_head};
use super::note::{MAIN, mains};
use super::premise::Wait;
use super::record;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{DirState, IdleState, Locked};
use super::timing::Landing;
use super::turn_wait::{wait_confirmed, wait_for_landing};
use crate::contract::{Reply, TurnDisposition, TurnEnd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnInput {
    /// True for `ActorRole::Lead`, false for `ActorRole::Helper`.
    is_lead: bool,
    /// Unified turn-end classification (`TurnEnd::disposition()`).
    disposition: TurnDisposition,
    /// Host-reported background status (`TurnEnd.background`).
    host_bg: Option<bool>,
    /// Whether `actor` or any of its descendants holds a confirmed background hold.
    subtree_bg: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldAction {
    /// Promote unclosed async foreground holds and confirm `actor`'s background hold.
    ConfirmBackground,
    /// Release every hold owned by `actor` and all its descendants.
    ReleaseSubtreeAll,
    /// Release foreground and pending background holds of `actor` and all its
    /// descendants, keeping confirmed background holds intact.
    ReleaseSubtreeNonConfirmedBg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LandAction {
    None,
    /// Publish only and emit the background-running notice when a version exists.
    DeferBackground,
    /// Land unconditionally (`TurnDisposition::Complete`).
    TurnEnd,
    /// Land only if the current version equals `checked_version` (`TurnDisposition::Unverified`).
    CheckedOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleMark {
    Busy,
    Idle { confirmed: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnPlan {
    holds: HoldAction,
    land: LandAction,
    can_continue: bool,
    idle: IdleMark,
}

impl TurnPlan {
    fn bg_running(input: TurnInput) -> bool {
        input.host_bg == Some(true) || (input.host_bg.is_none() && input.subtree_bg)
    }
}

/// Single pure turn-end decision table for both `Lead` and `Helper`.
fn decide_turn(input: TurnInput) -> TurnPlan {
    let holds = match input.host_bg {
        Some(true) => HoldAction::ConfirmBackground,
        Some(false) => HoldAction::ReleaseSubtreeAll,
        None => HoldAction::ReleaseSubtreeNonConfirmedBg,
    };
    let bg_running = TurnPlan::bg_running(input);
    if !input.is_lead {
        return TurnPlan {
            holds,
            land: LandAction::None,
            can_continue: input.disposition != TurnDisposition::Failed && !bg_running,
            idle: IdleMark::Busy,
        };
    }
    match input.disposition {
        TurnDisposition::Failed => TurnPlan {
            holds,
            land: LandAction::None,
            can_continue: false,
            idle: IdleMark::Busy,
        },
        TurnDisposition::WaitingBackground => TurnPlan {
            holds,
            land: LandAction::DeferBackground,
            can_continue: false,
            idle: IdleMark::Busy,
        },
        TurnDisposition::Complete => TurnPlan {
            holds,
            land: LandAction::TurnEnd,
            can_continue: true,
            idle: IdleMark::Idle { confirmed: true },
        },
        TurnDisposition::Unverified if bg_running => TurnPlan {
            holds,
            land: LandAction::DeferBackground,
            can_continue: false,
            idle: IdleMark::Busy,
        },
        TurnDisposition::Unverified => TurnPlan {
            holds,
            land: LandAction::CheckedOnly,
            can_continue: true,
            idle: IdleMark::Idle { confirmed: false },
        },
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
        eprintln!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    let actor = locked.state.actor_role(call.event, at);
    let (is_lead, actor_id, is_subagent) = match &actor {
        ActorRole::Lead { id, is_subagent } => (true, id.clone(), *is_subagent),
        ActorRole::Helper(id) => (false, id.clone(), true),
    };
    let turn_end = call.event.turn_end.as_ref();
    let input = TurnInput {
        is_lead,
        disposition: turn_end.map_or(TurnDisposition::Unverified, TurnEnd::disposition),
        host_bg: turn_end.and_then(|t| t.background),
        subtree_bg: hold::has_confirmed_background_in_subtree(&locked.state, &actor_id, at),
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
            let wait = confirm_wait(call, &locked.state);
            let its_own = |owner: Option<&str>| owner == Some(agent);
            let reply = hand_over(&mut locked.state, call.host, call.event, its_own, wait);
            if reply != Reply::Nothing {
                record_agent_head(&mut locked.state, agent, call.place.head_fast().as_deref());
                if let Err(e) = locked.save(false) {
                    eprintln!("aigit-agent: {e}");
                }
                return reply;
            }
        }
        let heir = locked.state.live_heir(agent);
        locked.state.end_agent(agent, &heir);
        Reply::Nothing
    } else {
        record_agent_head(&mut locked.state, agent, call.place.head_fast().as_deref());
        Reply::Nothing
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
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
    if plan.land == LandAction::TurnEnd {
        locked.state.landing.check_starts.clear();
    }

    let snap_session = locked.state.session.id.clone();
    let snap_seq = locked.state.session.hook_seq;
    let (asked, publish_ok) =
        publish_and_land_at_turn_end(call, &mut locked.state, actor, actor_id, plan);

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
    }

    if plan.land == LandAction::TurnEnd {
        if is_subagent {
            locked.state.forget_other_agents(actor_id);
        } else {
            locked.state.end_subagents();
        }
    }
    if plan.can_continue {
        locked.state.session.last_files.clear();
        locked.state.clear_due();
    }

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
        publish_ok,
        &reply,
    );
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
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
    if !plan.can_continue {
        return Some((locked, Reply::Nothing));
    }
    let mine = |owner: Option<&str>| match standalone_agent {
        None => mains(owner),
        Some(agent) => owner.is_none() || owner == Some(agent) || owner == Some(MAIN),
    };
    // On `continued == true`, `hand_over` will not block again: do not put
    // a fresh `main-conflict-again` todo that would trigger a wake loop (M-02).
    if !continued {
        conflict::at_turn_end(&mut locked.state, mine);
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
    let reply = hand_over(&mut locked.state, call.host, call.event, mine, wait);
    Some((locked, reply))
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
        if sub_ending && plan.can_continue && *reply == Reply::Nothing {
            state.end_agent(agent, MAIN);
            state.session.ended = Some(now());
        }
        state.session.idle = IdleState::Busy;
        return;
    }
    let skipped_todos = continued
        && state
            .inbox
            .notes
            .iter()
            .any(|w| w.todo && !w.finished() && mains(w.owner.as_deref()));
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

/// Publish the directory at turn end and, when `plan` and `may_land` allow,
/// request landing. Returns `(entry_to_wait, publish_ok)`; `entry_to_wait`
/// includes any active landing request already in the kernel queue (e.g. from
/// an external `aigit land`).
fn publish_and_land_at_turn_end(
    call: &Call,
    state: &mut DirState,
    actor: &ActorRole,
    actor_id: &str,
    plan: TurnPlan,
) -> (Option<i64>, bool) {
    let out = match call.aigit.publish(&[]) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("aigit-agent: 回合结束时没能记下版本：{e}");
            record_agent_head(state, actor_id, call.place.head_fast().as_deref());
            return (None, false);
        }
    };
    let snap = Snapshot::from(&out);
    refresh(state, &call.place, &call.aigit, &snap);
    let active_in_kernel = snap
        .last_entry
        .as_ref()
        .filter(|e| e.kind == "land" && e.is_active())
        .map(|e| e.entry);
    let allowed = may_land(actor, call.event);
    let version_checked = snap.version.is_some()
        && state.landing.checked_version.as_deref() == snap.version.as_deref();

    let asked = match plan.land {
        LandAction::DeferBackground => {
            if snap.version.is_some() {
                eprintln!("aigit-agent: 后台命令还在跑，这一版先不落地");
            }
            None
        }
        LandAction::TurnEnd if allowed && snap.version.is_some() => {
            match land_now(call, state, &snap) {
                Landing::Asked(entry) => Some(entry),
                Landing::Nothing => active_in_kernel,
                Landing::Blocked => None,
            }
        }
        LandAction::CheckedOnly if allowed && version_checked => {
            match land_now(call, state, &snap) {
                Landing::Asked(entry) => Some(entry),
                Landing::Nothing => active_in_kernel,
                Landing::Blocked => None,
            }
        }
        LandAction::CheckedOnly if plan.can_continue => active_in_kernel,
        LandAction::TurnEnd if plan.can_continue => active_in_kernel,
        _ => None,
    };

    let head = record::head_of(&call.place, &snap);
    record::observe(state, &snap, head);
    let final_head = state.repo.head.clone().or_else(|| call.place.head_fast());
    record_agent_head(state, actor_id, final_head.as_deref());
    (asked, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_table_lead_dispositions_and_local_bg() {
        // Host unknown (`None`) with confirmed local bg in subtree: defer landing and stay busy.
        let lead_bg = decide_turn(TurnInput {
            is_lead: true,
            disposition: TurnDisposition::Unverified,
            host_bg: None,
            subtree_bg: true,
        });
        assert_eq!(
            lead_bg,
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
                land: LandAction::DeferBackground,
                can_continue: false,
                idle: IdleMark::Busy,
            }
        );

        // Lead Complete: land TurnEnd, release subtree, can continue, confirmed idle.
        assert_eq!(
            decide_turn(TurnInput {
                is_lead: true,
                disposition: TurnDisposition::Complete,
                host_bg: Some(false),
                subtree_bg: false,
            }),
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeAll,
                land: LandAction::TurnEnd,
                can_continue: true,
                idle: IdleMark::Idle { confirmed: true },
            }
        );

        // Lead Unverified without bg: CheckedOnly, unconfirmed idle.
        assert_eq!(
            decide_turn(TurnInput {
                is_lead: true,
                disposition: TurnDisposition::Unverified,
                host_bg: None,
                subtree_bg: false,
            }),
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
                land: LandAction::CheckedOnly,
                can_continue: true,
                idle: IdleMark::Idle { confirmed: false },
            }
        );

        // Lead Failed: never lands, never continues, stays busy.
        assert_eq!(
            decide_turn(TurnInput {
                is_lead: true,
                disposition: TurnDisposition::Failed,
                host_bg: Some(false),
                subtree_bg: false,
            }),
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeAll,
                land: LandAction::None,
                can_continue: false,
                idle: IdleMark::Busy,
            }
        );
    }

    #[test]
    fn decision_table_helper_and_host_bg_release_rules() {
        // Host says no background (`Some(false)`): ALWAYS release actor + descendants.
        for (is_lead, disposition, subtree_bg) in [
            (true, TurnDisposition::Complete, true),
            (true, TurnDisposition::Unverified, true),
            (true, TurnDisposition::Failed, true),
            (false, TurnDisposition::Complete, true),
            (false, TurnDisposition::Unverified, true),
            (false, TurnDisposition::Failed, true),
        ] {
            let p = decide_turn(TurnInput {
                is_lead,
                disposition,
                host_bg: Some(false),
                subtree_bg,
            });
            assert_eq!(p.holds, HoldAction::ReleaseSubtreeAll);
        }

        // Helper with local bg: stays busy and cannot continue.
        assert_eq!(
            decide_turn(TurnInput {
                is_lead: false,
                disposition: TurnDisposition::Unverified,
                host_bg: None,
                subtree_bg: true,
            }),
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
                land: LandAction::None,
                can_continue: false,
                idle: IdleMark::Busy,
            }
        );

        // Helper Complete: never lands, stays busy, can continue to hand over own todos.
        assert_eq!(
            decide_turn(TurnInput {
                is_lead: false,
                disposition: TurnDisposition::Complete,
                host_bg: Some(false),
                subtree_bg: false,
            }),
            TurnPlan {
                holds: HoldAction::ReleaseSubtreeAll,
                land: LandAction::None,
                can_continue: true,
                idle: IdleMark::Busy,
            }
        );
    }
}
