//! The end of a turn: the main agent's (a landing moment, and what it has
//! to act on and never came near is handed over), and a subagent's end
//! (its todos go on with it or go up to its superior).

use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hold::{self, HoldPlan};
use super::hook::{Call, confirm_wait, land_now};
use super::look::Look;
use super::premise::Wait;
use super::record;
use super::run::now;
use super::state::{DirState, Locked};
use super::timing::Landing;
use super::turn_wait::{wait_confirmed, wait_for_landing};
use super::word::{MAIN, agent_of, mains};
use crate::contract::{Reply, TurnEnd};

pub fn turn_end(call: &Call, mut locked: Locked, mut plan: HoldPlan) -> Reply {
    if call.event.subagent.is_some() {
        let agent = agent_of(call.event);
        // Standalone worktree subagent (no live main session or superior here)
        // runs the full publish / land / wait / hold-release turn-end flow (S-06).
        if locked.state.is_standalone_subagent(&agent) {
            return finish_turn(call, locked, Some(agent), plan);
        }
        hold::drain_agent_tool_holds(&mut locked.state, &mut plan, &agent, now());
        let reply = if call.event.is_subagent_end() {
            subagent_end(call, &mut locked.state, &agent)
        } else {
            // A subagent stopping for a while (waiting on background work) is
            // not the end of anything.
            Reply::Nothing
        };
        if let Err(e) = locked.save(false) {
            eprintln!("aigit-agent: {e}");
        }
        drop(locked);
        plan.apply(&call.place);
        return reply;
    }
    finish_turn(call, locked, None, plan)
}

/// A subagent sharing a directory with its superior is over. If it still has
/// background work running, do nothing; if it failed, skip continuation and
/// transfer todos straight up; otherwise hand over its own todos once or move
/// them to its superior (M-07).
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

/// Resolve background status at turn end (M-04):
/// - `host_bg == Some(true)`: confirm/refresh the background lease.
/// - `host_bg == Some(false)`: release any background lease.
/// - `host_bg == None`: clear speculative `BeforeTool` leases silently; if a
///   confirmed lease is still held, skip Signal 1 with a notice while still
///   allowing handing over todos and releasing `hold`.
fn resolve_turn_background(
    state: &mut DirState,
    plan: &mut HoldPlan,
    host_bg: Option<bool>,
    at: u64,
    bg_secs: impl FnOnce() -> u64,
) -> bool {
    match host_bg {
        Some(true) => {
            hold::acquire_bg(state, plan, at, bg_secs(), false, None);
            true
        }
        Some(false) => {
            hold::release_bg(state, plan, at);
            false
        }
        None => {
            if state
                .session
                .background
                .as_ref()
                .is_some_and(|bg| bg.provisional)
            {
                hold::release_provisional_bg(state, plan, at);
                false
            } else {
                hold::background_active(state)
            }
        }
    }
}

struct TurnFlags {
    settled: Option<bool>,
    failed: bool,
    continued: bool,
    host_bg: Option<bool>,
    bg_running: bool,
    turn_unfinished: bool,
    sub_ending: bool,
    can_land: bool,
    allow_check: bool,
}

impl TurnFlags {
    fn resolve(
        call: &Call,
        state: &mut DirState,
        plan: &mut HoldPlan,
        standalone_agent: Option<&str>,
        at: u64,
        bg_secs: impl FnOnce() -> u64,
    ) -> Self {
        let turn_end = call.event.turn_end.as_ref();
        let settled = turn_end.and_then(TurnEnd::settled);
        let failed = turn_end.is_some_and(TurnEnd::failed);
        let continued = turn_end.is_some_and(|t| t.continued);
        let host_bg = turn_end.and_then(|t| t.background);
        let bg_running = resolve_turn_background(state, plan, host_bg, at, bg_secs);
        let turn_unfinished = failed || settled == Some(false);
        let sub_ending = standalone_agent.is_some() && call.event.is_subagent_end();
        // Main turn end requires `settled == Some(true)`; a standalone subagent's
        // final stop (`is_subagent_end`) also lands when `settled` is unknown
        // (e.g. Claude/Codex `SubagentStop` omitting `background_tasks`) as long
        // as it did not fail and no background work is active (S-06).
        let can_land = if standalone_agent.is_some() {
            sub_ending && !bg_running && !failed && settled != Some(false)
        } else {
            !bg_running && !failed && settled == Some(true)
        };
        let allow_check = !bg_running && !failed && settled.is_none();
        Self {
            settled,
            failed,
            continued,
            host_bg,
            bg_running,
            turn_unfinished,
            sub_ending,
            can_land,
            allow_check,
        }
    }
}

/// End of the main agent's turn — or of a standalone-worktree subagent
/// (`standalone_agent = Some(id)`): record everything, land when settled and
/// wait for the result, release holds, and hand over unsaid todos (S-06, M-02).
fn finish_turn(
    call: &Call,
    mut locked: Locked,
    standalone_agent: Option<String>,
    mut plan: HoldPlan,
) -> Reply {
    let at = now();
    let config = std::cell::OnceCell::new();
    let get_config = || config.get_or_init(|| Config::load_for(&call.place));
    let actor = standalone_agent.as_deref().unwrap_or(MAIN);
    hold::drain_agent_tool_holds(&mut locked.state, &mut plan, actor, at);
    let flags = TurnFlags::resolve(
        call,
        &mut locked.state,
        &mut plan,
        standalone_agent.as_deref(),
        at,
        || get_config().background_hold,
    );
    let snap_session = locked.state.session.id.clone();
    let snap_seq = locked.state.session.hook_seq;
    let (mut asked, publish_ok) =
        publish_and_land_at_turn_end(call, &mut locked.state, &mut plan, &flags, at);
    if !flags.turn_unfinished && asked.is_none() {
        asked = locked.state.landing.requests.last().map(|r| r.entry);
    }
    if let Some(entry) = asked {
        let pre_wait = std::mem::take(&mut plan);
        locked = match wait_for_landing(
            call,
            locked,
            pre_wait,
            entry,
            &snap_session,
            snap_seq,
            get_config().turn_end_wait,
        ) {
            Some(locked) => locked,
            None => return Reply::Nothing,
        };
    }

    settle_turn_post_wait(
        &mut locked.state,
        &mut plan,
        standalone_agent.as_deref(),
        &flags,
    );
    let (mut locked, reply) = match hand_over_turn(
        call,
        locked,
        standalone_agent.as_deref(),
        &flags,
        &snap_session,
        snap_seq,
        &get_config,
    ) {
        Some(pair) => pair,
        None => {
            plan.apply(&call.place);
            return Reply::Nothing;
        }
    };
    finalize_turn_state(
        &mut locked.state,
        standalone_agent.as_deref(),
        &flags,
        publish_ok,
        &reply,
    );
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    plan.apply(&call.place);
    reply
}

fn settle_turn_post_wait(
    state: &mut DirState,
    plan: &mut HoldPlan,
    standalone_agent: Option<&str>,
    flags: &TurnFlags,
) {
    let at = now();
    // Nothing runs any more: every remaining subagent is over.
    if flags.settled == Some(true) && !flags.bg_running && !flags.failed {
        match standalone_agent {
            Some(agent) => state.end_other_subagents(agent),
            None => state.end_subagents(),
        }
        for h in std::mem::take(&mut state.session.tool_holds) {
            if h.until > at {
                plan.release(h.key);
            }
        }
    }
    // Release background hold unless the host explicitly says work still runs,
    // or the turn failed without telling us whether background work stopped.
    if flags.host_bg == Some(false) || (flags.host_bg.is_none() && flags.settled != Some(false)) {
        hold::release_bg(state, plan, at);
    }
    if !flags.turn_unfinished {
        state.session.last_files.clear();
        state.clear_due();
    }
}

fn hand_over_turn<'a>(
    call: &Call,
    mut locked: Locked,
    standalone_agent: Option<&str>,
    flags: &TurnFlags,
    snap_session: &Option<String>,
    snap_seq: u64,
    get_config: &impl Fn() -> &'a Config,
) -> Option<(Locked, Reply)> {
    if flags.turn_unfinished {
        return Some((locked, Reply::Nothing));
    }
    let mine = |owner: Option<&str>| match standalone_agent {
        None => mains(owner),
        Some(agent) => owner.is_none() || owner == Some(agent) || owner == Some(MAIN),
    };
    // On `continued == true`, `hand_over` will not block again: do not put
    // a fresh `main-conflict-again` todo that would trigger a wake loop (M-02).
    if !flags.continued {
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

/// Update `session.ended` (standalone subagent exit) or `session.idle` (main
/// agent) after `hand_over`. Skips marking `idle` when `continued == true`
/// deliberately skipped unsaid todos so sibling `main_advanced` does not start
/// an infinite wake loop (M-02).
fn finalize_turn_state(
    state: &mut DirState,
    standalone_agent: Option<&str>,
    flags: &TurnFlags,
    publish_ok: bool,
    reply: &Reply,
) {
    if let Some(agent) = standalone_agent {
        if flags.sub_ending && !flags.bg_running && *reply == Reply::Nothing {
            state.end_agent(agent, MAIN);
            state.session.ended = Some(now());
        }
        state.session.idle = None;
        state.session.idle_unsure = false;
        return;
    }
    let skipped_todos = flags.continued && !state.unsaid_todos(mains).is_empty();
    if !flags.turn_unfinished
        && !skipped_todos
        && publish_ok
        && *reply == Reply::Nothing
        && state.session.ended.is_none()
    {
        state.session.idle = Some(now());
        state.session.idle_unsure = flags.settled.is_none();
    } else {
        state.session.idle = None;
        state.session.idle_unsure = false;
    }
}

/// Publish the directory at turn end and, when `can_land`, request landing.
/// Returns `(entry_to_wait, publish_ok)`.
fn publish_and_land_at_turn_end(
    call: &Call,
    state: &mut DirState,
    plan: &mut HoldPlan,
    flags: &TurnFlags,
    at: u64,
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
    let signal = if flags.can_land {
        Some("turn_end")
    } else if flags.allow_check && version_checked {
        Some("check")
    } else {
        None
    };
    if flags.bg_running {
        if look.version.is_some() {
            eprintln!("aigit-agent: 后台命令还在跑，这一版先不落地");
        }
    } else if let Some(signal) = signal
        && look.version.is_some()
    {
        // Release any background hold from earlier in the turn before waiting on landing.
        hold::release_bg(state, plan, at);
        asked = match land_now(call, state, &look, signal) {
            Landing::Asked(entry) => Some(entry),
            // Asked for earlier in the turn and not finished: wait for that.
            Landing::Nothing => state.landing.requests.last().map(|r| r.entry),
            Landing::Blocked => None,
        };
    }
    record::observe(state, &look, record::head_of(&call.place, &look));
    (asked, true)
}
