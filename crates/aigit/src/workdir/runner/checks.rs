//! The check-dispatch phase of `aigit queue run`: the only part that holds
//! `runner.lock`.
//!
//! While asking `pre-land` checks and writing back their verdicts, the lock
//! is exported in `AIGIT_LOCKS`, so a check program that runs a waiting
//! `land`/`revert`/`queue wait` fails fast with `nested`. Aligning the branch
//! `main`, spreading main to the directories, `followCommand` and git
//! maintenance all run after the lock is released, so a new check never waits
//! for them (docs/core/main-branch.md "锁顺序").
use super::super::ask;
use super::super::kick::{AskWork, next_ask_work, try_runner_lock};
use crate::center::Center;
use crate::plugin::{exec, pre_land};
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;

/// Re-asked `(entry, candidate, check)` triples of this run.
pub(super) type Reasked = HashSet<(i64, String, String)>;

/// Read the queue afresh, then close changes a landing just detached.
/// Reading it can land entries that need no `pre-land` check, and an entry
/// asked before may have landed by any verdict, so every entry `queue run`
/// handles is followed by this before the next check, `spread` or
/// `followCommand` sees the directories.
fn read_queue(center: &Center) -> Result<Value> {
    center.done();
    let q = ask(center, json!({"op": "queue", "all": false}))?;
    super::super::close_gone(center);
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
