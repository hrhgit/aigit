//! Lock-releasing waits at `TurnEnd`: waiting for a requested landing to settle
//! (`wait_for_landing`), waiting for external `tell` premises to be confirmed
//! (`wait_confirmed`), and freshness checks after re-acquiring the lock.

use super::hook::Call;
use super::look::{LandingView, Look, QueueEntry};
use super::outcome;
use super::premise::Wait;
use super::run::{MAIN_REF, git, now};
use super::state::{self, DirState, Locked};
use super::timing;
use crate::contract::Reply;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Whether this `finish_lead` invocation is still the newest hook for the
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

/// Build a [`LandingView`] after `timing::wait` returns `waited`: reuses the
/// returned entry without an extra `aigit status` subprocess when this turn
/// is still fresh and the entry belongs to the current change (M-22); falls
/// back to a live `aigit status` read if stale or timed out.
fn view_after_wait(
    call: &Call,
    state: &DirState,
    fresh: bool,
    waited: Option<&Value>,
) -> Option<LandingView> {
    if fresh
        && let Some(raw) = waited
        && let Some(qe) = QueueEntry::from_value(raw)
    {
        let entry_change = raw["change"].as_str();
        if entry_change.is_none() || entry_change == state.repo.change.as_deref() {
            return Some(LandingView {
                change: state.repo.change.clone(),
                version: state.repo.version.clone(),
                main: state.repo.main.clone(),
                last_entry: Some(qe),
                last_landed: None,
            });
        }
    }
    call.aigit
        .status()
        .ok()
        .map(|v| Look::from(&v).landing_view())
}

/// Release the directory lock while waiting on landing `entry`; reconcile via
/// `outcome::settle`, print an environment-fault notice on stderr at most once
/// per entry id when still fresh (preserving `land-env:<entry>` for a newer
/// session when stale, S-12), and return `None` if superseded.
pub(super) fn wait_for_landing(
    call: &Call,
    mut locked: Locked,
    entry: i64,
    snap_session: &Option<String>,
    snap_seq: u64,
    limit: Duration,
) -> Option<Locked> {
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
    let fresh = turn_is_fresh(&locked.state, snap_session, snap_seq);
    if let Some(view) = view_after_wait(call, &locked.state, fresh, waited.as_ref()) {
        let settled = outcome::settle(&mut locked.state, &call.place, &view);
        if fresh
            && let Some(env_fault) = settled.env_fault
            && locked.state.landing.reported_env_entry != Some(env_fault.entry)
        {
            eprintln!(
                "aigit-agent: 落地因环境故障被退回（{}），已记入警报，先放行回合结束",
                env_fault.shown
            );
            locked.state.landing.reported_env_entry = Some(env_fault.entry);
            outcome::withdraw_land_env_words(&mut locked.state);
        }
    }
    main_after_landing(call, &mut locked.state);
    if fresh {
        return Some(locked);
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    None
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
}
