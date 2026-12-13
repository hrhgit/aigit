//! The check-dispatch phase of `aigit queue run`: the only part that holds
//! `runner.lock`.
//!
//! While asking `pre-land` checks and writing back their verdicts, the lock
//! is exported in `AIGIT_LOCKS`, so a check program that runs a waiting
//! `land`/`revert`/`queue wait` fails fast with `nested`. Aligning the branch
//! `main`, spreading main to the directories, `followCommand` and git
//! maintenance all run after the lock is released, so a new check never waits
//! for them (docs/core/main-branch.md "锁顺序").
use crate::center::Center;
use crate::plugin::{exec, pre_land};
use crate::workdir;
use aigit_core::error::Result;
use aigit_core::platform::{LockGuard, now};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

/// Lock of the check-dispatch phase of `queue run` inside `<data-dir>`.
pub(crate) const RUNNER_LOCK: &str = "runner.lock";

/// Default `aigit.reaskAfter` seconds (10 minutes; 0 disables re-asking).
const DEFAULT_REASK_SECS: u64 = 600;

/// Re-asked `(entry, candidate, check)` triples of this run.
pub(super) type Reasked = HashSet<(i64, String, String)>;

/// Next check to invoke for an active queue entry (`pre-land` check `by`).
struct AskWork {
    entry: Value,
    by: String,
    is_reask: bool,
}

fn try_runner_lock(data_dir: &Path) -> Result<Option<LockGuard>> {
    LockGuard::try_take(&data_dir.join(RUNNER_LOCK))
}

fn find_next_work(
    entries: &[Value],
    reask_after: i64,
    ts: i64,
    reasked: &Reasked,
) -> Option<AskWork> {
    for entry in entries {
        let Some(cand) = entry["candidate"].as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        let entry_id = entry["entry"].as_i64().unwrap_or(0);
        let checks = entry["checks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        for c in checks {
            let Some(by) = c["by"].as_str() else {
                continue;
            };
            match c["decision"].as_str() {
                Some("pass") => continue,
                None => {
                    return Some(AskWork {
                        entry: entry.clone(),
                        by: by.to_string(),
                        is_reask: false,
                    });
                }
                Some("pending") => {
                    let key = (entry_id, cand.to_string(), by.to_string());
                    let due = reask_after > 0
                        && !reasked.contains(&key)
                        && c["time"].as_i64().is_some_and(|t| ts - t >= reask_after);
                    if due {
                        return Some(AskWork {
                            entry: entry.clone(),
                            by: by.to_string(),
                            is_reask: true,
                        });
                    }
                    // Stop asking later checks on this entry while this one is pending.
                    break;
                }
                _ => break,
            }
        }
    }
    None
}

fn next_ask_work(center: &Center, q: &Value, reasked: &Reasked) -> Option<AskWork> {
    let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.is_empty() {
        return None;
    }
    let reask_after = center
        .git
        .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
        .as_secs() as i64;
    find_next_work(entries, reask_after, now(), reasked)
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
    Ok(next_ask_work(center, &q, reasked).is_some())
}

/// Read the queue afresh, then close changes a landing just detached.
/// Reading it can land entries that need no `pre-land` check, and an entry
/// asked before may have landed by any verdict, so every entry `queue run`
/// handles is followed by this before the next check, `spread` or
/// `followCommand` sees the directories.
fn read_queue(center: &Center) -> Result<Value> {
    center.done();
    let q = center.ask(json!({"op": "queue", "all": false}))?;
    workdir::close_gone(center);
    Ok(q)
}

/// Take `runner.lock` without waiting and ask checks until none is left to
/// ask. `None`: another process holds the lock; it looks again after letting
/// go, so nothing is lost. `Some(n)`: `n` checks were asked and answered.
pub(super) fn dispatch(center: &Center, reasked: &mut Reasked) -> Result<Option<u64>> {
    let Some(_lock) = try_runner_lock(&center.dir)? else {
        return Ok(None);
    };
    // Only this phase runs `pre-land` programs, so their scratch files left by
    // a dead runner are nobody's while the lock is held.
    exec::sweep(&center.dir, "hook-", Duration::ZERO);
    if center.main_info(true)?.wanted == 0 {
        return Ok(Some(0));
    }
    let mut asked = 0u64;
    loop {
        let q = read_queue(center)?;
        let Some(AskWork {
            entry,
            by,
            is_reask,
        }) = next_ask_work(center, &q, reasked)
        else {
            break;
        };
        if is_reask {
            let id = entry["entry"].as_i64().unwrap_or(0);
            let cand = entry["candidate"].as_str().unwrap_or("").to_string();
            reasked.insert((id, cand, by.clone()));
        }
        // Whatever the outcome, the next `read_queue` closes what this
        // entry detached before anything else runs.
        if pre_land::ask_and_submit(center, &entry, &by)? {
            asked += 1;
        }
    }
    Ok(Some(asked))
}

#[cfg(test)]
mod tests {
    use super::{Reasked, find_next_work, try_runner_lock};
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
        let picked = find_next_work(&entries, 600, 500, &reasked).unwrap();
        assert_eq!(picked.entry["entry"], 4);
        assert_eq!(picked.by, "c2");
        assert!(!picked.is_reask);

        // Once ts - 100 >= 600, entry 2's pending c2 becomes due for re-ask.
        let due = find_next_work(&entries, 600, 700, &reasked).unwrap();
        assert_eq!(due.entry["entry"], 2);
        assert_eq!(due.by, "c2");
        assert!(due.is_reask);

        // Disabled reask (0) skips pending c2 and picks entry 4's c2 instead.
        let no_reask = find_next_work(&entries, 0, 700, &reasked).unwrap();
        assert_eq!(no_reask.entry["entry"], 4);
        assert!(!no_reask.is_reask);

        // Once re-asked in this run, entry 2's c2 is not re-asked again.
        reasked.insert((2, "cand2".into(), "c2".into()));
        let after = find_next_work(&entries, 600, 700, &reasked).unwrap();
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
}
