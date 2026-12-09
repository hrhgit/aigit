//! The end of a turn: the main agent's (a landing moment, and what it has
//! to act on and never came near is handed over), and a subagent's end
//! (its todos go on with it or go up to its superior).

use super::config::Config;
use super::conflict;
use super::deliver::{hand_over, refresh};
use super::hold;
use super::hook::{Call, confirm_wait, land_now};
use super::look::Look;
use super::outcome;
use super::premise::Wait;
use super::record;
use super::run::{MAIN_REF, git, now};
use super::state::{self, DirState, Locked};
use super::timing::{self, Landing};
use super::word::{CORE, MAIN, agent_of, mains};
use crate::contract::{Reply, TurnEnd};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

pub fn turn_end(call: &Call, mut locked: Locked) -> Reply {
    if call.event.subagent.is_some() {
        let agent = agent_of(call.event);
        // Standalone worktree subagent (no live main session or superior here)
        // runs the full publish / land / wait / hold-release turn-end flow (S-06).
        if locked.state.is_standalone_subagent(&agent) {
            return finish_turn(call, locked, Some(agent));
        }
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
        return reply;
    }
    finish_turn(call, locked, None)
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

/// Whether this `main_turn_end` invocation is still the newest hook for the
/// same active session after releasing and re-acquiring the directory lock.
fn turn_is_fresh(state: &DirState, snap_session: &Option<String>, snap_seq: u64) -> bool {
    state.session.id == *snap_session
        && state.session.hook_seq == snap_seq
        && state.session.ended.is_none()
}

/// If `on-event` raced `Stop`'s wait and consumed a new `land_env` rejection
/// first, emit the turn-end stderr notice anyway and withdraw the redundant
/// mid-turn `LAND_ENV` note (L-08).
fn report_raced_land_env(
    state: &mut DirState,
    land_env_before: Option<&str>,
    already_printed: bool,
) -> bool {
    if already_printed {
        return false;
    }
    let Some(alarm_text) = state.alarm_text("land_env") else {
        return false;
    };
    if land_env_before == Some(alarm_text) {
        return false;
    }
    let shown = state
        .landing
        .last_rejected
        .as_ref()
        .filter(|r| r.env_fault && !r.reason.is_empty())
        .map_or(alarm_text, |r| r.reason.as_str());
    eprintln!("aigit-agent: 落地因环境故障被退回（{shown}），已记入警报，先放行回合结束");
    state.withdraw(CORE, outcome::LAND_ENV);
    true
}

/// Resolve background status at turn end (M-04):
/// - `host_bg == Some(true)`: confirm/refresh the background lease.
/// - `host_bg == Some(false)`: host explicitly says no background work runs.
/// - `host_bg == None`: clear speculative `BeforeTool` leases silently; if a
///   confirmed lease is still held, skip Signal 1 with a notice but still allow
///   handing over todos and releasing `hold`.
fn resolve_turn_background(call: &Call, state: &mut DirState, host_bg: Option<bool>) -> bool {
    match host_bg {
        Some(true) => {
            state.session.mark_background_confirmed(now());
            true
        }
        Some(false) => false,
        None => {
            if state
                .session
                .background
                .as_ref()
                .is_some_and(|bg| bg.provisional)
            {
                state.session.background = None;
                false
            } else {
                hold::background_active(&call.place.data(), state)
            }
        }
    }
}

/// End of the main agent's turn — or of a standalone-worktree subagent
/// (`standalone_agent = Some(id)`): record everything, land when settled and
/// wait for the result, release `hold`, and hand over unsaid todos (S-06, M-02).
fn finish_turn(call: &Call, mut locked: Locked, standalone_agent: Option<String>) -> Reply {
    let turn_end = call.event.turn_end.as_ref();
    let settled = turn_end.and_then(TurnEnd::settled);
    let failed = turn_end.is_some_and(TurnEnd::failed);
    let continued = turn_end.is_some_and(|t| t.continued);
    let host_bg = turn_end.and_then(|t| t.background);
    let bg_running = resolve_turn_background(call, &mut locked.state, host_bg);
    let turn_unfinished = failed || settled == Some(false);
    let snap_session = locked.state.session.id.clone();
    let snap_seq = locked.state.session.hook_seq;
    let sub_ending = standalone_agent.is_some() && call.event.is_subagent_end();
    // Main turn end requires `settled == Some(true)`; a standalone subagent's
    // final stop (`is_subagent_end`) also lands when `settled` is unknown
    // (e.g. Claude/Codex `SubagentStop` omitting `background_tasks`) as long as
    // it did not fail and no background work is active (S-06).
    let can_land = if standalone_agent.is_some() {
        sub_ending && !bg_running && !failed && settled != Some(false)
    } else {
        !bg_running && !failed && settled == Some(true)
    };
    let allow_check = !bg_running && !failed && settled.is_none();

    let config = std::cell::OnceCell::new();
    let get_config = || config.get_or_init(|| Config::load_for(&call.place));
    let (mut asked, publish_ok) =
        publish_and_land_at_turn_end(call, &mut locked.state, bg_running, can_land, allow_check);
    if !turn_unfinished && asked.is_none() {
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

    let state = &mut locked.state;
    // Nothing runs any more: every remaining subagent is over.
    if settled == Some(true) && !bg_running && !failed {
        match standalone_agent.as_deref() {
            Some(agent) => state.end_other_subagents(agent),
            None => state.end_subagents(),
        }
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
    let mine = |owner: Option<&str>| match standalone_agent.as_deref() {
        None => mains(owner),
        Some(agent) => owner.is_none() || owner == Some(agent) || owner == Some(MAIN),
    };
    let reply = if turn_unfinished {
        Reply::Nothing
    } else {
        // On `continued == true`, `hand_over` will not block again: do not put
        // a fresh `main-conflict-again` todo that would trigger a wake loop (M-02).
        if !continued {
            conflict::at_turn_end(state, mine);
        }
        let wait = if state.inbox.words.iter().any(|w| state.awaits(w)) {
            get_config().wait
        } else {
            Wait::default()
        };
        if wait != Wait::default() {
            locked = match wait_confirmed(call, locked, mine, wait, &snap_session, snap_seq) {
                Some(locked) => locked,
                None => return Reply::Nothing,
            };
        }
        hand_over(&mut locked.state, call.host, call.event, mine, wait)
    };
    finalize_turn_state(
        &mut locked.state,
        standalone_agent.as_deref(),
        sub_ending,
        bg_running,
        turn_unfinished,
        continued,
        settled,
        publish_ok,
        &reply,
    );
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    let needs_hold = locked.state.session.background.is_some();
    drop(locked);
    hold::ensure(&call.place, needs_hold);
    reply
}

/// Release the directory lock while waiting on landing `entry`, process the
/// result, and return `None` if a newer hook or session superseded this turn.
fn wait_for_landing(
    call: &Call,
    mut locked: Locked,
    entry: i64,
    snap_session: &Option<String>,
    snap_seq: u64,
    limit: Duration,
) -> Option<Locked> {
    let land_env_before = locked.state.alarm_text("land_env").map(str::to_string);
    let mut waited = None;
    locked = match locked.pause(&call.place.data(), || {
        waited = timing::wait(&call.aigit, entry, limit);
    }) {
        Ok(relocked) => relocked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return None;
        }
    };
    let printed_env_fault =
        timing::results_with_mode(&mut locked.state, &call.aigit, None, true, waited.as_ref());
    main_after_landing(call, &mut locked.state);
    report_raced_land_env(
        &mut locked.state,
        land_env_before.as_deref(),
        printed_env_fault,
    );
    if !turn_is_fresh(&locked.state, snap_session, snap_seq) {
        if let Err(e) = locked.save(false) {
            eprintln!("aigit-agent: {e}");
        }
        return None;
    }
    Some(locked)
}

/// Update `session.ended` (standalone subagent exit) or `session.idle` (main
/// agent) after `hand_over`. Skips marking `idle` when `continued == true`
/// deliberately skipped unsaid todos so sibling `main_advanced` does not start
/// an infinite wake loop (M-02).
#[allow(clippy::too_many_arguments)]
fn finalize_turn_state(
    state: &mut DirState,
    standalone_agent: Option<&str>,
    sub_ending: bool,
    bg_running: bool,
    turn_unfinished: bool,
    continued: bool,
    settled: Option<bool>,
    publish_ok: bool,
    reply: &Reply,
) {
    if let Some(agent) = standalone_agent {
        if sub_ending && !bg_running && *reply == Reply::Nothing {
            state.end_agent(agent, MAIN);
            state.session.ended = Some(now());
        }
        state.session.idle = None;
        state.session.idle_unsure = false;
        return;
    }
    let skipped_todos = continued && !state.unsaid_todos(mains).is_empty();
    if !turn_unfinished
        && !skipped_todos
        && publish_ok
        && *reply == Reply::Nothing
        && state.session.ended.is_none()
    {
        state.session.idle = Some(now());
        state.session.idle_unsure = settled.is_none();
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
    bg_running: bool,
    can_land: bool,
    allow_check: bool,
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
    let signal = if can_land {
        Some("turn_end")
    } else if allow_check && version_checked {
        Some("check")
    } else {
        None
    };
    if bg_running {
        if look.version.is_some() {
            eprintln!("aigit-agent: 后台命令还在跑，这一版先不落地");
        }
    } else if let Some(signal) = signal
        && look.version.is_some()
    {
        // Release any holder from earlier in the turn before waiting on landing.
        state.session.background = None;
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
/// at most until their wait is over and at most `confirmWait` seconds.
/// Returns `None` if a newer hook or session invalidated this turn end.
fn wait_confirmed(
    call: &Call,
    mut locked: Locked,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
    snap_session: &Option<String>,
    snap_seq: u64,
) -> Option<Locked> {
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
        let pending = locked.state.unsaid_todos(&mine);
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
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
                return None;
            }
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
        locked = match state::lock(&data, &dir) {
            Ok(locked) => locked,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return None;
            }
        };
        if !turn_is_fresh(&locked.state, snap_session, snap_seq) {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::state::RejectedLanding;
    use crate::core::word::Word;

    #[test]
    fn turn_is_fresh_rejects_session_change_hook_seq_advance_and_session_end() {
        let mut st = DirState::fresh("/tmp/demo");
        st.session.id = Some("s1".into());
        st.session.hook_seq = 7;
        assert!(turn_is_fresh(&st, &Some("s1".into()), 7));

        let mut advanced = st.clone();
        advanced.session.hook_seq = 8;
        assert!(!turn_is_fresh(&advanced, &Some("s1".into()), 7));

        let mut switched = st.clone();
        switched.session.id = Some("s2".into());
        assert!(!turn_is_fresh(&switched, &Some("s1".into()), 7));

        let mut ended = st.clone();
        ended.session.ended = Some(100);
        assert!(!turn_is_fresh(&ended, &Some("s1".into()), 7));
    }

    #[test]
    fn report_raced_land_env_reports_once_and_withdraws_mid_turn_note() {
        let mut st = DirState::fresh("/tmp/demo");
        st.raise("land_env", "环境故障：missing".into());
        st.landing.last_rejected = Some(RejectedLanding {
            version: "v1".into(),
            main: "m1".into(),
            reason: "hook 无法启动：perm".into(),
            env_fault: true,
        });
        st.put(
            Word::new(
                CORE,
                outcome::LAND_ENV,
                false,
                vec!["f.txt".into()],
                "note".into(),
            ),
            false,
        );

        // Already printed by `results_with_mode`: do not print twice.
        assert!(!report_raced_land_env(&mut st, None, true));
        // Unchanged alarm from before `pause`: do not print again.
        assert!(!report_raced_land_env(
            &mut st,
            Some("环境故障：missing"),
            false
        ));
        // Newly raised by `on-event` during `pause`: prints and withdraws LAND_ENV note.
        assert!(report_raced_land_env(&mut st, None, false));
        assert!(
            !st.inbox
                .words
                .iter()
                .any(|w| w.from == CORE && w.key == outcome::LAND_ENV)
        );
    }
}
