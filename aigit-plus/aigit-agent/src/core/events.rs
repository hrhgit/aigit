//! `on-event`: aigit hands over new events. They update each concerned
//! directory's durable state (`main`, main conflicts, finished landings,
//! dropped-landing notes, queue alarms) and mark it `stirred` so the next
//! hook refreshes catch-up state. For landing outcome events (`landed`,
//! `rejected`, `canceled`, `noop`), one batched `aigit dirs --status --json`
//! call fetches live kernel [`LandingView`]s for all directories and runs the
//! same `outcome::settle` function used by hooks. Idle sessions are woken
//! afterward without holding directory state locks across I/O.

use super::config::Config;
use super::conflict;
use super::events_targets::resolve_targets;
use super::note::{CORE, Note};
use super::outcome::{self, SettleAt};
use super::place::Place;
use super::run::now;
use super::snapshot::{LandingView, strings};
use super::state::{self, DirState};
use super::{texts, wake};
use aigit_plugin_kit::center;
use aigit_plugin_kit::fsutil::DirMap;
use aigit_plugin_kit::util::{for_each_parallel, for_each_parallel_until};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The key of the note on landings main was put back from.
const DROPPED: &str = "dropped";

/// Single-source enum of every kernel event kind that `on-event` acts on.
/// Both `aigit.agent.events` registration (`SUBSCRIBED_EVENTS`) and all
/// `on-event` dispatch `match` arms come from this enum so adding a kind
/// cannot forget registration or handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SubscribedEvent {
    ConflictFound,
    ConflictCleared,
    Landed,
    Rejected,
    Noop,
    Canceled,
    Reverted,
    Closed,
    MainAdvanced,
    LandingsDropped,
    QueueAlarm,
}

impl SubscribedEvent {
    pub(super) const ALL: &'static [Self] = &[
        Self::ConflictFound,
        Self::ConflictCleared,
        Self::Landed,
        Self::Rejected,
        Self::Noop,
        Self::Canceled,
        Self::Reverted,
        Self::Closed,
        Self::MainAdvanced,
        Self::LandingsDropped,
        Self::QueueAlarm,
    ];

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::ConflictFound => "conflict_found",
            Self::ConflictCleared => "conflict_cleared",
            Self::Landed => "landed",
            Self::Rejected => "rejected",
            Self::Noop => "noop",
            Self::Canceled => "canceled",
            Self::Reverted => "reverted",
            Self::Closed => "closed",
            Self::MainAdvanced => "main_advanced",
            Self::LandingsDropped => "landings_dropped",
            Self::QueueAlarm => "queue_alarm",
        }
    }

    pub(super) fn parse(kind: &str) -> Option<Self> {
        match kind {
            "conflict_found" => Some(Self::ConflictFound),
            "conflict_cleared" => Some(Self::ConflictCleared),
            "landed" => Some(Self::Landed),
            "rejected" => Some(Self::Rejected),
            "noop" => Some(Self::Noop),
            "canceled" => Some(Self::Canceled),
            "reverted" => Some(Self::Reverted),
            "closed" => Some(Self::Closed),
            "main_advanced" => Some(Self::MainAdvanced),
            "landings_dropped" => Some(Self::LandingsDropped),
            "queue_alarm" => Some(Self::QueueAlarm),
            _ => None,
        }
    }

    fn is_landing(self) -> bool {
        matches!(
            self,
            Self::Landed | Self::Rejected | Self::Canceled | Self::Noop
        )
    }
}

/// Exact list of kernel event kinds registered under `aigit.agent.events`.
pub const SUBSCRIBED_EVENTS: &[&str] = &[
    SubscribedEvent::ConflictFound.as_str(),
    SubscribedEvent::ConflictCleared.as_str(),
    SubscribedEvent::Landed.as_str(),
    SubscribedEvent::Rejected.as_str(),
    SubscribedEvent::Noop.as_str(),
    SubscribedEvent::Canceled.as_str(),
    SubscribedEvent::Reverted.as_str(),
    SubscribedEvent::Closed.as_str(),
    SubscribedEvent::MainAdvanced.as_str(),
    SubscribedEvent::LandingsDropped.as_str(),
    SubscribedEvent::QueueAlarm.as_str(),
];

/// Total time budget before `wake_all` stops starting new wake attempts (M-14).
const WAKE_BUDGET: Duration = Duration::from_secs(10);

/// Read the events on standard input; the exit code says whether they
/// were taken care of.
pub fn on_event() -> i32 {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return 1;
    }
    let events: Vec<Value> = input
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|e: &Value| {
            e["kind"]
                .as_str()
                .and_then(SubscribedEvent::parse)
                .is_some()
        })
        .collect();
    if events.is_empty() {
        return 0;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let data = Place::locate_repo(&cwd)
        .map(|p| p.data())
        .unwrap_or_else(|| cwd.join("aigit"));

    // Clean up deleted worktrees (and stale temps / legacy holds) in one pass
    // and reuse the live directory list for target resolution.
    let live = state::prune_missing(&data, None);
    let (targets, change_dirs, current_open) = match resolve_targets(&cwd, live, &events) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return 1;
        }
    };
    let live_targets: Vec<String> = targets
        .into_iter()
        .filter(|dir| Path::new(dir).is_dir())
        .collect();
    if live_targets.is_empty() {
        return 0;
    }

    let has_landing = events.iter().any(|ev| {
        ev["kind"]
            .as_str()
            .and_then(SubscribedEvent::parse)
            .is_some_and(SubscribedEvent::is_landing)
    });
    let views = if has_landing {
        match center::command_json(&cwd, &["dirs", "--status"]) {
            Ok(resp) => Some(LandingView::from_dirs_status(&resp).0),
            Err(e) => {
                eprintln!(
                    "aigit-agent: 没能读取各目录现状（{}）：{}",
                    e.code, e.message
                );
                return 1;
            }
        }
    } else {
        None
    };

    let (wake_dirs, saved, failed) = update_targets(
        &data,
        &live_targets,
        &events,
        &change_dirs,
        &current_open,
        views.as_ref(),
    );
    if saved > 0 {
        state::sync_dirs(&data);
    }
    // Wake idle sessions with pending todos after durable state updates are
    // persisted, outside directory locks, with bounded concurrency and budget.
    wake_all(&data, &wake_dirs);
    // Only fail the whole batch (triggering repo-wide backoff) when every
    // target directory failed; isolate single-dir errors (M-14).
    if failed == live_targets.len() { 1 } else { 0 }
}

/// Update each target directory (with bounded parallelism when multiple targets
/// exist), returning `(wake_dirs, saved_count, failed_count)`.
fn update_targets(
    data: &Path,
    targets: &[String],
    events: &[Value],
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
    views: Option<&DirMap<LandingView>>,
) -> (Vec<String>, usize, usize) {
    let saved = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let wake_dirs = Mutex::new(Vec::new());
    for_each_parallel(targets, |dir| {
        match update_one(data, dir, events, change_dirs, current_open, views) {
            Ok((did_save, should_wake)) => {
                if did_save {
                    saved.fetch_add(1, Ordering::Relaxed);
                }
                if should_wake && let Ok(mut list) = wake_dirs.lock() {
                    list.push(dir.clone());
                }
            }
            Err(()) => {
                failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    let wake_dirs = wake_dirs.into_inner().unwrap_or_default();
    (
        wake_dirs,
        saved.load(Ordering::Relaxed),
        failed.load(Ordering::Relaxed),
    )
}

/// Whether any unseen event in `events` that actually targets `dir` may call
/// `state.put(...)` (which resolves word ownership via `session.writers` in
/// `<key>.seen.json`). Checked per-directory so a conflict in one directory
/// never forces loading `.seen.json` for unrelated directories.
fn needs_writers_for_dir(
    state: &DirState,
    dir: &str,
    events: &[Value],
    change_dirs: &HashMap<String, BTreeSet<String>>,
    views: Option<&DirMap<LandingView>>,
) -> bool {
    let idle_rejection = wake::may_wake(state)
        && views
            .and_then(|m| m.get(Path::new(dir)))
            .and_then(outcome::active_rejection)
            .is_some();
    events.iter().any(|ev| {
        let seq = ev["seq"].as_i64().unwrap_or(0);
        if seq > 0 && seq <= state.inbox.event_seq {
            return false;
        }
        let Some(kind) = ev["kind"].as_str().and_then(SubscribedEvent::parse) else {
            return false;
        };
        let change = ev["change"].as_str();
        let data = &ev["data"];
        match kind {
            SubscribedEvent::ConflictFound => {
                data["with"].is_null() && owns(state, dir, change, change_dirs)
            }
            SubscribedEvent::Rejected
            | SubscribedEvent::Canceled
            | SubscribedEvent::Landed
            | SubscribedEvent::Noop => idle_rejection && owns(state, dir, change, change_dirs),
            SubscribedEvent::QueueAlarm => {
                change.is_some()
                    && data["entry"].as_i64().is_some()
                    && owns(state, dir, change, change_dirs)
            }
            SubscribedEvent::LandingsDropped => data["carriers"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| owns(state, dir, c["change"].as_str(), change_dirs)),
            SubscribedEvent::ConflictCleared
            | SubscribedEvent::Reverted
            | SubscribedEvent::Closed
            | SubscribedEvent::MainAdvanced => false,
        }
    })
}

/// Apply `events` to one directory and persist with file-level fsync.
/// Returns `Ok((saved, should_wake))` or `Err(())` after logging the error.
fn update_one(
    data: &Path,
    dir: &str,
    events: &[Value],
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
    views: Option<&DirMap<LandingView>>,
) -> Result<(bool, bool), ()> {
    let mut locked = match state::lock_light(data, dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {dir}: {e}");
            return Err(());
        }
    };
    let all_seen = !events.is_empty()
        && events.iter().all(|ev| {
            let seq = ev["seq"].as_i64().unwrap_or(0);
            seq > 0 && seq <= locked.state.inbox.event_seq
        });
    if all_seen {
        let should_wake = wake::may_wake(&locked.state) && locked.state.inbox.wake_dirty;
        return Ok((false, should_wake));
    }
    if needs_writers_for_dir(&locked.state, dir, events, change_dirs, views)
        && let Err(e) = locked.ensure_seen_loaded()
    {
        eprintln!("aigit-agent: {dir}: {e}");
        return Err(());
    }
    locked.state.inbox.stirred.get_or_insert(now());
    locked.state.inbox.stir_seq = locked.state.inbox.stir_seq.wrapping_add(1);
    apply_events(
        &mut locked.state,
        dir,
        events,
        change_dirs,
        current_open,
        views,
    );
    // Only invoke `wake::wake_dir` when this directory is wake-eligible AND
    // actually holds an unfinished todo (or pending `wake_dirty` handoff),
    // avoiding subprocess + fsync storms across idle 0-todo dirs.
    let has_todo = locked
        .state
        .inbox
        .notes
        .iter()
        .any(|w| w.todo && !w.finished())
        || locked.state.inbox.wake_dirty;
    let should_wake = has_todo && wake::may_wake(&locked.state);
    if let Err(e) = locked.save_file_durable() {
        eprintln!("aigit-agent: {dir}: {e}");
        return Err(());
    }
    Ok((true, should_wake))
}

/// Apply all events in `events` relevant to `dir` in order, skipping any
/// already applied (`seq <= state.event_seq`), then reconcile landing outcomes
/// from the batched kernel [`LandingView`] via `outcome::settle`.
fn apply_events(
    state: &mut DirState,
    dir: &str,
    events: &[Value],
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
    views: Option<&DirMap<LandingView>>,
) {
    let mut max_seq = state.inbox.event_seq;
    let mut settle_landing = false;
    for ev in events {
        let seq = ev["seq"].as_i64().unwrap_or(0);
        if seq > 0 && seq <= state.inbox.event_seq {
            continue;
        }
        if seq > max_seq {
            max_seq = seq;
        }
        if apply_one(state, dir, ev, change_dirs, current_open) {
            settle_landing = true;
        }
    }
    if settle_landing
        && let Some(view) = views.and_then(|m| m.get(Path::new(dir)))
        && let Some(place) = Place::locate_at(Path::new(dir))
    {
        // Only an already-idle, wake-enabled session treats a late landing
        // rejection as its delayed `TurnEnd` boundary (`docs/plus/agent/wake.md`);
        // mid-turn `on-event` never hangs `land-failed` todos.
        let at = if wake::may_wake(state) && Config::load_for(&place).wake {
            SettleAt::Boundary
        } else {
            SettleAt::MidTurn
        };
        outcome::settle(state, &place, view, at);
    }
    state.inbox.event_seq = max_seq;
}

/// Apply one non-landing event; returns `true` when this event is a landing
/// outcome event (`landed`/`rejected`/`canceled`/`noop`) concerning `dir`.
fn apply_one(
    state: &mut DirState,
    dir: &str,
    ev: &Value,
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
) -> bool {
    let Some(kind) = ev["kind"].as_str().and_then(SubscribedEvent::parse) else {
        return false;
    };
    let change = ev["change"].as_str();
    let data = &ev["data"];
    let mine = owns(state, dir, change, change_dirs);
    match kind {
        SubscribedEvent::MainAdvanced => {
            if let Some(to) = data["to"].as_str() {
                state.repo.main = Some(to.to_string());
            }
        }
        SubscribedEvent::Reverted => {
            if let Some(main) = data["main"].as_str() {
                state.repo.main = Some(main.to_string());
            }
        }
        SubscribedEvent::Landed => {
            if let Some(main) = data["main"].as_str() {
                state.repo.main = Some(main.to_string());
            }
            return mine;
        }
        SubscribedEvent::Rejected | SubscribedEvent::Canceled | SubscribedEvent::Noop => {
            return mine;
        }
        SubscribedEvent::ConflictFound => {
            if mine
                && data["with"].is_null()
                && (state.repo.change.is_none() || state.repo.change.as_deref() == change)
            {
                conflict::track_main_paths(state, strings(&data["paths"]));
            }
        }
        SubscribedEvent::ConflictCleared => {
            if mine
                && data["with"].is_null()
                && (state.repo.change.is_none() || state.repo.change.as_deref() == change)
            {
                conflict::track_main_paths(state, Vec::new());
            }
        }
        SubscribedEvent::Closed => {
            let same_change = change.is_some() && state.repo.change.as_deref() == change;
            let dir_clean = mine
                && (state.repo.change.is_none()
                    || current_open.get(dir).is_some_and(Option::is_none));
            if same_change || dir_clean {
                state.close_change();
            }
        }
        SubscribedEvent::LandingsDropped => {
            for carrier in data["carriers"].as_array().into_iter().flatten() {
                let c = carrier["change"].as_str();
                if owns(state, dir, c, change_dirs) {
                    apply_dropped(state, carrier);
                }
            }
        }
        SubscribedEvent::QueueAlarm => {
            if let (Some(c), Some(id)) = (change, data["entry"].as_i64())
                && owns(state, dir, Some(c), change_dirs)
            {
                apply_queue_alarm(state, dir, id, data);
            }
        }
    }
    false
}

fn apply_dropped(state: &mut DirState, carrier: &Value) {
    let (paths, commits) = (strings(&carrier["paths"]), strings(&carrier["landings"]));
    if paths.is_empty() {
        // A note needs files to hang on: none named, nothing to say.
        return;
    }
    let text = texts::dropped(&paths, &commits);
    state.put(Note::new(CORE, DROPPED, false, paths, text), false);
}

fn apply_queue_alarm(state: &mut DirState, dir: &str, entry: i64, data: &Value) {
    let version = data["version"].as_str().unwrap_or("");
    let qstate = data["state"].as_str().unwrap_or("queued");
    let waited = data["waited"].as_i64().unwrap_or(0);
    let ahead = data["ahead"].as_i64().unwrap_or(0);
    let by = data["by"].as_str();
    let message = data["message"].as_str();
    let paths = outcome::version_files(Path::new(dir), version);
    // Non-blocking note: never hung without files so it never interrupts
    // unrelated work, blocks Stop, or wakes an idle session.
    if paths.is_empty() {
        return;
    }
    let text = texts::queue_alarm(entry, waited, qstate, ahead, by, message);
    let note = Note::new(CORE, &outcome::queue_alarm_key(entry), false, paths, text);
    state.put(note, false);
}

fn owns(
    state: &DirState,
    dir: &str,
    change: Option<&str>,
    change_dirs: &HashMap<String, BTreeSet<String>>,
) -> bool {
    let Some(c) = change else {
        return false;
    };
    state.repo.change.as_deref() == Some(c)
        || change_dirs.get(c).is_some_and(|dirs| dirs.contains(dir))
}

fn wake_all(data: &Path, dirs: &[String]) {
    let deadline = (dirs.len() > 1).then(|| Instant::now() + WAKE_BUDGET);
    for_each_parallel_until(dirs, deadline, |dir| {
        if let Err(e) = wake::wake_dir(data, dir) {
            eprintln!("aigit-agent: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribed_events_match_enum_and_exclude_unhandled_kinds() {
        let from_enum: Vec<&str> = SubscribedEvent::ALL.iter().map(|e| e.as_str()).collect();
        assert_eq!(SUBSCRIBED_EVENTS, from_enum.as_slice());
        for &ev in SubscribedEvent::ALL {
            assert_eq!(SubscribedEvent::parse(ev.as_str()), Some(ev));
        }
        for ignored in [
            "opened",
            "version",
            "branch_apart",
            "enqueued",
            "candidate",
            "waiting",
            "dir_connected",
        ] {
            assert!(
                SubscribedEvent::parse(ignored).is_none() && !SUBSCRIBED_EVENTS.contains(&ignored),
                "{ignored} must not be subscribed"
            );
        }
    }
}
