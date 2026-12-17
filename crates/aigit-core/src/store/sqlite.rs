//! SQLite connection and transaction boundaries.
use super::Store;
use super::schema::{
    self, check_db_format, configure_wal, connect, ensure_schema, open_raw, schema_is_current,
    schema_mark,
};
use crate::error::Result;
use crate::store::Connection;
use rusqlite::{Transaction, TransactionBehavior};
use std::path::Path;

pub(super) fn init(dir: &Path) -> Result<Connection> {
    let db = connect(dir)?;
    ensure_schema(&db, true)?;
    Ok(db)
}

pub(super) fn open(dir: &Path) -> Result<Connection> {
    let db = open_raw(dir)?;
    check_db_format(&db, false)?;
    configure_wal(&db)?;
    // Only run DDL if required tables, columns, or indexes are actually
    // missing; never rewrite `PRAGMA user_version` on open (R-45).
    let mark: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if mark != schema_mark() && !schema_is_current(&db)? {
        ensure_schema(&db, false)?;
    }
    Ok(db)
}

const EVENTS_DURABLE: &str = "events_durable";

/// Guard that suppresses SQLite's synchronous WAL auto-checkpoint while
/// `queue.lock` is held so `tx.commit()` inside the lock never stalls on
/// `fsync(state.db)`. Restores `wal_autocheckpoint` when dropped so the
/// subsequent out-of-lock commit (`finish_conflicts` / `ensure_events_durable`)
/// checkpoints normally outside `queue.lock`.
pub(crate) struct WalCheckpointDefer<'a> {
    store: &'a Store,
}

impl Drop for WalCheckpointDefer<'_> {
    fn drop(&mut self) {
        let _ = self
            .store
            .db
            .execute_batch(&format!("PRAGMA wal_autocheckpoint={};", schema::LOG_PAGES));
    }
}

impl Store {
    pub(super) fn flush_events(&self) -> Result<()> {
        self.write_durable(|_| Ok(()))
    }

    /// Single-query summary for `op: "main"`: `(last_event, wanted, events_durable, machine_id)`.
    pub(crate) fn main_summary(&self) -> Result<(i64, i64, i64, String)> {
        let sql = "SELECT COALESCE((SELECT MAX(seq) FROM events), 0),
                          (SELECT COUNT(*) FROM queue WHERE outcome IS NULL),
                          COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0),
                          (SELECT value FROM meta WHERE key='machine')";
        let (last_event, wanted, durable, machine): (i64, i64, i64, Option<String>) = self
            .db
            .prepare_cached(sql)?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let machine = match machine {
            Some(id) => {
                let _ = self.machine_id.set(id.clone());
                id
            }
            None => self.machine_id()?,
        };
        Ok((last_event, wanted, durable, machine))
    }

    /// Single-query `(MAX(events.seq), meta['events_durable'])` watermark lookup.
    pub(crate) fn event_watermarks_in(db: &Connection) -> Result<(i64, i64)> {
        let sql = "SELECT COALESCE((SELECT MAX(seq) FROM events), 0),
                          COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)";
        Ok(db
            .prepare_cached(sql)?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// Suppress automatic WAL checkpoints on this connection until the returned
    /// guard is dropped (used while holding `queue.lock`).
    pub(crate) fn defer_wal_checkpoint(&self) -> Result<WalCheckpointDefer<'_>> {
        self.db.execute_batch("PRAGMA wal_autocheckpoint=0;")?;
        Ok(WalCheckpointDefer { store: self })
    }

    /// Run one write transaction with `PRAGMA synchronous=FULL`, restoring
    /// `NORMAL` afterward so everything written up to commit is on disk.
    pub(crate) fn write_durable<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        // The level of waiting is the connection's, taken at commit: an
        // outer write would commit without it.
        debug_assert!(self.db.is_autocommit(), "write_durable inside a write");
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.write(|db| {
            let value = f(db)?;
            db.prepare_cached(
                "INSERT INTO meta(key, value)
                 SELECT ?1, CAST(top AS TEXT)
                 FROM (SELECT COALESCE(MAX(seq), 0) AS top FROM events)
                 WHERE top > COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key=?1), 0)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )?
            .execute([EVENTS_DURABLE])?;
            Ok(value)
        });
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
    }

    /// One read: all of `f` sees the database as it was at one moment (one WAL
    /// snapshot), whatever others write meanwhile. Inside a write it is that
    /// write's view already.
    pub(crate) fn read_snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&self.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&self.db);
        let value = f(db)?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(value)
    }

    /// Run `f` as one write transaction. Nested writes use savepoints.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.db.is_autocommit() {
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            let value = f(&tx)?;
            tx.commit()?;
            return Ok(value);
        }
        // SQLite resolves a repeated savepoint name to the innermost one.
        self.db.execute_batch("SAVEPOINT aigit_write")?;
        let result = f(&self.db).and_then(|value| {
            self.db.execute_batch("RELEASE aigit_write")?;
            Ok(value)
        });
        if result.is_err() {
            let _ = self
                .db
                .execute_batch("ROLLBACK TO aigit_write; RELEASE aigit_write");
        }
        result
    }
}
