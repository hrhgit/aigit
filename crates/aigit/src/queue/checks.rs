//! `runner.lock` protects selection. Each selected entry has its own lock
//! through the fresh queue read, external check and verdict submission.
//!
//! Keep `runner.lock` in the callback's `AIGIT_LOCKS` as a marker so a
//! waiting `land`/`revert`/`queue wait` still fails fast with `nested`.
use crate::center::Center;
use crate::plugin::{exec, pre_land};
use crate::workdir;
use aigit_core::error::Result;
use aigit_core::platform::{LockGuard, lock_at, now};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Lock of the check-dispatch phase of `queue run` inside `<data-dir>`.
pub(crate) const RUNNER_LOCK: &str = "runner.lock";

/// Default `aigit.reaskAfter` seconds (10 minutes; 0 disables re-asking).
const DEFAULT_REASK_SECS: u64 = 600;

/// Re-asked `(entry, candidate, check)` triples of this run.
pub(super) type Reasked = HashSet<(i64, String, String)>;

/// Next check to invoke for an active queue entry (`pre-land` check `by`).
struct AskWork<'a> {
    id: i64,
    entry: &'a Value,
    by: &'a str,
    is_reask: bool,
}

pub(super) fn try_runner_lock(data_dir: &Path) -> Result<Option<LockGuard>> {
    LockGuard::try_take(&data_dir.join(RUNNER_LOCK))
}

struct SelectionTurn(File);

impl Drop for SelectionTurn {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

// Serialize only opening, probing and removing entry files. A second selector
// must get its turn even when both runners saw exactly the same queue. Keep
// runner.lock nonblocking for inherited contexts and external lock holders.
fn selection_turn(data_dir: &Path) -> Result<SelectionTurn> {
    let turn = lock_at(&data_dir.join("runner-selection.lock"))?;
    turn.lock()?;
    Ok(SelectionTurn(turn))
}

fn entry_lock(data_dir: &Path, id: i64) -> PathBuf {
    data_dir.join("runner-locks").join(format!("{id}.lock"))
}

// Under the selection turn no other selector can open the old inode between
// unlock and unlink. Normal completion removes its own file in the same way.
// Returns `true` when at least one entry lock is currently held by another
// runner, and fast-returns `Ok(false)` without creating `runner-locks/` when
// absent.
fn sweep_entries(data_dir: &Path) -> Result<bool> {
    let dir = data_dir.join("runner-locks");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let mut any_busy = false;
    for file in entries {
        let path = file?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".lock"))
            .is_some_and(|id| id.parse::<i64>().is_ok())
        {
            if let Some(lock) = LockGuard::try_take_private(&path)? {
                drop(lock);
                let _ = fs::remove_file(path);
            } else {
                any_busy = true;
            }
        }
    }
    Ok(any_busy)
}

/// Whether any active (`queued`/`waiting`) queue entry currently has an empty
/// or null `candidate` (candidate build in flight under `queue.lock`).
fn has_in_flight_candidate(q: &Value) -> bool {
    q["entries"].as_array().into_iter().flatten().any(|entry| {
        entry["state"].as_str().is_some_and(workdir::is_in_line)
            && entry["candidate"].as_str().is_none_or(str::is_empty)
    })
}

fn askable<'a>(
    entries: &'a [Value],
    reask_after: i64,
    ts: i64,
    reasked: &Reasked,
) -> impl Iterator<Item = AskWork<'a>> {
    entries.iter().filter_map(move |entry| {
        let id = entry["entry"].as_i64()?;
        let cand = entry["candidate"].as_str().filter(|c| !c.is_empty())?;
        // Only the first check without a pass can be asked on this entry.
        let check = entry["checks"]
            .as_array()?
            .iter()
            .find(|c| c["by"].is_string() && c["decision"] != "pass")?;
        let by = check["by"].as_str()?;
        let is_reask = match check["decision"].as_str() {
            None => false,
            Some("pending")
                if reask_after > 0
                    && ts - check["time"].as_i64()? >= reask_after
                    && !reasked.contains(&(id, cand.to_string(), by.to_string())) =>
            {
                true
            }
            _ => return None,
        };
        Some(AskWork {
            id,
            entry,
            by,
            is_reask,
        })
    })
}

fn work<'a>(center: &Center, q: &'a Value, reasked: &Reasked) -> impl Iterator<Item = AskWork<'a>> {
    let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let reask_after = if entries.is_empty() {
        0
    } else {
        center
            .git
            .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
            .as_secs() as i64
    };
    askable(entries, reask_after, now(), reasked)
}

/// Whether the queue currently has askable or due-reask work (used by
/// `mirror::align`).
pub(crate) fn has_work(center: &Center) -> Result<bool> {
    let empty = Reasked::new();
    has_work_with(center, &empty)
}

pub(super) fn has_work_with(center: &Center, reasked: &Reasked) -> Result<bool> {
    let info = center.main_info(true)?;
    if info.wanted == 0 {
        return Ok(false);
    }
    has_work_when_wanted(center, reasked)
}

pub(super) fn has_work_when_wanted(center: &Center, reasked: &Reasked) -> Result<bool> {
    let q = center.ask(json!({"op": "queue", "all": false}))?;
    let mut items = work(center, &q, reasked).peekable();
    if items.peek().is_none() {
        return Ok(false);
    }
    let _turn = selection_turn(&center.dir)?;
    let Some(_runner) = try_runner_lock(&center.dir)? else {
        return Ok(false);
    };
    for item in items {
        let path = entry_lock(&center.dir, item.id);
        if !path.try_exists()? || LockGuard::try_take_private(&path)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Read the queue afresh, then close changes a landing just detached.
/// Reading it can land entries that need no `pre-land` check, and an entry
/// asked before may have landed by any verdict, so every entry `queue run`
/// handles is followed by this before the next check, `spread` or
/// `followCommand` sees the directories.
fn read_queue(center: &Center, id: Option<i64>) -> Result<Value> {
    center.done();
    let req = match id {
        Some(id) => json!({"op": "queue", "entry": id}),
        None => json!({"op": "queue", "all": false}),
    };
    let q = center.ask(req)?;
    workdir::close_gone(center);
    Ok(q)
}

#[derive(Default)]
pub(super) struct Batch {
    pub asked: u64,
    pub busy: bool,
}

#[cfg(not(test))]
pub(super) fn dispatch(center: &Center, reasked: &mut Reasked) -> Result<Batch> {
    dispatch_inner(center, reasked)
}

#[cfg(test)]
pub(super) fn dispatch_with_hook(
    center: &Center,
    reasked: &mut Reasked,
    on_empty_locked: &mut dyn FnMut(),
) -> Result<Batch> {
    dispatch_inner(center, reasked, on_empty_locked)
}

fn dispatch_inner(
    center: &Center,
    reasked: &mut Reasked,
    #[cfg(test)] on_empty_locked: &mut dyn FnMut(),
) -> Result<Batch> {
    let mut batch = Batch::default();
    exec::sweep_dead(&center.dir, pre_land::POINT);
    let mut q = if center.main_info(true)?.wanted > 0 {
        read_queue(center, None)?
    } else {
        Value::Null
    };
    let mut first = true;
    loop {
        let mut items = work(center, &q, reasked).peekable();
        if items.peek().is_none() {
            let _turn = selection_turn(&center.dir)?;
            match try_runner_lock(&center.dir)? {
                Some(lock) => {
                    if sweep_entries(&center.dir)? || has_in_flight_candidate(&q) {
                        batch.busy = true;
                    }
                    #[cfg(test)]
                    on_empty_locked();
                    drop(lock);
                }
                None => batch.busy = true,
            }
            break;
        }
        let turn = selection_turn(&center.dir)?;
        let Some(runner) = try_runner_lock(&center.dir)? else {
            batch.busy = true;
            break;
        };
        if first {
            first = false;
            // Old hook-<entry> files belonged to the exclusive runner.
            exec::sweep(&center.dir, "hook-", Duration::ZERO);
            let _ = sweep_entries(&center.dir)?;
        }
        fs::create_dir_all(center.dir.join("runner-locks"))?;
        let mut selected = None;
        for item in items {
            let path = entry_lock(&center.dir, item.id);
            if let Some(lock) = LockGuard::try_take_private(&path)? {
                selected = Some((item.id, path, lock));
                break;
            }
            batch.busy = true;
        }
        let Some((id, path, lock)) = selected else {
            break;
        };
        let lock_env = runner.child_env();
        drop(runner);
        drop(turn);

        let answer = ask_current(center, id, reasked, lock_env.as_deref());
        {
            let _turn = selection_turn(&center.dir)?;
            drop(lock);
            let _ = fs::remove_file(path);
        }
        match answer {
            Ok(true) => batch.asked += 1,
            Ok(false) => {}
            Err(error) => {
                if std::env::var_os("AIGIT_NO_RUNNER").is_none() && has_work_with(center, reasked)?
                {
                    super::kick::spawn_runner(&center.git.common, &center.dir, true);
                }
                return Err(error);
            }
        }
        // Re-read after releasing the entry, including after cancellation.
        q = read_queue(center, None)?;
    }
    Ok(batch)
}

fn ask_current(
    center: &Center,
    id: i64,
    reasked: &mut Reasked,
    lock_env: Option<&str>,
) -> Result<bool> {
    // A previous owner may have answered between our scan and try-lock.
    let fresh = read_queue(center, Some(id))?;
    let Some(item) = work(center, &fresh, reasked).next() else {
        return Ok(false);
    };
    if !item.entry["state"]
        .as_str()
        .is_some_and(workdir::is_in_line)
    {
        return Ok(false);
    }
    if item.is_reask {
        let cand = item.entry["candidate"].as_str().unwrap_or_default();
        reasked.insert((id, cand.to_string(), item.by.to_string()));
    }
    // A runner launched to follow may have found a new check on entry.
    // It can no longer guarantee to start the walk before that check returns.
    super::wake::retire(center);
    pre_land::ask_and_submit(center, item.entry, item.by, lock_env)
}

#[cfg(test)]
mod tests {
    use super::{
        Reasked, askable, entry_lock, has_in_flight_candidate, sweep_entries, try_runner_lock,
    };
    use aigit_core::platform::LockGuard;
    use serde_json::json;

    #[test]
    fn find_next_work_respects_order_pending_reask_and_reasked_set() {
        let entries = vec![
            json!({
                "entry": 1,
                "candidate": "",
                "checks": [{"by": "c0", "decision": null}],
            }),
            json!({
                "entry": 2,
                "candidate": "cand2",
                "checks": [
                    {"by": "c1", "decision": "pass"},
                    {"by": "c2", "decision": "pending", "time": 100},
                    {"by": "c3", "decision": null},
                ],
            }),
            json!({
                "entry": 3,
                "candidate": "cand3",
                "checks": [
                    {"by": "c1", "decision": "fail"},
                    {"by": "c2", "decision": null},
                ],
            }),
            json!({
                "entry": 4,
                "candidate": "cand4",
                "checks": [
                    {"by": "c1", "decision": "pass"},
                    {"by": "c2", "decision": null},
                ],
            }),
        ];
        let mut reasked = Reasked::new();

        // Entry 2's c2 is pending and not due yet (blocks c3), entry 3 failed (blocks c2),
        // so entry 4's unasked c2 is picked.
        let picked = askable(&entries, 600, 500, &reasked).next().unwrap();
        assert_eq!(picked.entry["entry"], 4);
        assert_eq!(picked.by, "c2");
        assert!(!picked.is_reask);

        // Once ts - 100 >= 600, entry 2's pending c2 becomes due for re-ask.
        let due = askable(&entries, 600, 700, &reasked).next().unwrap();
        assert_eq!(due.entry["entry"], 2);
        assert_eq!(due.by, "c2");
        assert!(due.is_reask);

        // Disabled reask (0) skips pending c2 and picks entry 4's c2 instead.
        let no_reask = askable(&entries, 0, 700, &reasked).next().unwrap();
        assert_eq!(no_reask.entry["entry"], 4);
        assert!(!no_reask.is_reask);

        // Once re-asked in this run, entry 2's c2 is not re-asked again.
        reasked.insert((2, "cand2".into(), "c2".into()));
        let after = askable(&entries, 600, 700, &reasked).next().unwrap();
        assert_eq!(after.entry["entry"], 4);
        assert!(!after.is_reask);
    }

    #[test]
    fn try_runner_lock_returns_none_while_held_and_reacquires_after_drop() {
        let dir =
            std::env::temp_dir().join(format!("aigit-test-runner-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = try_runner_lock(&dir).unwrap();
        assert!(first.is_some());
        assert!(try_runner_lock(&dir).unwrap().is_none());
        drop(first);
        assert!(try_runner_lock(&dir).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_entries_fast_returns_when_missing_and_detects_held_entry_locks() {
        let dir =
            std::env::temp_dir().join(format!("aigit-test-runner-entries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(!sweep_entries(&dir).unwrap());
        assert!(!dir.join("runner-locks").exists());

        std::fs::create_dir_all(dir.join("runner-locks")).unwrap();
        let idle = entry_lock(&dir, 1);
        std::fs::write(&idle, "").unwrap();
        let held_path = entry_lock(&dir, 2);
        let held = LockGuard::try_take_private(&held_path).unwrap().unwrap();

        assert!(sweep_entries(&dir).unwrap());
        assert!(!idle.exists(), "stale idle lock must be cleaned");
        assert!(held_path.exists(), "held entry lock must stay");

        drop(held);
        assert!(!sweep_entries(&dir).unwrap());
        assert!(!held_path.exists(), "released entry lock must be cleaned");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_in_flight_candidate_detects_empty_or_null_active_candidates() {
        assert!(!has_in_flight_candidate(&serde_json::Value::Null));
        assert!(!has_in_flight_candidate(&json!({
            "entries": [
                {"entry": 1, "state": "queued", "candidate": "abc"},
                {"entry": 2, "state": "landed", "candidate": null},
                {"entry": 3, "state": "rejected", "candidate": ""},
            ]
        })));
        assert!(has_in_flight_candidate(&json!({
            "entries": [{"entry": 4, "state": "queued", "candidate": null}]
        })));
        assert!(has_in_flight_candidate(&json!({
            "entries": [{"entry": 5, "state": "waiting", "candidate": ""}]
        })));
    }
}
