//! Lock-releasing waits at `TurnEnd`: waiting for a requested landing to settle
//! (`wait_for_landing`), waiting for external `tell` premises to be confirmed
//! (`wait_confirmed`), and freshness checks after re-acquiring the lock.

use super::hook::Call;
use super::note::Premise;
use super::outcome::{self, SettleAt};
use super::premise::{Wait, premise_unconfirmed};
use super::run::{MAIN_REF, now};
use super::snapshot::{LandingView, QueueEntry, Snapshot};
use super::state::{self, DirState, Locked};
use super::timing;
use crate::contract::Reply;
use aigit_plugin_kit::git as kit_git;
use aigit_plugin_kit::platform as kit_platform;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, SystemTime};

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
    let has_reverted_notes = state
        .inbox
        .notes
        .iter()
        .any(|w| w.from == super::note::CORE && super::reverted::is_reverted_key(&w.key));
    if fresh
        && !has_reverted_notes
        && let Some(raw) = waited
        && let Some(qe) = QueueEntry::from_value(raw)
    {
        let entry_change = raw["change"].as_str();
        if entry_change.is_none() || entry_change == state.repo.change.as_deref() {
            return Some(LandingView {
                change: state.repo.change.clone(),
                version: state.repo.version.clone(),
                main: state.repo.main.clone(),
                base: state.repo.head.clone(),
                last_entry: Some(qe),
                last_landed: None,
                reverted: Vec::new(),
            });
        }
    }
    call.aigit
        .status()
        .ok()
        .map(|v| Snapshot::from(&v).landing_view())
}

/// Reconcile a landing view at an agent boundary (`TurnEnd` or clean commit tool
/// call): hangs `land-failed:<entry>` / `land-env:<entry>`, and when `print_env`
/// is true prints a one-time stderr notice per env-fault entry id and withdraws
/// `land-env*`.
pub(super) fn settle_boundary(
    call: &Call,
    state: &mut DirState,
    view: &LandingView,
    print_env: bool,
) {
    let settled = outcome::settle(state, &call.place, view, SettleAt::Boundary);
    if print_env
        && let Some(env_fault) = settled.env_fault
        && state.landing.reported_env_entry != Some(env_fault.entry)
    {
        eprintln!(
            "aigit-agent: 落地因环境故障被拒（{}），已记入警报，先放行回合结束",
            env_fault.shown
        );
        state.landing.reported_env_entry = Some(env_fault.entry);
        outcome::withdraw_land_env_notes(state);
    }
}

/// Release the directory lock while waiting on landing `entry`; reconcile via
/// `settle_boundary`, print an environment-fault notice on stderr at most once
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
        settle_boundary(call, &mut locked.state, &view, fresh);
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

/// The landing this turn end waited for may have moved main: notes told
/// for main are checked against main as it is now. Read only when such
/// notes wait to be delivered.
fn main_after_landing(call: &Call, state: &mut DirState) {
    if !state
        .inbox
        .notes
        .iter()
        .any(|w| w.main().is_some() && !w.finished())
    {
        return;
    }
    if let Some(main) = kit_git::resolve_ref_fast(&call.place.gitdir, &call.place.common, MAIN_REF)
    {
        state.repo.main = Some(main);
    }
}

/// Snapshot of a state file's size, mtime, and inode so `wait_confirmed`
/// detects atomic replacements even within the same filesystem timestamp tick.
fn file_stamp(path: &Path) -> Option<(u64, Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((
        meta.len(),
        meta.modified().ok(),
        kit_platform::file_inode(&meta),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SessionProbe {
    id: Option<String>,
    hook_seq: u64,
    ended: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RepoProbe {
    main: Option<String>,
    version_tree: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoteProbe {
    key: String,
    from: String,
    todo: bool,
    since: u64,
    said: Option<u64>,
    premise: Option<Premise>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InboxProbe {
    notes: Vec<NoteProbe>,
}

/// Minimal partial deserialization used while polling in `wait_confirmed`:
/// reads only freshness headers and the watched note entries' premise fields,
/// skipping full `DirState` fields and never locking or loading `<key>.seen.json`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct WaitProbe {
    format: u32,
    session: SessionProbe,
    repo: RepoProbe,
    inbox: InboxProbe,
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeStatus {
    StillWaiting,
    Resolved,
    Stale,
}

fn probe_watched_items(
    path: &Path,
    watched: &[(String, String)],
    wait: Wait,
    at: u64,
    snap_session: &Option<String>,
    snap_seq: u64,
) -> Option<ProbeStatus> {
    let bytes = std::fs::read(path).ok()?;
    let probe: WaitProbe = serde_json::from_slice(&bytes).ok()?;
    if probe.format != state::FORMAT {
        return None;
    }
    if probe.session.id != *snap_session
        || probe.session.hook_seq != snap_seq
        || probe.session.ended.is_some()
    {
        return Some(ProbeStatus::Stale);
    }
    let still_waiting = watched.iter().any(|(from, key)| {
        probe.inbox.notes.iter().any(|w| {
            w.from == *from
                && w.key == *key
                && w.todo
                && w.said.is_none()
                && premise_unconfirmed(
                    probe.repo.version_tree.as_deref(),
                    probe.repo.main.as_deref(),
                    w.since,
                    w.premise.as_ref(),
                    wait,
                    at,
                )
        })
    });
    Some(if still_waiting {
        ProbeStatus::StillWaiting
    } else {
        ProbeStatus::Resolved
    })
}

/// Todos to hand over now that wait for their teller (see `premise.rs`):
/// the end of the turn waits for that (letting go of the lock meanwhile),
/// at most until their wait is over and at most `confirmWait` seconds.
/// During polling, only `stat`s the state file and parses the watched items
/// via [`WaitProbe`] without acquiring the lock or loading `<key>.seen.json`.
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

    let mut saved_initial = false;
    loop {
        let at = now();
        let watched: Vec<(String, String)> = locked
            .state
            .inbox
            .notes
            .iter()
            .filter(|w| {
                w.todo
                    && !w.finished()
                    && mine(w.owner.as_deref())
                    && locked.state.is_unconfirmed(w, wait, at)
            })
            .map(|w| (w.from.clone(), w.key.clone()))
            .collect();
        if watched.is_empty() || at >= until {
            return Some(locked);
        }
        if !saved_initial {
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
                return None;
            }
            saved_initial = true;
        }
        let mut last_stamp = file_stamp(&state_path);
        drop(locked);

        // Poll lock-free: only re-read minimal watched entries when the state
        // file changes, and re-acquire the directory lock once resolved/stale/expired.
        let mut step = Duration::from_millis(50);
        while now() < until {
            std::thread::sleep(step);
            let cur_stamp = file_stamp(&state_path);
            if cur_stamp != last_stamp {
                last_stamp = cur_stamp;
                match probe_watched_items(
                    &state_path,
                    &watched,
                    wait,
                    now(),
                    snap_session,
                    snap_seq,
                ) {
                    Some(ProbeStatus::StillWaiting) => {
                        step = Duration::from_millis(50);
                        continue;
                    }
                    Some(ProbeStatus::Resolved | ProbeStatus::Stale) | None => break,
                }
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
    use crate::core::note::{Note, TELL};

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
    fn probe_watched_items_tracks_only_watched_note_and_freshness_without_seen_sidecar() {
        let tmp = std::env::temp_dir().join(format!(
            "aigit-agent-wait-probe-{}.json",
            std::process::id()
        ));
        let mut st = DirState::fresh("/tmp/demo");
        st.session.id = Some("s1".into());
        st.session.hook_seq = 3;
        st.repo.main = Some("m2".into());
        let mut w = Note::new(TELL, "tests", true, vec!["a.rs".into()], "fix".into());
        w.since = 1000;
        w.premise_mut().main = Some("m1".into());
        st.inbox.notes.push(w);
        std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();

        let watched = vec![(TELL.to_string(), "tests".to_string())];
        let wait = Wait {
            confirm: 10,
            check: 60,
        };
        assert_eq!(
            probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
            Some(ProbeStatus::StillWaiting)
        );
        // Confirming the watched word flips to Resolved immediately.
        st.confirm(TELL, "tests", None, Some("m2".into()));
        std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();
        assert_eq!(
            probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
            Some(ProbeStatus::Resolved)
        );
        // Advancing hook_seq flips to Stale.
        st.session.hook_seq = 4;
        std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();
        assert_eq!(
            probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
            Some(ProbeStatus::Stale)
        );
        let _ = std::fs::remove_file(&tmp);
    }
}
