//! The end of a turn: the main agent's (a landing moment, and what it has
//! to act on and never came near is handed over), and a subagent's end
//! (its todos go on with it or go up to its superior).

use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hook::{Call, confirm_wait, land_now};
use super::look::Look;
use super::premise::Wait;
use super::record;
use super::run::{MAIN_REF, git, now};
use super::state::{DirState, Locked};
use super::timing::{self, Landing};
use super::word::{MAIN, agent_of, mains};
use crate::contract::Reply;
use std::time::Duration;

pub fn turn_end(call: &Call, mut locked: Locked) -> Reply {
    if call.event.subagent.is_some() {
        let reply = if call.event.is_subagent_end() {
            subagent_end(call, &mut locked.state)
        } else {
            // A subagent stopping for a while (agy's sub-conversation
            // waiting on background work) is not the end of anything.
            Reply::Nothing
        };
        let _ = locked.save(false);
        return reply;
    }
    main_turn_end(call, locked)
}

/// A subagent is over. Todos it never got to: it goes on for one more
/// round with them if the host can do that, else they go to its superior
/// (the main agent when the host did not say who that is) and are handed
/// over when the superior's turn is over. Its notes are dropped. Nothing is
/// recorded or landed here: the main agent's steps and turn end do that.
fn subagent_end(call: &Call, state: &mut DirState) -> Reply {
    let agent = agent_of(call.event);
    let wait = confirm_wait(call, state);
    let its_own = |owner: Option<&str>| owner == Some(agent.as_str());
    let reply = hand_over(state, call.host, call.event, its_own, wait);
    if reply != Reply::Nothing {
        return reply;
    }
    let heir = state.agents.get(&agent).cloned();
    let heir = heir.unwrap_or_else(|| MAIN.into());
    state.end_agent(&agent, &heir);
    Reply::Nothing
}

/// End of the main agent's turn: record everything; if the host says the
/// turn really ended, land and wait for the result a while. Then hand over
/// the todos that were never said (a landing that failed, a conflict with
/// main still there), unless the turn was already kept going once.
fn main_turn_end(call: &Call, mut locked: Locked) -> Reply {
    let settled = call.event.turn_end.as_ref().and_then(|t| t.settled);
    let mut asked = None;
    if let Ok(out) = call.aigit.publish(&[]) {
        let look = Look::from(&out);
        refresh(&mut locked.state, &call.place, &call.aigit, &look);
        // Unknown (`None`) is not taken as an end: the other signals cover it.
        if settled == Some(true) && look.version.is_some() {
            asked = match land_now(call, &mut locked.state, &look, "turn_end") {
                Landing::Asked(entry) => Some(entry),
                // Asked for earlier in the turn and not finished: wait for that.
                Landing::Nothing => locked.state.requests.last().map(|r| r.entry),
                Landing::Blocked => None,
            };
        }
        record::observe(
            &mut locked.state,
            &look,
            record::head_of(&call.place, &look),
        );
    }
    if let Some(entry) = asked {
        let limit = || Config::load(&call.place.root).turn_end_wait;
        let wait = || timing::wait(&call.aigit, entry, limit());
        let Ok(relocked) = locked.pause(&call.place.data(), wait) else {
            return Reply::Nothing;
        };
        locked = relocked;
        timing::results(&mut locked.state, &call.aigit, None);
        main_after_landing(call, &mut locked.state);
    }
    let state = &mut locked.state;
    // Nothing runs any more: every subagent is over.
    if settled == Some(true) {
        state.end_subagents();
    }
    // What was left running in the background is over, unless the host
    // says work still runs (when it cannot tell, the turn's end is the end).
    if settled != Some(false) {
        state.background = None;
    }
    state.last_files.clear();
    conflict::at_turn_end(state);
    let wait = confirm_wait(call, state);
    if wait != Wait::default() {
        locked = match wait_confirmed(call, locked, wait) {
            Some(locked) => locked,
            None => return Reply::Nothing,
        };
    }
    let reply = hand_over(&mut locked.state, call.host, call.event, mains, wait);
    // Idle for waking (docs/plus/agent/wake.md): the host did not say the turn
    // went wrong or left work running. When it could not say either way, the
    // idle is unsure and only hosts whose wake checks idleness ring on it.
    if settled != Some(false) && reply == Reply::Nothing && locked.state.session_ended.is_none() {
        locked.state.idle = Some(now());
        locked.state.idle_unsure = settled.is_none();
    } else {
        locked.state.idle = None;
        locked.state.idle_unsure = false;
    }
    let _ = locked.save(false);
    reply
}

/// The landing this turn end waited for may have moved main: words told
/// for main are checked against main as it is now. Read only when such
/// words wait to be said.
fn main_after_landing(call: &Call, state: &mut DirState) {
    if !state.words.iter().any(|w| w.main.is_some() && !w.done()) {
        return;
    }
    if let Ok(main) = git(&call.place.root, &["rev-parse", "--verify", "-q", MAIN_REF]) {
        state.main = Some(main);
    }
}

/// Todos to hand over now that wait for their teller (see `premise.rs`):
/// the end of the turn waits for that (letting go of the lock meanwhile),
/// at most until their wait is over and at most `confirmWait` seconds. So
/// what is handed over is not out of date, and what is confirmed is not
/// left for a later turn. A todo whose teller is still checking it after
/// that is not handed over now: it waits by the usual rules until it is
/// confirmed, taken back, or its wait is over.
fn wait_confirmed(call: &Call, mut locked: Locked, wait: Wait) -> Option<Locked> {
    let carried = Reply::Continue {
        reason: String::new(),
    };
    let continued = call.event.turn_end.as_ref().is_some_and(|t| t.continued);
    if continued || !call.host.can_reply(call.event, &carried) {
        return Some(locked);
    }
    let until = now().saturating_add(wait.confirm);
    loop {
        let at = now();
        if at >= until {
            return Some(locked);
        }
        let state = &mut locked.state;
        let pending = state.unsaid_todos(mains);
        // Visit every pending todo without short-circuiting so each initializes
        // its `stale_since` timer before `hand_over`.
        if !pending
            .into_iter()
            .fold(false, |any, i| state.unconfirmed(i, wait, at) | any)
        {
            return Some(locked);
        }
        let nap = || std::thread::sleep(Duration::from_millis(100));
        locked = locked.pause(&call.place.data(), nap).ok()?;
    }
}
