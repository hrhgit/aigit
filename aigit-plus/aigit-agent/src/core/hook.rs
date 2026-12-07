//! What the core does at each moment a host calls.

use super::config::Config;
use super::conflict;
use super::deliver::{anything_waiting, refresh, reply};
use super::look::Look;
use super::place::{Place, is_new_place};
use super::record::{self, Step};
use super::run::{Aigit, git, now};
use super::state::{self, DirState, Locked};
use super::timing::{self, Landing};
use super::words;
use crate::contract::{HookEvent, Host, Moment, Reply};

/// One hook call in one work directory.
pub struct Call<'a> {
    pub host: &'a dyn Host,
    pub event: &'a HookEvent,
    pub place: Place,
    pub aigit: Aigit,
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    let cwd = match &event.cwd {
        Some(cwd) => cwd.clone(),
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(_) => return Reply::Nothing,
        },
    };
    let Some(place) = Place::locate(&cwd) else {
        return Reply::Nothing;
    };
    let call = Call {
        host,
        event,
        aigit: Aigit::new(&place.root),
        place,
    };
    let dir = call.place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock(&call.place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return Reply::Nothing;
        }
    };
    seen(&mut locked.state, event);
    let reply = match event.moment {
        Moment::SessionStart => session_start(&call, &mut locked.state),
        Moment::SessionEnd => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel => hand_over(&call, &mut locked.state),
        Moment::BeforeTool => before_tool(&call, &mut locked.state),
        Moment::AfterTool => after_tool(&call, &mut locked.state),
        Moment::TurnEnd => return turn_end(&call, locked),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
}

/// Note which session works here, and whether it has ended.
fn seen(state: &mut DirState, event: &HookEvent) {
    state.last_hook = now();
    if event.moment == Moment::SessionEnd {
        if event.session.is_none() || event.session == state.session {
            state.session_ended = Some(now());
            // Nobody reads notes once the session is over; interrupts wait
            // for the next one.
            state.drop_notes();
        }
        return;
    }
    if event.session.is_some() {
        state.session = event.session.clone();
    }
    state.session_ended = None;
    state.clear_alarm("session_ended");
}

/// How the directory is now, and what is to be said brought up to date.
/// Before a tool runs, this is also the version the next step starts from.
fn look_now(call: &Call, state: &mut DirState) -> Option<Look> {
    let look = Look::from(&call.aigit.status().ok()?);
    refresh(state, &call.place, &call.aigit, &look);
    record::observe(state, &look, record::head(&call.place));
    Some(look)
}

/// Start of a session: remind to commit (once a session), and hand over
/// everything that waited, in order.
fn session_start(call: &Call, state: &mut DirState) -> Reply {
    look_now(call, state);
    let session = call.event.session.clone().unwrap_or_default();
    let first = (state.reminded.as_deref() != Some(session.as_str())).then(words::session_start);
    let reply = reply(state, call.host, call.event, first.clone());
    if first.is_some() && reply != Reply::Nothing {
        state.reminded = Some(session);
    }
    reply
}

/// Start of a turn, or before a model call: hand over what waits.
fn hand_over(call: &Call, state: &mut DirState) -> Reply {
    if call.event.moment == Moment::TurnStart || anything_waiting(state) {
        look_now(call, state);
    }
    reply(state, call.host, call.event, None)
}

/// Before a tool: refuse once to edit a file in conflict with main; mention
/// another change writing the same file; hand over what waits.
fn before_tool(call: &Call, state: &mut DirState) -> Reply {
    let writes: Vec<String> = call
        .event
        .tool
        .as_ref()
        .and_then(|t| t.writes.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|p| call.place.relative(p))
        .collect();
    if writes.is_empty() && !anything_waiting(state) {
        return Reply::Nothing;
    }
    let Some(look) = look_now(call, state) else {
        return reply(state, call.host, call.event, None);
    };
    // Refused only where the host can refuse: otherwise it is not "said".
    let can_deny = call.host.can_reply(
        call.event,
        &Reply::Deny {
            reason: String::new(),
        },
    );
    if can_deny && let Some(reason) = conflict::deny(state, &writes) {
        return Reply::Deny { reason };
    }
    conflict::peers(state, &call.aigit, &look, &writes);
    reply(state, call.host, call.event, None)
}

/// After a tool: record the version, look for a landing moment, hand over
/// what waits.
fn after_tool(call: &Call, state: &mut DirState) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let config = Config::load(&call.place.root);
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    let head = step.look.as_ref().and_then(|_| record::head(&call.place));
    let mut look = step.look.clone();
    if look.is_none() && anything_waiting(state) {
        look = call.aigit.status().ok().map(|v| Look::from(&v));
    }
    if let Some(look) = &look {
        refresh(state, &call.place, &call.aigit, look);
        conflict::peers(state, &call.aigit, look, &step.writes);
        record::switch(state, look);
    }
    // Signal 4: written into a new place. Land the version from before.
    let new_place = step.writes.iter().any(|w| is_new_place(&state.batch, w));
    let mut blocked = false;
    if new_place
        && let (Some(before), Some(look)) = (step.before.clone(), look.as_ref())
        && !state.batch.is_empty()
    {
        let message = land_message(&call.place, &state.batch);
        let landing = timing::land(
            state,
            &call.place,
            &call.aigit,
            look,
            &before,
            "new_place",
            &message,
        );
        blocked = landing == Landing::Blocked;
        if landing != Landing::Nothing {
            state.batch.clear();
        }
    }
    count_step(state, &step);
    // Signals 2, 3, 5 land the version of this moment; only from a version
    // this step recorded. One landing moment per step at most is counted.
    let signal = if let Some(look) = step.look.as_ref().filter(|_| !blocked) {
        if record::committed(state, &call.place, look, head.as_deref()) {
            Some("commit")
        } else if tool.ok == Some(true)
            && look.published.is_none()
            && tool
                .command
                .as_deref()
                .is_some_and(|c| timing::is_check(c, &config.checks))
        {
            Some("check")
        } else {
            None
        }
    } else {
        None
    };
    let signal = signal.or_else(|| {
        let idle = state.idle_steps >= config.idle_steps && !state.batch.is_empty();
        (idle && !blocked).then_some("idle")
    });
    if let Some(signal) = signal {
        if look.is_none() {
            look = call.aigit.status().ok().map(|v| Look::from(&v));
        }
        if let Some(look) = look.as_ref().filter(|l| l.version.is_some()) {
            land_now(call, state, look, signal);
        }
    }
    if let Some(look) = &look {
        record::observe(state, look, head);
    }
    reply(state, call.host, call.event, None)
}

/// Count a step toward signal 5, and add what it wrote to the batch.
fn count_step(state: &mut DirState, step: &Step) {
    if step.touched || !step.files.is_empty() {
        state.idle_steps = 0;
    } else {
        state.idle_steps += 1;
    }
    for file in &step.files {
        if !state.batch.contains(file) {
            state.batch.push(file.clone());
        }
    }
}

/// Ask to land the version of this moment.
fn land_now(call: &Call, state: &mut DirState, look: &Look, signal: &str) -> Landing {
    let Some(version) = look.version.clone() else {
        return Landing::Nothing;
    };
    let message = if signal == "commit" {
        git(&call.place.root, &["log", "-1", "--format=%s"]).unwrap_or_default()
    } else {
        land_message(&call.place, &state.batch)
    };
    let landing = timing::land(
        state,
        &call.place,
        &call.aigit,
        look,
        &version,
        signal,
        &message,
    );
    if landing != Landing::Nothing {
        state.batch.clear();
        state.idle_steps = 0;
    }
    landing
}

/// What a landing not asked for by a commit says: the work directory's
/// name and the files it lands.
fn land_message(place: &Place, files: &[String]) -> String {
    let name = place
        .root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    words::land_message(&name, files)
}

/// End of a turn: record everything; if the host says the turn really
/// ended, land and wait for the result a while. Not landed: keep the turn
/// going once, unless it was already kept going.
fn turn_end(call: &Call, mut locked: Locked) -> Reply {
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
        record::observe(&mut locked.state, &look, record::head(&call.place));
    }
    if let Some(entry) = asked {
        let _ = locked.save(false);
        let dir = locked.state.dir.clone();
        drop(locked);
        let config = Config::load(&call.place.root);
        timing::wait(&call.aigit, entry, config.turn_end_wait);
        locked = match state::lock(&call.place.data(), &dir) {
            Ok(locked) => locked,
            Err(_) => return Reply::Nothing,
        };
        timing::results(&mut locked.state, &call.aigit, None);
    }
    let reply = reply(&mut locked.state, call.host, call.event, None);
    let _ = locked.save(false);
    reply
}
