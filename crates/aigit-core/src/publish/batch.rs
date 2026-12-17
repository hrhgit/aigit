//! A contended publisher offers its prepared SQL work to the next writer.
//! The owner keeps its request open with a shared lock while it waits. A
//! request with no owner is never work for a later command. Only the owner
//! touches its Git ref, runs post-publish checks and builds the reply.
use super::{PreparedPublish, commit_publish};
use crate::error::Result;
use crate::pending::{self, Ticket};
use crate::platform::LockGuard;
use crate::store::Store;
use std::fs;

const WRITER: &str = "publish.lock";

#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Known,
    Added,
    Promoted,
}

impl Outcome {
    fn suffix(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Added => "added",
            Self::Promoted => "promoted",
        }
    }
}

fn outcome(ticket: &Ticket) -> Result<Option<Outcome>> {
    if ticket.path().try_exists()? {
        return Ok(None);
    }
    for result in [Outcome::Added, Outcome::Known, Outcome::Promoted] {
        let receipt = ticket.path().with_extension(result.suffix());
        if receipt.try_exists()? {
            let _ = fs::remove_file(receipt);
            return Ok(Some(result));
        }
    }
    Ok(None)
}

pub(super) fn commit(store: &Store, request: &PreparedPublish) -> Result<Outcome> {
    if let Some(_writer) = store.try_take_lock(WRITER)? {
        return store.write_durable(|db| commit_publish(db, request));
    }
    let dir = store.dir.join("publish-pending");
    let mine = Ticket::offer(&dir, request)?;
    let _writer = LockGuard::take(&store.dir.join(WRITER))?;
    if let Some(result) = outcome(&mine)? {
        return Ok(result);
    }

    // Withdraw our own offer before releasing the lock, even on rejection.
    drop(mine);
    let peers = pending::collect(&dir)?;
    let mut receipts = Vec::new();
    let result = store.write_durable(|db| {
        let result = commit_publish(db, request)?;
        for (path, peer) in &peers {
            // Each nested write is a savepoint. A rejected request stays
            // with its caller, which obtains its own structured error.
            if let Ok(outcome) = store.write(|db| commit_publish(db, peer)) {
                receipts.push((path, outcome));
            }
        }
        Ok(result)
    })?;
    for (path, outcome) in receipts {
        // Until renamed, the owner can still submit by commit ID (idempotent).
        let _ = fs::rename(path, path.with_extension(outcome.suffix()));
    }
    Ok(result)
}
