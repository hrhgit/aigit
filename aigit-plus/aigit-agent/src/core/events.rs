//! `on-event`: aigit hands over new events. They update each concerned
//! directory's durable state (`main`, main conflicts, finished landings,
//! dropped-landing notes, queue alarms) and mark it `stirred` so the next
//! hook refreshes catch-up state; `aigit agent status` reads these saved
//! states directly instead of spawning per-directory refreshes. Idle sessions
//! are woken afterward without holding directory state locks across I/O.

use super::conflict;
use super::look::strings;
use super::outcome::{self, EntryOutcome};
use super::run::{Aigit, git, now};
use super::state::{self, DirState};
use super::word::{CORE, Word};
use super::{wake, words};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The key of the note on landings main was put back from.
const DROPPED: &str = "dropped";

/// The kinds of event that may change what an agent is to be told.
const WANTED: &str = "conflict_found conflict_cleared landed rejected noop canceled waiting
    reverted closed main_advanced landings_dropped queue_alarm";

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
                .is_some_and(|k| WANTED.split_whitespace().any(|w| w == k))
        })
        .collect();
    if events.is_empty() {
        return 0;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let data = std::env::var_os("AIGIT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("aigit"));

    // Clean up deleted worktrees before marking so removed dirs never get stamped
    // `stirred` or emit permanent phantom `waiting` alarms.
    prune_missing(&data);

    let (targets, change_dirs, current_open) = resolve_targets(&data, &cwd, &events);
    let mut wake_dirs = Vec::new();
    for dir in targets {
        if !Path::new(&dir).is_dir() {
            continue;
        }
        let Ok(mut locked) = state::lock(&data, &dir) else {
            return 1;
        };
        locked.state.inbox.stirred.get_or_insert(now());
        locked.state.inbox.stir_seq = locked.state.inbox.stir_seq.wrapping_add(1);
        apply_events(
            &mut locked.state,
            &dir,
            &events,
            &change_dirs,
            &current_open,
        );
        if wake::may_wake(&locked.state) {
            wake_dirs.push(dir);
        }
        if locked.save(true).is_err() {
            return 1;
        }
    }
    // Wake idle sessions after all durable state updates are persisted,
    // outside directory locks and in parallel so slow hosts cannot starve other dirs
    // or breach `aigit.eventTimeout`.
    wake_all(&data, &wake_dirs);
    0
}

/// Apply all events in `events` relevant to `dir` in order, skipping any
/// already applied (`seq <= state.event_seq`).
fn apply_events(
    state: &mut DirState,
    dir: &str,
    events: &[Value],
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
) {
    let mut max_seq = state.inbox.event_seq;
    for ev in events {
        let seq = ev["seq"].as_i64().unwrap_or(0);
        if seq > 0 && seq <= state.inbox.event_seq {
            continue;
        }
        if seq > max_seq {
            max_seq = seq;
        }
        apply_one(state, dir, ev, change_dirs, current_open);
    }
    state.inbox.event_seq = max_seq;
}

fn apply_one(
    state: &mut DirState,
    dir: &str,
    ev: &Value,
    change_dirs: &HashMap<String, BTreeSet<String>>,
    current_open: &HashMap<String, Option<String>>,
) {
    let kind = ev["kind"].as_str().unwrap_or("");
    let change = ev["change"].as_str();
    let data = &ev["data"];
    let entry = data["entry"].as_i64();
    let mine = owns(state, dir, change, entry, change_dirs);
    match kind {
        "main_advanced" => {
            if let Some(to) = data["to"].as_str() {
                state.repo.main = Some(to.to_string());
            }
        }
        "reverted" => {
            if let Some(main) = data["main"].as_str() {
                state.repo.main = Some(main.to_string());
            }
        }
        "landed" => {
            if let Some(main) = data["main"].as_str() {
                state.repo.main = Some(main.to_string());
            }
            if mine {
                outcome::apply_entry_outcome(
                    state,
                    entry,
                    EntryOutcome::Landed {
                        version: data["version"].as_str(),
                    },
                    |_| Vec::new(),
                    false,
                );
            }
        }
        "noop" if mine => {
            outcome::apply_entry_outcome(
                state,
                entry,
                EntryOutcome::Noop {
                    version: data["version"].as_str(),
                },
                |_| Vec::new(),
                false,
            );
        }
        "rejected" | "canceled" if mine => {
            let version = data["version"].as_str();
            let reason_code = data["reason"].as_str().unwrap_or("");
            let why_text = outcome::why(data);
            let entry_main = data["detail"]["main"].as_str();
            let res = if kind == "rejected" {
                EntryOutcome::Rejected {
                    version,
                    reason_code,
                    why_text: &why_text,
                    main_commit: entry_main,
                }
            } else {
                EntryOutcome::Canceled {
                    version,
                    reason_code,
                    why_text: &why_text,
                }
            };
            outcome::apply_entry_outcome(
                state,
                entry,
                res,
                |ver| version_files(Path::new(dir), ver),
                false,
            );
        }
        "conflict_found" if mine && data["with"].is_null() => {
            if state.repo.change.is_none() || state.repo.change.as_deref() == change {
                conflict::track_main_paths(state, strings(&data["paths"]));
            }
        }
        "conflict_cleared" if mine && data["with"].is_null() => {
            if state.repo.change.is_none() || state.repo.change.as_deref() == change {
                conflict::track_main_paths(state, Vec::new());
            }
        }
        "closed" => {
            let same_change = change.is_some() && state.repo.change.as_deref() == change;
            let dir_clean = mine
                && (state.repo.change.is_none()
                    || current_open.get(dir).is_some_and(Option::is_none));
            if same_change || dir_clean {
                state.close_change();
            }
        }
        "landings_dropped" => {
            for carrier in data["carriers"].as_array().into_iter().flatten() {
                let c = carrier["change"].as_str();
                if owns(state, dir, c, None, change_dirs) {
                    apply_dropped(state, carrier);
                }
            }
        }
        "queue_alarm" => {
            if let (Some(c), Some(id)) = (change, entry)
                && owns(state, dir, Some(c), Some(id), change_dirs)
            {
                apply_queue_alarm(state, dir, c, id, data);
            }
        }
        _ => {}
    }
}

fn apply_dropped(state: &mut DirState, carrier: &Value) {
    let (paths, commits) = (strings(&carrier["paths"]), strings(&carrier["landings"]));
    if paths.is_empty() {
        // A note needs files to hang on: none named, nothing to say.
        return;
    }
    let text = words::dropped(&paths, &commits);
    state.put(Word::new(CORE, DROPPED, false, paths, text), false);
}

fn apply_queue_alarm(state: &mut DirState, dir: &str, _change: &str, entry: i64, data: &Value) {
    let version = data["version"].as_str().unwrap_or("");
    let qstate = data["state"].as_str().unwrap_or("queued");
    let waited = data["waited"].as_i64().unwrap_or(0);
    let ahead = data["ahead"].as_i64().unwrap_or(0);
    let by = data["by"].as_str();
    let message = data["message"].as_str();
    let paths = state
        .landing
        .requests
        .iter()
        .find(|r| r.entry == entry && !r.files.is_empty())
        .map(|r| r.files.clone())
        .unwrap_or_else(|| version_files(Path::new(dir), version));
    // Non-blocking note: never hung without files so it never interrupts
    // unrelated work, blocks Stop, or wakes an idle session (M-20).
    if paths.is_empty() {
        return;
    }
    let text = words::queue_alarm(entry, waited, qstate, ahead, by, message);
    let word = Word::new(CORE, &outcome::queue_alarm_key(entry), false, paths, text);
    state.put(word, false);
}

/// Files changed by a version commit (relative to its sole parent, its base).
fn version_files(dir: &Path, version: &str) -> Vec<String> {
    if version.is_empty() {
        return Vec::new();
    }
    let parent = format!("{version}^");
    let out = git(
        dir,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &parent,
            version,
            "--",
        ],
    )
    .unwrap_or_default();
    let mut files: Vec<String> = out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    files.sort();
    files.dedup();
    files
}

fn owns(
    state: &DirState,
    dir: &str,
    change: Option<&str>,
    entry: Option<i64>,
    change_dirs: &HashMap<String, BTreeSet<String>>,
) -> bool {
    if let Some(c) = change {
        if state.repo.change.as_deref() == Some(c) {
            return true;
        }
        if change_dirs.get(c).is_some_and(|dirs| dirs.contains(dir)) {
            return true;
        }
    }
    entry.is_some_and(|id| state.landing.requests.iter().any(|r| r.entry == id))
}

fn wake_all(data: &Path, dirs: &[String]) {
    match dirs {
        [] => {}
        [one] => {
            if let Err(e) = wake::ring_dir(data, one) {
                eprintln!("aigit-agent: {e}");
            }
        }
        many => {
            std::thread::scope(|scope| {
                for dir in many {
                    scope.spawn(move || {
                        if let Err(e) = wake::ring_dir(data, dir) {
                            eprintln!("aigit-agent: {e}");
                        }
                    });
                }
            });
        }
    }
}

/// Remove stale state files for deleted worktrees that have no pending todos
/// or active alarms; clear any stale `stirred` flag on deleted dirs that still
/// hold unresolved work so they never trigger phantom `waiting` alarms.
fn prune_missing(data: &Path) {
    let home = state::home(data);
    state::prune_stale_temps(&home, state::STALE_TMP_AGE);
    state::prune_stale_temps(&home.join("dirs"), state::STALE_TMP_AGE);
    state::prune_stale_temps(&home.join("reads"), state::STALE_TMP_AGE);
    for s in state::all(data) {
        if Path::new(&s.dir).is_dir() {
            continue;
        }
        let Ok(mut locked) = state::lock(data, &s.dir) else {
            continue;
        };
        if Path::new(&locked.state.dir).is_dir() {
            continue;
        }
        let has_unfinished = locked.state.inbox.words.iter().any(|w| w.todo && !w.done())
            || !locked.state.inbox.alarms.is_empty();
        if !has_unfinished {
            let _ = locked.remove(data);
        } else if locked.state.inbox.stirred.take().is_some() {
            let _ = locked.save(true);
        }
    }
}

/// Resolve which existing directories the batch concerns, map each referenced
/// change id to its known work directory(s), and record each directory's
/// currently open change when `aigit dirs` was queried.
#[allow(clippy::type_complexity)]
fn resolve_targets(
    data: &Path,
    cwd: &Path,
    events: &[Value],
) -> (
    Vec<String>,
    HashMap<String, BTreeSet<String>>,
    HashMap<String, Option<String>>,
) {
    let known: Vec<DirState> = state::all(data)
        .into_iter()
        .filter(|s| Path::new(&s.dir).is_dir())
        .collect();
    let known_dirs: BTreeSet<&str> = known.iter().map(|s| s.dir.as_str()).collect();
    let known_real: HashMap<PathBuf, String> = known
        .iter()
        .filter_map(|s| Some((Path::new(&s.dir).canonicalize().ok()?, s.dir.clone())))
        .collect();
    let mut change_dirs: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut entry_dirs: HashMap<i64, BTreeSet<String>> = HashMap::new();
    let mut current_open: HashMap<String, Option<String>> = HashMap::new();
    for s in &known {
        if let Some(c) = &s.repo.change {
            change_dirs
                .entry(c.clone())
                .or_default()
                .insert(s.dir.clone());
        }
        for req in &s.landing.requests {
            entry_dirs
                .entry(req.entry)
                .or_default()
                .insert(s.dir.clone());
        }
    }

    let mut changes = BTreeSet::new();
    let mut entries = BTreeSet::new();
    let mut everyone = false;
    for ev in events {
        let kind = ev["kind"].as_str().unwrap_or("");
        if matches!(kind, "main_advanced" | "reverted") {
            everyone = true;
        }
        if let Some(c) = ev["change"].as_str() {
            changes.insert(c.to_string());
        }
        if let Some(id) = ev["data"]["entry"].as_i64() {
            entries.insert(id);
        }
        if kind == "landings_dropped" {
            for carrier in ev["data"]["carriers"].as_array().into_iter().flatten() {
                if let Some(c) = carrier["change"].as_str() {
                    changes.insert(c.to_string());
                }
            }
        }
    }

    // Any change no state file has seen yet: ask aigit once for open dirs, then
    // batch-resolve any already-closed changes via `latest` (with `show` fallback).
    if changes.iter().any(|c| !change_dirs.contains_key(c)) {
        let aigit = Aigit::new(cwd);
        if let Ok(out) = aigit.json(&["dirs"]) {
            for d in out["dirs"].as_array().into_iter().flatten() {
                let Some(dir) = d["dir"].as_str() else {
                    continue;
                };
                let Some(target_dir) = match_known_dir(dir, &known_dirs, &known_real) else {
                    continue;
                };
                let open_change = d["change"].as_str().map(str::to_string);
                if let Some(c) = open_change.as_deref()
                    && changes.contains(c)
                {
                    change_dirs
                        .entry(c.to_string())
                        .or_default()
                        .insert(target_dir.clone());
                }
                current_open.insert(target_dir, open_change);
            }
        }
        let missing: Vec<&str> = changes
            .iter()
            .filter(|c| !change_dirs.contains_key(*c))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            resolve_closed_changes(&aigit, &missing, &known_dirs, &known_real, &mut change_dirs);
        }
    }

    let targets: BTreeSet<String> = if everyone {
        known.into_iter().map(|s| s.dir).collect()
    } else {
        let mut out = BTreeSet::new();
        for c in &changes {
            if let Some(ds) = change_dirs.get(c) {
                out.extend(ds.iter().cloned());
            }
        }
        for id in &entries {
            if let Some(ds) = entry_dirs.get(id) {
                out.extend(ds.iter().cloned());
            }
        }
        out
    };
    (targets.into_iter().collect(), change_dirs, current_open)
}

fn match_known_dir(
    dir: &str,
    known_dirs: &BTreeSet<&str>,
    known_real: &HashMap<PathBuf, String>,
) -> Option<String> {
    if known_dirs.contains(dir) {
        Some(dir.to_string())
    } else {
        Path::new(dir)
            .canonicalize()
            .ok()
            .and_then(|real| known_real.get(&real).cloned())
    }
}

fn origin_path(dir_val: &Value) -> Option<&str> {
    dir_val["path"]
        .as_str()
        .or_else(|| dir_val["dir"].as_str())
        .or_else(|| dir_val.as_str())
}

fn resolve_closed_changes(
    aigit: &Aigit,
    missing: &[&str],
    known_dirs: &BTreeSet<&str>,
    known_real: &HashMap<PathBuf, String>,
    change_dirs: &mut HashMap<String, BTreeSet<String>>,
) {
    match aigit.request(&json!({"op": "latest", "ids": missing})) {
        Ok(out) => {
            for item in out["changes"].as_array().into_iter().flatten() {
                if item["ok"] != true {
                    continue;
                }
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                if let Some(path) = origin_path(&item["dir"])
                    && let Some(target_dir) = match_known_dir(path, known_dirs, known_real)
                {
                    change_dirs
                        .entry(id.to_string())
                        .or_default()
                        .insert(target_dir);
                }
            }
        }
        Err(e) if e.starts_with("usage:") => {
            for id in missing {
                if let Ok(out) = aigit.json(&["show", id])
                    && let Some(path) = origin_path(&out["dir"])
                    && let Some(target_dir) = match_known_dir(path, known_dirs, known_real)
                {
                    change_dirs
                        .entry((*id).to_string())
                        .or_default()
                        .insert(target_dir);
                }
            }
        }
        Err(_) => {}
    }
}
