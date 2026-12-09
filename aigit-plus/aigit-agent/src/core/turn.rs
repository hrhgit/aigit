//! The end of a turn: classified once by [`ActorRole`] (`Lead` vs `Helper`) and
//! [`TurnDisposition`] (`Failed`, `WaitingBackground`, `Settled`, `UnverifiedNormal`).
//! All `aigit hold` operations execute synchronously under the directory lock
//! before `enqueue` and before any lock-releasing wait (S-01, S-05, S-11, S-12, M-02, M-06).

use super::agents::ActorRole;
use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hold;
use super::hook::{Call, confirm_wait, land_now};
use super::look::Look;
use super::premise::Wait;
use super::record;
use super::run::now;
use super::state::{DirState, IdleState, Locked};
use super::timing::Landing;
use super::turn_wait::{wait_confirmed, wait_for_landing};
use super::word::{MAIN, mains};
use crate::contract::{Reply, TurnEnd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnDisposition {
    /// Error, interruption, or limit: publish only, no landing/continuation/idle.
    Failed,
    /// Background work still runs: `confirmed_by_host == true` keeps bg hold and
    /// skips handover/idle; `false` (Codex unknown `host_bg` with local bg hold)
    /// emits notice, releases bg hold, still hands over todos and marks unconfirmed idle.
    WaitingBackground { confirmed_by_host: bool },
    /// Normal settled stop (or cleanly terminated standalone subagent, incl. dsh
    /// `subagent/end`, S-11): land `turn_end`, wait, end subagents, hand over, mark settled idle/ended.
    Settled,
    /// Normal stop without host background confirmation and no active bg hold:
    /// land `check` only if `checked_version` matches, hand over, mark unconfirmed idle.
    UnverifiedNormal,
}

impl TurnDisposition {
    fn is_unfinished(self) -> bool {
        matches!(
            self,
            TurnDisposition::Failed
                | TurnDisposition::WaitingBackground {
                    confirmed_by_host: true
                }
        )
    }
}

pub fn turn_end(call: &Call, mut locked: Locked, late_after_end: bool, at: u64) -> Reply {
    if let Err(e) = locked.ensure_seen_loaded() {
        eprintln!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    match locked.state.actor_role(call.event, at) {
        ActorRole::Helper(agent) => helper_turn_end(call, locked, &agent, late_after_end, at),
        ActorRole::Lead { id, is_subagent } => {
            finish_turn(call, locked, id, is_subagent, late_after_end, at)
        }
    }
}

/// Shared-directory subagent turn end (`Helper`): manages only its own foreground
/// and background holds (S-05) and hands over or transfers its own todos (M-07).
fn helper_turn_end(
    call: &Call,
    mut locked: Locked,
    agent: &str,
    late_after_end: bool,
    at: u64,
) -> Reply {
    let turn_end = call.event.turn_end.as_ref();
    let host_bg = turn_end.and_then(|t| t.background);
    if late_after_end {
        hold::drain_agent_all(&mut locked.state, &call.place, agent, at);
    } else {
        match host_bg {
            Some(true) => {
                let bg_secs = Config::load_for(&call.place).background_hold;
                hold::confirm_turn_background(&mut locked.state, &call.place, agent, at, bg_secs);
            }
            Some(false) => {
                hold::drain_agent_all(&mut locked.state, &call.place, agent, at);
            }
            None if call.event.is_subagent_end() => {
                hold::drain_agent_all(&mut locked.state, &call.place, agent, at);
            }
            None => {
                hold::drain_agent_foreground(&mut locked.state, &call.place, agent, at);
                hold::release_agent_provisional_background(
                    &mut locked.state,
                    &call.place,
                    agent,
                    at,
                );
            }
        }
    }
    let reply = if !late_after_end && call.event.is_subagent_end() {
        subagent_end(call, &mut locked.state, agent)
    } else {
        Reply::Nothing
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
}

fn subagent_end(call: &Call, state: &mut DirState, agent: &str) -> Reply {
    let turn_end = call.event.turn_end.as_ref();
    if turn_end.and_then(|t| t.background) == Some(true) {
        return Reply::Nothing;
    }
    if !turn_end.is_some_and(TurnEnd::failed) {
        let wait = confirm_wait(call, state);
        let its_own = |owner: Option<&str>| owner == Some(agent);
        let reply = hand_over(state, call.host, call.event, its_own, wait);
        if reply != Reply::Nothing {
            return reply;
        }
    }
    let heir = state
        .session
        .agents
        .get(agent)
        .cloned()
        .unwrap_or_else(|| MAIN.into());
    state.end_agent(agent, &heir);
    Reply::Nothing
}

fn is_dsh_subagent_end(call: &Call) -> bool {
    call.event.host == "dsh"
        && call.event.is_subagent_end()
        && (call.event.hook_name == "subagent/end"
            || call.event.raw.get("dsh_event").and_then(|v| v.as_str()) == Some("subagent/end"))
}

/// Resolve [`TurnDisposition`] and synchronize all pre-landing holds (always
/// releasing holds BEFORE `enqueue` per M-02, and forbidding new acquires on
/// late events after `SessionEnd` per S-02).
fn resolve_disposition(
    call: &Call,
    state: &mut DirState,
    actor: &str,
    is_subagent: bool,
    late_after_end: bool,
    at: u64,
    bg_secs: impl FnOnce() -> u64,
) -> TurnDisposition {
    if late_after_end {
        hold::drain_all(state, &call.place, at);
        return TurnDisposition::Failed;
    }
    let turn_end = call.event.turn_end.as_ref();
    let settled = turn_end.and_then(TurnEnd::settled);
    let failed = turn_end.is_some_and(TurnEnd::failed);
    let host_bg = turn_end.and_then(|t| t.background);
    let sub_ending = is_subagent && call.event.is_subagent_end();

    if failed {
        if is_subagent {
            hold::drain_agent_foreground(state, &call.place, actor, at);
        } else {
            // M-06(2): Interrupt / StopFailure drains leftover subagent foreground holds too.
            hold::drain_all_foreground(state, &call.place, at);
        }
        match host_bg {
            Some(true) => {
                hold::confirm_turn_background(state, &call.place, actor, at, bg_secs());
            }
            Some(false) => hold::release_agent_background(state, &call.place, actor, at),
            None => hold::release_agent_provisional_background(state, &call.place, actor, at),
        }
        return TurnDisposition::Failed;
    }

    match host_bg {
        Some(true) => {
            hold::confirm_turn_background(state, &call.place, actor, at, bg_secs());
            TurnDisposition::WaitingBackground {
                confirmed_by_host: true,
            }
        }
        Some(false) => {
            if settled == Some(true) && !is_subagent {
                hold::drain_all(state, &call.place, at);
            } else {
                if !is_subagent {
                    hold::drain_all_foreground(state, &call.place, at);
                }
                hold::drain_agent_all(state, &call.place, actor, at);
            }
            if settled == Some(true) || (sub_ending && settled != Some(false)) {
                TurnDisposition::Settled
            } else {
                TurnDisposition::UnverifiedNormal
            }
        }
        None => {
            if is_subagent {
                hold::drain_agent_foreground(state, &call.place, actor, at);
            } else {
                // M-06(2): non-settled main Stop clears leftover foreground holds.
                hold::drain_all_foreground(state, &call.place, at);
            }
            hold::release_agent_provisional_background(state, &call.place, actor, at);
            if is_dsh_subagent_end(call) {
                // S-11: terminated dsh `subagent/end` confirms no lingering bg work.
                hold::release_agent_background(state, &call.place, actor, at);
                return TurnDisposition::Settled;
            }
            if hold::any_confirmed_background_active(state, at) {
                TurnDisposition::WaitingBackground {
                    confirmed_by_host: false,
                }
            } else if sub_ending {
                TurnDisposition::Settled
            } else {
                TurnDisposition::UnverifiedNormal
            }
        }
    }
}

/// Full turn-end flow for the main agent or a sole standalone-worktree subagent.
fn finish_turn(
    call: &Call,
    mut locked: Locked,
    actor: String,
    is_subagent: bool,
    late_after_end: bool,
    at: u64,
) -> Reply {
    let config = std::cell::OnceCell::new();
    let get_config = || config.get_or_init(|| Config::load_for(&call.place));
    let continued = call.event.turn_end.as_ref().is_some_and(|t| t.continued);
    let sub_ending = is_subagent && call.event.is_subagent_end();

    let disp = resolve_disposition(
        call,
        &mut locked.state,
        &actor,
        is_subagent,
        late_after_end,
        at,
        || get_config().background_hold,
    );
    let snap_session = locked.state.session.id.clone();
    let snap_seq = locked.state.session.hook_seq;
    let (mut asked, publish_ok) = publish_and_land_at_turn_end(call, &mut locked.state, disp);
    if disp
        == (TurnDisposition::WaitingBackground {
            confirmed_by_host: false,
        })
    {
        // Codex `Stop` rule (preserved): release bg hold immediately after notice,
        // before any lock-releasing wait (S-01).
        hold::release_agent_background(&mut locked.state, &call.place, &actor, now());
    }
    if !disp.is_unfinished() && asked.is_none() {
        asked = locked.state.landing.requests.last().map(|r| r.entry);
    }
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

    if disp == TurnDisposition::Settled {
        if is_subagent {
            locked.state.end_other_subagents(&actor);
        } else {
            locked.state.end_subagents();
        }
        hold::drain_all(&mut locked.state, &call.place, now());
    }
    if !disp.is_unfinished() {
        locked.state.session.last_files.clear();
        locked.state.clear_due();
    }

    let standalone = is_subagent.then_some(actor.as_str());
    let (mut locked, reply) = match hand_over_turn(
        call,
        locked,
        standalone,
        disp,
        continued,
        &snap_session,
        snap_seq,
        &get_config,
    ) {
        Some(pair) => pair,
        // S-01: superseded turn end returns immediately without touching any holds.
        None => return Reply::Nothing,
    };

    finalize_turn_state(
        &mut locked.state,
        standalone,
        sub_ending,
        disp,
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
    disp: TurnDisposition,
    continued: bool,
    snap_session: &Option<String>,
    snap_seq: u64,
    get_config: &impl Fn() -> &'a Config,
) -> Option<(Locked, Reply)> {
    if disp.is_unfinished() {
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
        .words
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
    disp: TurnDisposition,
    continued: bool,
    publish_ok: bool,
    reply: &Reply,
) {
    if let Some(agent) = standalone_agent {
        if sub_ending && !disp.is_unfinished() && *reply == Reply::Nothing {
            state.end_agent(agent, MAIN);
            state.session.ended = Some(now());
        }
        state.session.idle = IdleState::Busy;
        return;
    }
    let skipped_todos = continued && !state.unsaid_todos(mains).is_empty();
    if !disp.is_unfinished()
        && !skipped_todos
        && publish_ok
        && *reply == Reply::Nothing
        && state.session.ended.is_none()
    {
        state.session.idle = IdleState::Idle {
            since: now(),
            confirmed: disp == TurnDisposition::Settled,
        };
    } else {
        state.session.idle = IdleState::Busy;
    }
}

/// Publish the directory at turn end and, when `disp` allows, request landing.
/// Holds have already been released before calling `land_now` (M-02).
fn publish_and_land_at_turn_end(
    call: &Call,
    state: &mut DirState,
    disp: TurnDisposition,
) -> (Option<i64>, bool) {
    let out = match call.aigit.publish(&[]) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("aigit-agent: 回合结束时没能记下版本：{e}");
            return (None, false);
        }
    };
    let look = Look::from(&out);
    refresh(state, &call.place, &call.aigit, &look);
    let mut asked = None;
    let version_checked = look.version.is_some()
        && state.landing.checked_version.as_deref() == look.version.as_deref();
    match disp {
        TurnDisposition::WaitingBackground { .. } => {
            if look.version.is_some() {
                eprintln!("aigit-agent: 后台命令还在跑，这一版先不落地");
            }
        }
        TurnDisposition::Settled if look.version.is_some() => {
            asked = match land_now(call, state, &look, "turn_end") {
                Landing::Asked(entry) => Some(entry),
                Landing::Nothing => state.landing.requests.last().map(|r| r.entry),
                Landing::Blocked => None,
            };
        }
        TurnDisposition::UnverifiedNormal if version_checked => {
            asked = match land_now(call, state, &look, "check") {
                Landing::Asked(entry) => Some(entry),
                Landing::Nothing => state.landing.requests.last().map(|r| r.entry),
                Landing::Blocked => None,
            };
        }
        _ => {}
    }
    record::observe(state, &look, record::head_of(&call.place, &look));
    (asked, true)
}
