//! Lock-releasing waits at `TurnEnd`: waiting for a requested landing to settle
//! (`wait_for_landing`), waiting for external `tell` premises to be confirmed
//! (`wait_confirmed`), and freshness / race checks after re-acquiring the lock.

use super::hold::HoldPlan;
use super::hook::Call;
use super::outcome;
use super::premise::Wait;
use super::run::{MAIN_REF, git, now};
use super::state::{self, DirState, Locked};
use super::timing;
use super::word::CORE;
use crate::contract::Reply;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Whether this `finish_turn` invocation is still the newest hook for the
/// same active session after releasing and re-acquiring the directory lock.
pub(super) fn turn_is_fresh(
    state: &DirState,
    snap_session: &Option<String>,
    snap_seq: u64,
) -> bool {
    state.session.id == *snap_session
        && state.session.hook_seq == snap_seq
        && state.session.ended.is_none()
}

/// If `on-event` raced `Stop`'s wait and consumed a new `land_env` rejection
/// first, emit the turn-end stderr notice anyway and withdraw the redundant
/// mid-turn `LAND_ENV` note (L-08).
pub(super) fn report_raced_land_env(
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

/// Release the directory lock while applying `pre_wait` holds and waiting on
/// landing `entry`; process the result and return `None` if a newer hook or
/// session superseded this turn.
pub(super) fn wait_for_landing(
    call: &Call,
    mut locked: Locked,
    pre_wait: HoldPlan,
    entry: i64,
    snap_session: &Option<String>,
    snap_seq: u64,
    limit: Duration,
) -> Option<Locked> {
    let land_env_before = locked.state.alarm_text("land_env").map(str::to_string);
    let mut waited = None;
    locked = match locked.pause(&call.place.data(), || {
        pre_wait.apply(&call.place);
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
pub(super) fn wait_confirmed(
    call: &Call,
    mut locked: Locked,
    mine: &impl Fn(Option<&str>) -> bool,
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
        let pending = locked.state.unsaid_todos(mine);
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

        assert!(!report_raced_land_env(&mut st, None, true));
        assert!(!report_raced_land_env(
            &mut st,
            Some("环境故障：missing"),
            false
        ));
        assert!(report_raced_land_env(&mut st, None, false));
        assert!(
            !st.inbox
                .words
                .iter()
                .any(|w| w.from == CORE && w.key == outcome::LAND_ENV)
        );
    }
}
