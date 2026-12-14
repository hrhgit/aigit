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

/// Upper bound on lock-free post-wait status fetch retries when concurrent
/// updates modify the directory state file while `aigit status` runs unlocked.
const MAX_WAIT_SETTLE_ATTEMPTS: usize = 4;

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
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GuardSessionProbe {
    id: Option<String>,
    session_gen: u64,
    hook_seq: u64,
    ended: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GuardRepoProbe {
    change: Option<String>,
    version: Option<String>,
    main: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GuardInboxProbe {
    stir_seq: u64,
    event_seq: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StateGuardProbe {
    format: u32,
    session: GuardSessionProbe,
    repo: GuardRepoProbe,
    inbox: GuardInboxProbe,
}

/// Snapshot of on-disk state identity and monotonic/repo fields captured before
/// an unlocked `aigit status` call so a stale snapshot is never written back
/// over concurrent hooks, `on-event`, `tell`, or session switches.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WaitStateGuard {
    file: kit_platform::FileStamp,
    session_id: Option<String>,
    session_gen: u64,
    hook_seq: u64,
    ended: Option<u64>,
    stir_seq: u64,
    event_seq: i64,
    change: Option<String>,
    version: Option<String>,
    main: Option<String>,
}

impl WaitStateGuard {
    fn capture_unlocked(path: &Path) -> Option<Self> {
        let file_before = kit_platform::file_stamp(path)?;
        let bytes = std::fs::read(path).ok()?;
        let file_after = kit_platform::file_stamp(path)?;
        if file_before != file_after {
            return None;
        }
        let probe: StateGuardProbe = serde_json::from_slice(&bytes).ok()?;
        if probe.format != state::FORMAT {
            return None;
        }
        Some(Self {
            file: file_before,
            session_id: probe.session.id,
            session_gen: probe.session.session_gen,
            hook_seq: probe.session.hook_seq,
            ended: probe.session.ended,
            stir_seq: probe.inbox.stir_seq,
            event_seq: probe.inbox.event_seq,
            change: probe.repo.change,
            version: probe.repo.version,
            main: probe.repo.main,
        })
    }

    fn capture_locked(path: &Path, state: &DirState) -> Option<Self> {
        Some(Self {
            file: kit_platform::file_stamp(path)?,
            session_id: state.session.id.clone(),
            session_gen: state.session.session_gen,
            hook_seq: state.session.hook_seq,
            ended: state.session.ended,
            stir_seq: state.inbox.stir_seq,
            event_seq: state.inbox.event_seq,
            change: state.repo.change.clone(),
            version: state.repo.version.clone(),
            main: state.repo.main.clone(),
        })
    }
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
    // The number we waited on can now hold another version. A plain CLI
    // publish or external landing also need not advance hook_seq. Sync main
    // conflicts and settle only the change, version and entry read together now.
    super::record::switch(state, &prepared.snap);
    super::conflict::track_main(state, &prepared.snap);
    landing::settle_waited_precomputed(
        state,
        &prepared.view,
        prepared.prefetched.as_deref(),
        target.change,
        target.version,
        target.entry,
        print_env,
    );
}

fn can_settle_stale_wait(state: &DirState, target: &WaitTarget<'_>) -> bool {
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
    state_path: &Path,
    target: &WaitTarget<'_>,
    mut fetch: impl FnMut() -> Result<PreparedWaitedStatus, String>,
) -> Option<Locked> {
    let data = place.data();
    let mut before = WaitStateGuard::capture_unlocked(state_path);
    for attempt in 0..MAX_WAIT_SETTLE_ATTEMPTS {
        if before.is_none() {
            let locked = match state::lock(&data, dir) {
                Ok(locked) => locked,
                Err(e) => {
                    eprintln!("aigit-agent: {e}");
                    return None;
                }
            };
            before = WaitStateGuard::capture_locked(state_path, &locked.state);
            if before.is_none() {
                let fresh = turn_is_fresh(&locked.state, target.snap_session, target.snap_seq);
                return finish_unapplied_wait(place, locked, fresh);
            }
            drop(locked);
        }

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

        let after = WaitStateGuard::capture_locked(state_path, &locked.state);
        if before.is_some() && after == before {
            apply_waited_status(&mut locked.state, &prepared, target, fresh);
            main_after_landing(place, &mut locked.state);
            if fresh {
                return Some(locked);
            }
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
            }
            return None;
        }

        // Concurrent state update happened while `aigit status` / git diff ran
        // unlocked: discard the stale snapshot rather than overwriting newer state.
        let can_retry = (fresh || can_settle_stale_wait(&locked.state, target))
            && attempt + 1 < MAX_WAIT_SETTLE_ATTEMPTS;
        if !can_retry {
            return finish_unapplied_wait(place, locked, fresh);
        }
        before = after;
        drop(locked);
    }
    None
}

/// Release the directory lock while waiting on landing `entry` and fetching the
/// post-wait directory status and any fallback rejection file list; re-acquire
/// the lock only to verify [`WaitStateGuard`] and reconcile purely in memory
/// via [`landing::settle_waited_precomputed`]. Prints an environment-fault
/// notice on stderr at most once per entry id when still fresh (preserving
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
    let state_path = locked.path().to_path_buf();
    let change = locked.state.repo.change.clone();
    let version = locked.state.repo.version.clone();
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
    };
    reconcile_after_wait(&call.place, &dir, &state_path, &target, || {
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
#[path = "turn_wait_tests.rs"]
mod tests;
