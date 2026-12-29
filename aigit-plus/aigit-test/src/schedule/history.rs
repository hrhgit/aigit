//! Completed jobs for one account. Call outside jobs.lock, never from the wait loop.

#[cfg(test)]
mod tests;

use crate::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::Path;

const DB_FILE: &str = "jobs-history.db";

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Sample {
    pub(super) test_key: String,
    pub(super) source: String,
    pub(super) program: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) submitted_at_ms: u64,
    pub(super) started_at_ms: Option<u64>,
    pub(super) finished_at_ms: u64,
    pub(super) wait_ms: u64,
    pub(super) run_ms: Option<u64>,
    pub(super) estimated_ms: Option<u64>,
}

fn open_existing(home: &Path) -> Result<Option<Connection>> {
    let path = home.join(DB_FILE);
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(Some(db))
}

fn lookup(db: &Connection, test_key: &str) -> Result<Option<u64>> {
    let value = db
        .query_row(
            "SELECT estimate_ms FROM estimates WHERE test_key = ?1",
            [test_key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value.map(u64::from_be_bytes))
}

pub(super) fn estimate(home: &Path, test_key: &str) -> Result<Option<u64>> {
    let Some(db) = open_existing(home)? else {
        return Ok(None);
    };
    lookup(&db, test_key)
}

// A long history query should not hold up a finisher. Prepare the WAL database
// privately so simultaneous first writers never race to change the journal mode.
fn open_writer(home: &Path) -> Result<Connection> {
    let path = home.join(DB_FILE);
    if !path.try_exists()? {
        std::fs::create_dir_all(home)?;
        let staging = tempfile::NamedTempFile::new_in(home)?.into_temp_path();
        let db = Connection::open(&staging)?;
        // Fixed-width big-endian bytes preserve u64 ordering.
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE samples (
                id INTEGER PRIMARY KEY,
                finished_at_ms BLOB NOT NULL,
                sample TEXT NOT NULL
             );
             CREATE INDEX by_finish ON samples(finished_at_ms DESC, id DESC);
             CREATE TABLE estimates (
                test_key TEXT PRIMARY KEY,
                estimate_ms BLOB NOT NULL
             ) WITHOUT ROWID;",
        )?;
        db.close().map_err(|(_, error)| error)?;
        if let Err(error) = staging.persist_noclobber(&path)
            && error.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.error.into());
        }
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(db)
}

pub(super) fn record(home: &Path, sample: &Sample) -> Result<()> {
    let json = serde_json::to_string(sample)?;
    let mut db = open_writer(home)?;
    // Serialize finishers before reading the current estimate. The estimate captured
    // at submission can already be stale and belongs only to the historical sample.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO samples(finished_at_ms, sample) VALUES (?1, ?2)",
        params![sample.finished_at_ms.to_be_bytes(), json],
    )?;
    if let Some(run_ms) = sample.run_ms {
        // First run seeds the estimate. Then weight the new run twice as much as
        // the previous estimate, rounding to the nearest millisecond.
        let previous = lookup(&tx, &sample.test_key)?.unwrap_or(run_ms);
        let weighted = u128::from(previous) + 2 * u128::from(run_ms);
        let next = ((weighted + 1) / 3) as u64;
        tx.execute(
            "INSERT INTO estimates(test_key, estimate_ms) VALUES (?1, ?2)
             ON CONFLICT(test_key) DO UPDATE SET estimate_ms = excluded.estimate_ms",
            params![sample.test_key, next.to_be_bytes()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn recent(home: &Path, count: usize) -> Result<Vec<Sample>> {
    let Some(db) = open_existing(home)? else {
        return Ok(Vec::new());
    };
    let sql = "SELECT sample FROM samples ORDER BY finished_at_ms DESC, id DESC";
    let mut stmt = db.prepare(sql)?;
    // Step the index lazily, so even a usize count beyond SQLite's i64 needs no cast.
    let rows = stmt.query_and_then([], |row| -> Result<Sample> {
        let json: String = row.get(0)?;
        Ok(serde_json::from_str(&json)?)
    })?;
    rows.take(count).collect()
}
