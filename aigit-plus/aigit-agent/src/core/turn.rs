//! The end of a turn: the main agent's (a landing moment, and what it has
//! to act on and never came near is handed over), and a subagent's end
//! (its todos go on with it or go up to its superior).

use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hold;
use super::hook::{Call, confirm_wait, land_now};
use super::look::Look;
use super::premise::Wait;
use super::record;
use super::run::{MAIN_REF, git, now};
use super::state::{self, DirState, Locked};
use super::timing::{self, Landing};
use super::word::{MAIN, agent_of, mains};
use crate::contract::Reply;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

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
    let heir = state.session.agents.get(&agent).cloned();
    let heir = heir.unwrap_or_else(|| MAIN.into());
    state.end_agent(&agent, &heir);
    Reply::Nothing
}

/// End of the main agent's turn: record everything; if the host says the
/// turn really ended, land and wait for the result a while. Then hand over
/// the todos that were never said (a landing that failed, a conflict with
/// main still there), unless the turn was already kept going once.
fn main_turn_end(call: &Call, mut locked: Locked) -> Reply {
    let turn_end = call.event.turn_end.as_ref();
    let settled = turn_end.and_then(crate::contract::TurnEnd::settled);
    let failed = turn_end.is_some_and(crate::contract::TurnEnd::failed);
    let host_bg = turn_end.and_then(|t| t.background);
    // When the host explicitly reports whether background work is still running,
    // trust it (so a finished command does not stay blocked by a `hold` that is
    // waiting on this turn end to exit). When the host cannot tell, go by
    // whether `hold` is still alive.
    let bg_running = match host_bg {
        Some(running) => running,
        None => hold::held(&call.place.data(), &locked.state.dir),
    };
    let turn_unfinished = failed || bg_running || settled == Some(false);
    // When the host reports background work is still running (e.g. agy's
    // `Stop(fullyIdle: false)` after a command auto-backgrounded without
    // firing `PostToolUse`), ensure `hold` protects the worktree from catch-up
    // merges while the background command finishes.
    if host_bg == Some(true) {
        locked.state.session.mark_background_confirmed(now());
    }
    let mut asked =
        publish_and_land_at_turn_end(call, &mut locked.state, bg_running, failed, settled);
    // Even when `settled` is unknown (`None`) or `look.version` is absent, wait
    // for any landing already enqueued earlier in this finished turn.
    if !turn_unfinished && asked.is_none() {
        asked = locked.state.landing.requests.last().map(|r| r.entry);
    }
    if let Some(entry) = asked {
        let limit = || Config::load(&call.place.root).turn_end_wait;
        let wait = || timing::wait(&call.aigit, entry, limit());
        let Ok(relocked) = locked.pause(&call.place.data(), wait) else {
            return Reply::Nothing;
        };
        locked = relocked;
        timing::results_with_mode(&mut locked.state, &call.aigit, None, true);
        main_after_landing(call, &mut locked.state);
    }
    let state = &mut locked.state;
    // Nothing runs any more: every subagent is over.
    if settled == Some(true) && !bg_running && !failed {
        state.end_subagents();
    }
    // Clear `background` unless the host explicitly says work still runs, or
    // the turn failed without telling us whether background work stopped.
    if host_bg == Some(false) || (host_bg.is_none() && settled != Some(false)) {
        state.session.background = None;
    }
    if !turn_unfinished {
        state.session.last_files.clear();
        state.clear_due();
    }
    let reply = if turn_unfinished {
        Reply::Nothing
    } else {
        conflict::at_turn_end(state);
        let wait = confirm_wait(call, state);
        if wait != Wait::default() {
            locked = match wait_confirmed(call, locked, wait) {
                Some(locked) => locked,
                None => return Reply::Nothing,
            };
        }
        hand_over(&mut locked.state, call.host, call.event, mains, wait)
    };
    // Idle for waking (docs/plus/agent/wake.md): the host did not say the turn
    // went wrong or left work running. When it could not say either way, the
    // idle is unsure and only hosts whose wake checks idleness ring on it.
    if !turn_unfinished && reply == Reply::Nothing && locked.state.session.ended.is_none() {
        locked.state.session.idle = Some(now());
        locked.state.session.idle_unsure = settled.is_none();
    } else {
        locked.state.session.idle = None;
        locked.state.session.idle_unsure = false;
    }
    let _ = locked.save(false);
    hold::ensure(&call.place.data(), &locked.state);
    reply
}

/// Publish the directory at turn end and, when settled without errors or
/// running background work, request landing. Returns the queue entry to wait
/// on if one is active.
fn publish_and_land_at_turn_end(
    call: &Call,
    state: &mut DirState,
    bg_running: bool,
    failed: bool,
    settled: Option<bool>,
) -> Option<i64> {
    let out = call.aigit.publish(&[]).ok()?;
    let look = Look::from(&out);
    refresh(state, &call.place, &call.aigit, &look);
    let mut asked = None;
    if bg_running {
        if look.version.is_some() {
            eprintln!("aigit-agent: 后台命令还在跑，这一版先不落地");
        }
    } else if !failed && settled == Some(true) && look.version.is_some() {
        // Release any holder from earlier in the turn before waiting on landing.
        state.session.background = None;
        asked = match land_now(call, state, &look, "turn_end") {
            Landing::Asked(entry) => Some(entry),
            // Asked for earlier in the turn and not finished: wait for that.
            Landing::Nothing => state.landing.requests.last().map(|r| r.entry),
            Landing::Blocked => None,
        };
    }
    record::observe(state, &look, record::head_of(&call.place, &look));
    asked
}

/// The landing this turn end waited for may have moved main: words told
/// for main are checked against main as it is now. Read only when such
/// words wait to be said.
fn main_after_landing(call: &Call, state: &mut DirState) {
    if !state
        .inbox
        .words
        .iter()
        .any(|w| w.main().is_some() && !w.done())
    {
        return;
    }
    if let Ok(main) = git(&call.place.root, &["rev-parse", "--verify", "-q", MAIN_REF]) {
        state.repo.main = Some(main);
    }
}

/// Snapshot of a state file's size and modification time so `wait_confirmed`
/// can detect external `tell` updates without rewriting or relocking 10x/sec.
fn file_stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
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
    let data = call.place.data();
    let dir = locked.state.dir.clone();
    let state_path = locked.path().to_path_buf();

    // Visit every pending todo once to initialize `stale_since` before releasing the lock.
    let mut saved_initial = false;
    loop {
        let at = now();
        let pending = locked.state.unsaid_todos(mains);
        let mut dirty = false;
        let mut any_unconfirmed = false;
        for i in pending {
            let had_stale = locked.state.inbox.words[i].stale_since().is_some();
            if locked.state.unconfirmed(i, wait, at) {
                any_unconfirmed = true;
            }
            if !had_stale && locked.state.inbox.words[i].stale_since().is_some() {
                dirty = true;
            }
        }
        if !any_unconfirmed || at >= until {
            return Some(locked);
        }
        if dirty || !saved_initial {
            let _ = locked.save(false);
            saved_initial = true;
        }
        // Release the lock without rewriting unchanged state on disk.
        let last_stamp = file_stamp(&state_path);
        drop(locked);

        let recheck_at = Instant::now() + Duration::from_millis(500);
        let mut step = Duration::from_millis(50);
        while now() < until && Instant::now() < recheck_at {
            std::thread::sleep(step);
            if file_stamp(&state_path) != last_stamp {
                break;
            }
            step = (step * 2).min(Duration::from_millis(200));
        }
        locked = state::lock(&data, &dir).ok()?;
    }
}
