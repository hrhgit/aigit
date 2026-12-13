//! Lock-releasing waits at `TurnEnd`: waiting for a requested landing to settle
//! (`wait_for_landing`), waiting for external `tell` premises to be confirmed
//! (`wait_confirmed`), and freshness checks after re-acquiring the lock.

use super::delivery::note::Premise;
use super::delivery::premise::{Wait, premise_unconfirmed};
use super::hook::Call;
use super::landing;
use super::place::Place;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{self, DirState, Locked};
use crate::contract::Reply;
use aigit_plugin_kit::platform as kit_platform;
use serde::Deserialize;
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

/// Release the directory lock while waiting on landing `entry`; reconcile via
/// `landing::settle_waited`, print an environment-fault notice on stderr at most once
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
    let change = locked.state.repo.change.clone();
    let version = locked.state.repo.version.clone();
    locked = match locked.pause(&call.place.data(), || {
        landing::wait(&call.aigit, entry, limit);
    }) {
        Ok(relocked) => relocked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return None;
        }
    };
    let fresh = turn_is_fresh(&locked.state, snap_session, snap_seq);
    match call.aigit.status() {
        Ok(raw) => {
            // The number we waited on can now hold another version. A plain
            // CLI publish or external landing also need not advance hook_seq.
            // Sync main conflicts and settle only the change, version and entry
            // read together now.
            let snap = Snapshot::from(&raw);
            super::record::switch(&mut locked.state, &snap);
            super::conflict::track_main(&mut locked.state, &snap);
            let view = snap.landing_view();
            landing::settle_waited(
                &mut locked.state,
                &call.place,
                &view,
                change.as_deref(),
                version.as_deref(),
                entry,
                fresh,
            );
        }
        Err(e) => eprintln!("aigit-agent: 等落地后读取目录现状失败：{e}"),
    }
    main_after_landing(&call.place, &mut locked.state);
    if fresh {
        return Some(locked);
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    None
}

/// Main may have moved during this turn end (by this turn's synchronous or
/// waited landing, or by another directory): notes told for main are checked
/// against `refs/aigit/main` as it is now. Read only when such notes wait to
/// be delivered.
pub(super) fn main_after_landing(place: &Place, state: &mut DirState) {
    if !state
        .inbox
        .notes
        .iter()
        .any(|w| w.main().is_some() && !w.finished())
    {
        return;
    }
    if let Some(main) = place.main_fast() {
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
    if continued || !call.replies.allows(&carried) {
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
    use crate::core::delivery::note::{Note, TELL};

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

    #[test]
    fn main_after_landing_refreshes_only_when_an_unfinished_main_note_exists() {
        let root = std::env::temp_dir().join(format!(
            "aigit-agent-main-after-landing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let gitdir = root.join(".git");
        let aigit_refs = gitdir.join("refs").join("aigit");
        std::fs::create_dir_all(&aigit_refs).unwrap();
        std::fs::create_dir_all(gitdir.join("aigit").join("hooks")).unwrap();
        std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let m1 = "1111111111111111111111111111111111111111";
        let m2 = "2222222222222222222222222222222222222222";
        std::fs::write(aigit_refs.join("main"), format!("{m2}\n")).unwrap();

        let place = Place::locate_at(&root).expect("locate fake git repo");
        assert_eq!(place.main_fast().as_deref(), Some(m2));

        // No unfinished `--main` note: skips reading `refs/aigit/main`.
        let mut st = DirState::fresh(root.to_str().unwrap());
        st.repo.main = Some(m1.into());
        st.inbox
            .notes
            .push(Note::new(TELL, "plain", true, vec![], "fix".into()));
        main_after_landing(&place, &mut st);
        assert_eq!(st.repo.main.as_deref(), Some(m1));

        // Finished `--main` note: also skips reading `refs/aigit/main`.
        let mut done = Note::new(TELL, "done", true, vec![], "fix".into());
        done.premise_mut().main = Some(m1.into());
        done.finish(100);
        st.inbox.notes.push(done);
        main_after_landing(&place, &mut st);
        assert_eq!(st.repo.main.as_deref(), Some(m1));

        // Unfinished `--main` note: refreshes `state.repo.main` from `refs/aigit/main`.
        let mut live = Note::new(TELL, "live", true, vec![], "fix".into());
        live.premise_mut().main = Some(m1.into());
        st.inbox.notes.push(live);
        main_after_landing(&place, &mut st);
        assert_eq!(st.repo.main.as_deref(), Some(m2));

        let _ = std::fs::remove_dir_all(&root);
    }
}
