//! `on-event`: aigit hands over new events. They only say "worth a look":
//! the directories they concern are marked (`stirred`), and the next hook
//! there (or `aigit agent status`) asks aigit how things are now. Marking
//! is written to the disk before the batch is acknowledged.

use super::look::strings;
use super::run::{Aigit, now};
use super::word::{CORE, Word};
use super::{state, wake, words};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The key of the note on landings main was put back from.
const DROPPED: &str = "dropped";

/// The kinds of event that may change what an agent is to be told.
const WANTED: &str = "conflict_found conflict_cleared landed rejected noop canceled waiting
    reverted closed main_advanced landings_dropped";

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
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("aigit"));
    let everyone = events.iter().any(|e| e["kind"] == "main_advanced");
    let changes: BTreeSet<String> = events
        .iter()
        .filter_map(|e| e["change"].as_str().map(str::to_string))
        .collect();
    let dirs = concerned(&data, &cwd, everyone, &changes);
    for dir in dirs {
        let Ok(mut locked) = state::lock(&data, &dir) else {
            return 1;
        };
        locked.state.stirred.get_or_insert(now());
        wake::ring_locked(&data, &mut locked.state);
        if locked.save(true).is_err() {
            return 1;
        }
    }
    let dropped = events.iter().filter(|e| e["kind"] == "landings_dropped");
    let carriers = dropped.flat_map(|e| e["data"]["carriers"].as_array().into_iter().flatten());
    for carrier in carriers {
        if tell_dropped(&data, &cwd, carrier).is_err() {
            return 1;
        }
    }
    0
}

/// Main was put back with git and the directory of a change took in what
/// was dropped: a note hung on the files dropped, on what it carries and
/// what to do if it does not want it.
fn tell_dropped(data: &Path, cwd: &Path, carrier: &Value) -> Result<(), String> {
    let Some(change) = carrier["change"].as_str() else {
        return Ok(());
    };
    let (paths, commits) = (strings(&carrier["paths"]), strings(&carrier["landings"]));
    let one = BTreeSet::from([change.to_string()]);
    for dir in concerned(data, cwd, false, &one) {
        let mut locked = state::lock(data, &dir)?;
        if paths.is_empty() {
            // A note needs files to hang on: none named, nothing to say.
            continue;
        }
        let text = words::dropped(&paths, &commits);
        locked
            .state
            .put(Word::new(CORE, DROPPED, false, paths.clone(), text), false);
        locked.save(true)?;
    }
    Ok(())
}

/// Directories with an agent's state that the events concern.
fn concerned(data: &Path, cwd: &Path, everyone: bool, changes: &BTreeSet<String>) -> Vec<String> {
    let known = state::all(data);
    if everyone {
        return known.into_iter().map(|s| s.dir).collect();
    }
    let mut dirs: BTreeSet<String> = known
        .iter()
        .filter(|s| s.change.as_ref().is_some_and(|c| changes.contains(c)))
        .map(|s| s.dir.clone())
        .collect();
    // A change the state has not seen yet: ask aigit which directory it is in.
    let seen: BTreeSet<&String> = known.iter().filter_map(|s| s.change.as_ref()).collect();
    if changes.iter().any(|c| !seen.contains(c))
        && let Ok(out) = Aigit::new(cwd).json(&["dirs"])
    {
        for d in out["dirs"].as_array().into_iter().flatten() {
            let (Some(dir), Some(change)) = (d["dir"].as_str(), d["change"].as_str()) else {
                continue;
            };
            if changes.contains(change) && known.iter().any(|s| s.dir == dir) {
                dirs.insert(dir.to_string());
            }
        }
    }
    dirs.into_iter().collect()
}
