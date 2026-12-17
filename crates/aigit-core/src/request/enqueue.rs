//! Contended land requests share one queue transaction and one pass.
//! The queue lock covers selection, enqueue, pass and reply snapshots.
use super::{LockedOutcome, PostPassReply, dispatch};
use crate::error::Result;
use crate::pending::{self, Ticket};
use crate::platform::{self, LockGuard};
use crate::queue;
use crate::store::Store;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) enum Turn {
    Answer(Value),
    Writer(LockGuard, Vec<(PathBuf, Value)>),
}

pub(super) fn take(store: &Store, op: &str, req: &Value) -> Result<Turn> {
    let lock = store.dir.join("queue.lock");
    if op != "enqueue" || !req["change"].is_string() || !req["version"].is_string() {
        return Ok(Turn::Writer(LockGuard::take(&lock)?, Vec::new()));
    }
    if let Some(guard) = LockGuard::try_take(&lock)? {
        return Ok(Turn::Writer(guard, Vec::new()));
    }
    platform::check_not_held(&lock)?;
    let dir = store.dir.join("enqueue-pending");
    let mine = Ticket::offer(&dir, req)?;
    let guard = LockGuard::take(&lock)?;
    let reply = mine.path().with_extension("reply");
    if reply.try_exists()? {
        let value = serde_json::from_slice(&fs::read(&reply)?)?;
        let _ = fs::remove_file(reply);
        return Ok(Turn::Answer(value));
    }
    drop(mine);
    Ok(Turn::Writer(guard, pending::collect(&dir)?))
}

// Only group independent inserts. Replacements own a candidate ref, and
// repeating an ended request can require a Git merge. Both stay outside
// the shared transaction. The version identifies the full change
// even when the request uses a prefix.
fn fresh(store: &Store, req: &Value) -> Result<bool> {
    queue::fresh_land(&store.db, req["version"].as_str())
}

pub(super) fn insert(
    store: &Store,
    req: &Value,
    main: &str,
    peers: Vec<(PathBuf, Value)>,
    receipts: &mut Vec<(PathBuf, i64)>,
) -> Result<LockedOutcome> {
    if !fresh(store, req)? {
        return dispatch::dispatch_enqueue(store, req, main);
    }
    store.write(|_| {
        let own = dispatch::dispatch_enqueue(store, req, main)?;
        if matches!(own, LockedOutcome::PostPass(_)) {
            for (path, peer) in peers {
                // Earlier inserts in this transaction are already visible.
                // Leave a failed condition to the original caller.
                if fresh(store, &peer)?
                    && let Ok(LockedOutcome::PostPass(PostPassReply::Entry(id))) =
                        dispatch::dispatch_enqueue(store, &peer, main)
                {
                    receipts.push((path, id));
                }
            }
        }
        Ok(own)
    })
}

// Return the entry as it was at the end of this pass. An entry waiting
// on a check can be replaced before the original caller gets the lock.
pub(super) fn reply(store: &Store, path: &Path, id: i64) -> Result<()> {
    let answer = queue::read_entry(store, id)?;
    let tmp = path.with_extension("writing");
    fs::write(&tmp, serde_json::to_vec(&answer)?)?;
    fs::rename(tmp, path.with_extension("reply"))?;
    fs::remove_file(path)?;
    Ok(())
}
