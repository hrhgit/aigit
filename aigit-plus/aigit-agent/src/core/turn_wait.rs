//! Lock-releasing waits at `TurnEnd`: waiting for a requested landing to settle
//! (`wait_for_landing`), waiting for external `tell` premises to be confirmed
//! (`wait_confirmed`), and freshness checks after re-acquiring the lock.

use super::delivery::note::Premise;
use super::delivery::premise::{Wait, premise_unconfirmed};
use super::hook::Call;
use super::landing;
use super::place::Place;
use super::run::now;
use super::snapshot::{LandingView, Snapshot};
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

struct WaitTarget<'a> {
    change: Option<&'a str>,
    version: Option<&'a str>,
    entry: i64,
    snap_session: &'a Option<String>,
    snap_seq: u64,
    snap_main: Option<&'a str>,
    snap_stir_seq: u64,
}

struct PreparedWaitedStatus {
    snap: Snapshot,
    view: LandingView,
    prefetched: Option<Vec<String>>,
}

fn fetch_waited_status(
    call: &Call,
    target: &WaitTarget<'_>,
) -> Result<PreparedWaitedStatus, String> {
    let raw = call.aigit.status().map_err(|e| e.to_string())?;
    let snap = Snapshot::from(&raw);
    let view = snap.landing_view();
    let prefetched =
        landing::waited_entry_matches(&view, target.change, target.version, target.entry)
            .then(|| landing::prefetch_failure_files(&call.place, &view))
            .flatten();
    Ok(PreparedWaitedStatus {
        snap,
        view,
        prefetched,
    })
}

fn apply_waited_status(
    state: &mut DirState,
    prepared: &PreparedWaitedStatus,
    target: &WaitTarget<'_>,
    print_env: bool,
) {
    // Merge only the fields this wait owns so concurrent `tell` notes and newer
    // `on-event` main/conflict updates survive a single unlocked status fetch.
    super::record::switch(state, &prepared.snap);
    let main_moved_concurrently = state.repo.main.as_deref() != target.snap_main
        && prepared.snap.main.as_deref() != state.repo.main.as_deref();
    let stir_advanced_on_same_main = state.inbox.stir_seq != target.snap_stir_seq
        && prepared.snap.main.as_deref() == target.snap_main;
    let preserve_main = main_moved_concurrently || stir_advanced_on_same_main;
    if !preserve_main {
        super::conflict::track_main(state, &prepared.snap);
    }
    let main_guard = if preserve_main {
        landing::MainGuard::Preserve
    } else {
        landing::MainGuard::Advance(None)
    };
    landing::settle_waited_precomputed(
        state,
        &prepared.view,
        prepared.prefetched.as_deref(),
        target.change,
        target.version,
        target.entry,
        print_env,
        main_guard,
    );
}

fn can_settle_waited(state: &DirState, target: &WaitTarget<'_>) -> bool {
    state.session.ended.is_none()
        && state.repo.change.as_deref() == target.change
        && state.repo.version.as_deref() == target.version
}

fn finish_unapplied_wait(place: &Place, mut locked: Locked, fresh: bool) -> Option<Locked> {
    if !fresh {
        return None;
    }
    main_after_landing(place, &mut locked.state);
    Some(locked)
}

fn reconcile_after_wait(
    place: &Place,
    dir: &str,
    target: &WaitTarget<'_>,
    fetch: impl FnOnce() -> Result<PreparedWaitedStatus, String>,
) -> Option<Locked> {
    let data = place.data();
    let fetched = fetch();
    let mut locked = match state::lock(&data, dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return None;
        }
    };
    let fresh = turn_is_fresh(&locked.state, target.snap_session, target.snap_seq);
    let prepared = match fetched {
        Ok(prepared) => prepared,
        Err(e) => {
            eprintln!("aigit-agent: 等落地后读取目录现状失败：{e}");
            return finish_unapplied_wait(place, locked, fresh);
        }
    };
    if !can_settle_waited(&locked.state, target) {
        return finish_unapplied_wait(place, locked, fresh);
    }
    apply_waited_status(&mut locked.state, &prepared, target, fresh);
    main_after_landing(place, &mut locked.state);
    if fresh {
        return Some(locked);
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    None
}

/// Release the directory lock while waiting on landing `entry` and fetching the
/// post-wait directory status and any fallback rejection file list; re-acquire
/// the lock once to merge the waited outcome purely in memory via
/// [`landing::settle_waited_precomputed`]. Prints an environment-fault notice
/// on stderr at most once per entry id when still fresh (preserving
/// `land-env:<entry>` for a newer session when stale, S-12), and returns `None`
/// if superseded.
pub(super) fn wait_for_landing(
    call: &Call,
    mut locked: Locked,
    entry: i64,
    snap_session: &Option<String>,
    snap_seq: u64,
    limit: Duration,
) -> Option<Locked> {
    let dir = locked.state.dir.clone();
    let change = locked.state.repo.change.clone();
    let version = locked.state.repo.version.clone();
    let snap_main = locked.state.repo.main.clone();
    let snap_stir_seq = locked.state.inbox.stir_seq;
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
        return None;
    }
    drop(locked);
    landing::wait(&call.aigit, entry, limit);
    let target = WaitTarget {
        change: change.as_deref(),
        version: version.as_deref(),
        entry,
        snap_session,
        snap_seq,
        snap_main: snap_main.as_deref(),
        snap_stir_seq,
    };
    reconcile_after_wait(&call.place, &dir, &target, || {
        fetch_waited_status(call, &target)
    })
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
        eprintln!("DBG wait begin pid={} dir={} watched={:?} state_main={:?} note={:?}", std::process::id(), dir, watched, locked.state.repo.main, locked.state.inbox.notes.iter().find(|n| n.key == "t").and_then(|n| n.premise.as_ref().and_then(|p| p.main.clone())));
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
                let status = probe_watched_items(
                    &state_path,
                    &watched,
                    wait,
                    now(),
                    snap_session,
                    snap_seq,
                );
                eprintln!("DBG probe pid={} status={status:?} stamp={last_stamp:?}", std::process::id());
                match status {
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
        eprintln!("DBG reacquire pid={} main={:?} note={:?} fresh={}", std::process::id(), locked.state.repo.main, locked.state.inbox.notes.iter().find(|n| n.key == "t").and_then(|n| n.premise.as_ref().and_then(|p| p.main.clone())), turn_is_fresh(&locked.state, snap_session, snap_seq));
        if !turn_is_fresh(&locked.state, snap_session, snap_seq) {
            return None;
        }
    }
}

#[cfg(test)]
#[path = "turn_wait_tests.rs"]
mod tests;
