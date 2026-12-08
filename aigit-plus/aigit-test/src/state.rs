//! Persistent plugin state stored in `<AIGIT_DIR>/test/state.db` (SQLite WAL)
//! plus the exclusive worker file lock `<AIGIT_DIR>/test/worker.lock`.

use crate::Result;
use crate::junit::TestCase;
use crate::runner::RunOutcome;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use serde::Serialize;
use std::fs::{self, File, TryLockError};
use std::path::Path;

const DB_FILE: &str = "state.db";
const LOCK_FILE: &str = "worker.lock";
/// Prune cached test outcomes older than 30 days.
const CACHE_TTL_SECS: i64 = 30 * 86400;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS running (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    pid INTEGER NOT NULL,
    commit_sha TEXT NOT NULL,
    phase TEXT NOT NULL,
    block_name TEXT NOT NULL,
    started_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS block_state (
    block_key TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    last_passed_commit TEXT,
    last_tested_commit TEXT,
    state TEXT NOT NULL,
    first_failed_commit TEXT,
    last_good_commit TEXT,
    culprit_commit TEXT,
    culprit_change TEXT,
    culprit_dir TEXT,
    culprit_external INTEGER NOT NULL DEFAULT 0,
    told_dir TEXT,
    subsequent_failures INTEGER NOT NULL DEFAULT 0,
    timed_out INTEGER NOT NULL DEFAULT 0,
    output_tail TEXT NOT NULL DEFAULT '',
    alarm_text TEXT,
    alarm_since INTEGER,
    held_text TEXT,
    held_reason TEXT,
    held_paths TEXT NOT NULL DEFAULT '[]',
    held_since INTEGER,
    updated_at INTEGER NOT NULL,
    failed_tests TEXT NOT NULL DEFAULT '[]',
    report_error TEXT,
    report_error_since INTEGER,
    told_change TEXT
);
CREATE TABLE IF NOT EXISTS cache (
    cache_key TEXT PRIMARY KEY,
    block_key TEXT NOT NULL,
    passed INTEGER NOT NULL,
    timed_out INTEGER NOT NULL,
    timeout_secs INTEGER NOT NULL,
    output_tail TEXT NOT NULL,
    tested_at INTEGER NOT NULL,
    report_error TEXT,
    report_cases TEXT
);
CREATE INDEX IF NOT EXISTS cache_time ON cache(tested_at);
CREATE TABLE IF NOT EXISTS test_cases (
    block_key TEXT NOT NULL,
    test_name TEXT NOT NULL,
    status TEXT NOT NULL,
    file TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (block_key, test_name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS gone_alarms (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    block_key TEXT NOT NULL,
    display_name TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    text TEXT NOT NULL,
    gone_tests TEXT NOT NULL DEFAULT '[]',
    skipped_tests TEXT NOT NULL DEFAULT '[]',
    added_tests TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS gone_alarms_time ON gone_alarms(created_at);
-- Where changes were worked on, kept here by aigit-test up to 2026-12:
-- `aigit show --json` says it now. Goes once no state.db of those is left.
DROP TABLE IF EXISTS change_dirs;
";

/// The columns of `block_state`, in the order `row_to_block` reads them.
const BLOCK_COLUMNS: &str = "block_key, display_name, last_passed_commit, last_tested_commit, \
    state, first_failed_commit, last_good_commit, culprit_commit, culprit_change, culprit_dir, \
    culprit_external, told_dir, subsequent_failures, timed_out, output_tail, alarm_text, \
    alarm_since, held_text, held_reason, held_paths, held_since, updated_at, \
    failed_tests, report_error, report_error_since, told_change";

/// Exclusive OS file lock held by the single running worker or foreground `run`.
/// Automatically released by the OS if the holding process crashes or is killed.
pub struct WorkerLock {
    _file: File,
}

impl WorkerLock {
    fn file(state_dir: &Path) -> Result<File> {
        fs::create_dir_all(state_dir)?;
        let path = state_dir.join(LOCK_FILE);
        Ok(File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?)
    }

    /// Attempt to acquire the worker lock without blocking. Returns `None` if already held.
    pub fn try_acquire(state_dir: &Path) -> Result<Option<Self>> {
        let file = Self::file(state_dir)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Block until the worker lock is acquired.
    pub fn acquire_blocking(state_dir: &Path) -> Result<Self> {
        let file = Self::file(state_dir)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

/// Returns `true` iff a live OS process currently holds `worker.lock`.
pub fn is_worker_locked(state_dir: &Path) -> bool {
    let Ok(file) = File::options().write(true).open(state_dir.join(LOCK_FILE)) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningInfo {
    pub pid: u32,
    pub commit: String,
    pub phase: String,
    pub block: String,
    pub started_at: i64,
}

/// What is known of one block, as `block_state` keeps it.
#[derive(Debug, Clone, Default)]
pub struct BlockRecord {
    pub block_key: String,
    pub display_name: String,
    pub last_passed_commit: Option<String>,
    pub last_tested_commit: Option<String>,
    /// `"ok"`, `"failing"`, or `"flaky"`
    pub state: String,
    pub first_failed_commit: Option<String>,
    pub last_good_commit: Option<String>,
    pub culprit_commit: Option<String>,
    pub culprit_change: Option<String>,
    pub culprit_dir: Option<String>,
    pub culprit_external: bool,
    /// Where the words went: the directory, or `<machine>:<path>` for one
    /// on another machine, told through `aigit upstream at` (`told_change`).
    pub told_dir: Option<String>,
    pub subsequent_failures: u32,
    pub timed_out: bool,
    pub output_tail: String,
    pub alarm_text: Option<String>,
    pub alarm_since: Option<i64>,
    pub held_text: Option<String>,
    pub held_reason: Option<String>,
    pub held_paths: Vec<String>,
    pub held_since: Option<i64>,
    pub updated_at: i64,
    pub failed_tests: Vec<String>,
    pub report_error: Option<String>,
    pub report_error_since: Option<i64>,
    /// The change whose directory, on another machine, was told through
    /// the multi-machine mailbox (`None`: told here).
    pub told_change: Option<String>,
}

impl BlockRecord {
    pub fn new_ok(block_key: String, display_name: String) -> Self {
        let state = "ok".to_string();
        let updated_at = crate::now();
        Self {
            block_key,
            display_name,
            state,
            updated_at,
            ..Self::default()
        }
    }

    /// Nothing is kept for `aigit test status` any more.
    pub fn clear_held(&mut self) {
        self.held_text = None;
        self.held_reason = None;
        self.held_paths.clear();
        self.held_since = None;
    }

    /// The same block in `state`, with nothing kept of an earlier failure:
    /// only which commits were tested and passed last (and report error) stays.
    pub fn restart(&self, state: &str) -> Self {
        let mut fresh = Self::new_ok(self.block_key.clone(), self.display_name.clone());
        fresh.state = state.to_string();
        fresh.last_passed_commit = self.last_passed_commit.clone();
        fresh.last_tested_commit = self.last_tested_commit.clone();
        fresh.report_error = self.report_error.clone();
        fresh.report_error_since = self.report_error_since;
        fresh
    }

    /// Update the block's JUnit report error status, preserving `since` while broken.
    pub fn set_report_error(&mut self, error: Option<String>) {
        match error {
            Some(msg) => {
                self.report_error = Some(msg);
                self.report_error_since.get_or_insert_with(crate::now);
            }
            None => {
                self.report_error = None;
                self.report_error_since = None;
            }
        }
    }
}

pub struct StateDb {
    conn: Connection,
}

impl StateDb {
    /// Open or create `<state_dir>/state.db`. If corrupted, move aside and recreate.
    pub fn open(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join(DB_FILE);
        let conn = match open_and_init(&db_path) {
            Err(e) if is_corruption(&e) => {
                quarantine_corrupt_db(&db_path, &e.to_string());
                open_and_init(&db_path)?
            }
            opened => opened?,
        };
        Ok(Self { conn })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Open `state.db` if it already exists, returning `None` when no state exists yet.
    pub fn open_if_exists(state_dir: &Path) -> Result<Option<Self>> {
        if !state_dir.join(DB_FILE).is_file() {
            return Ok(None);
        }
        Ok(Some(Self::open(state_dir)?))
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let sql = "SELECT value FROM meta WHERE key=?1";
        Ok(self.conn.query_row(sql, [key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let sql = "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)";
        self.conn.execute(sql, [key, value])?;
        Ok(())
    }

    pub fn get_running(&self) -> Result<Option<RunningInfo>> {
        let sql = "SELECT pid, commit_sha, phase, block_name, started_at FROM running WHERE id=1";
        let read = |r: &rusqlite::Row<'_>| {
            Ok(RunningInfo {
                pid: r.get::<_, i64>(0)? as u32,
                commit: r.get(1)?,
                phase: r.get(2)?,
                block: r.get(3)?,
                started_at: r.get(4)?,
            })
        };
        Ok(self.conn.query_row(sql, [], read).optional()?)
    }

    pub fn set_running(&self, i: &RunningInfo) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO running(id, pid, commit_sha, phase, block_name, started_at)
             VALUES(1, ?1, ?2, ?3, ?4, ?5)",
            params![i.pid as i64, i.commit, i.phase, i.block, i.started_at],
        )?;
        Ok(())
    }

    pub fn clear_running(&self) -> Result<()> {
        self.conn.execute("DELETE FROM running WHERE id=1", [])?;
        Ok(())
    }

    pub fn get_block(&self, block_key: &str) -> Result<Option<BlockRecord>> {
        let sql = format!("SELECT {BLOCK_COLUMNS} FROM block_state WHERE block_key=?1");
        Ok(self
            .conn
            .query_row(&sql, [block_key], row_to_block)
            .optional()?)
    }

    pub fn list_blocks(&self) -> Result<Vec<BlockRecord>> {
        let sql =
            format!("SELECT {BLOCK_COLUMNS} FROM block_state ORDER BY display_name, block_key");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_block)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn upsert_block(&self, b: &BlockRecord) -> Result<()> {
        let marks = (1..=26)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("INSERT OR REPLACE INTO block_state({BLOCK_COLUMNS}) VALUES({marks})");
        self.conn.execute(
            &sql,
            params![
                b.block_key,
                b.display_name,
                b.last_passed_commit,
                b.last_tested_commit,
                b.state,
                b.first_failed_commit,
                b.last_good_commit,
                b.culprit_commit,
                b.culprit_change,
                b.culprit_dir,
                i64::from(b.culprit_external),
                b.told_dir,
                b.subsequent_failures as i64,
                i64::from(b.timed_out),
                b.output_tail,
                b.alarm_text,
                b.alarm_since,
                b.held_text,
                b.held_reason,
                serde_json::to_string(&b.held_paths)?,
                b.held_since,
                b.updated_at,
                serde_json::to_string(&b.failed_tests)?,
                b.report_error,
                b.report_error_since,
                b.told_change,
            ],
        )?;
        Ok(())
    }

    /// A remembered outcome, and the timeout it ran under.
    pub fn get_cache(&self, cache_key: &str) -> Result<Option<(RunOutcome, u64)>> {
        let sql = "SELECT passed, timed_out, output_tail, timeout_secs, report_error, report_cases
                   FROM cache WHERE cache_key=?1";
        let read = |r: &rusqlite::Row<'_>| {
            let cases_raw: Option<String> = r.get(5)?;
            let test_cases = cases_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<TestCase>>(s).ok());
            let outcome = RunOutcome {
                passed: r.get::<_, i64>(0)? != 0,
                timed_out: r.get::<_, i64>(1)? != 0,
                output_tail: r.get(2)?,
                test_cases,
                report_error: r.get(4)?,
            };
            Ok((outcome, r.get::<_, i64>(3)? as u64))
        };
        Ok(self.conn.query_row(sql, [cache_key], read).optional()?)
    }

    /// Remember `outcome` of `block_key` run under `timeout_secs`, and forget
    /// outcomes that are too old to be worth keeping.
    pub fn put_cache(
        &self,
        cache_key: &str,
        block_key: &str,
        outcome: &RunOutcome,
        timeout_secs: u64,
    ) -> Result<()> {
        let report_cases = outcome
            .test_cases
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.conn.execute(
            "INSERT OR REPLACE INTO cache(
                cache_key, block_key, passed, timed_out, timeout_secs,
                output_tail, tested_at, report_error, report_cases
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                cache_key,
                block_key,
                i64::from(outcome.passed),
                i64::from(outcome.timed_out),
                timeout_secs as i64,
                outcome.output_tail,
                crate::now(),
                outcome.report_error,
                report_cases,
            ],
        )?;
        let cutoff = crate::now() - CACHE_TTL_SECS;
        let _ = self
            .conn()
            .execute("DELETE FROM cache WHERE tested_at < ?1", [cutoff]);
        Ok(())
    }

    pub fn delete_cache(&self, cache_key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM cache WHERE cache_key=?1", [cache_key])?;
        Ok(())
    }
}

fn row_to_block(r: &rusqlite::Row<'_>) -> rusqlite::Result<BlockRecord> {
    let raw_paths: String = r.get(19)?;
    let raw_failed: String = r.get(22)?;
    Ok(BlockRecord {
        block_key: r.get(0)?,
        display_name: r.get(1)?,
        last_passed_commit: r.get(2)?,
        last_tested_commit: r.get(3)?,
        state: r.get(4)?,
        first_failed_commit: r.get(5)?,
        last_good_commit: r.get(6)?,
        culprit_commit: r.get(7)?,
        culprit_change: r.get(8)?,
        culprit_dir: r.get(9)?,
        culprit_external: r.get::<_, i64>(10)? != 0,
        told_dir: r.get(11)?,
        subsequent_failures: r.get::<_, i64>(12)?.max(0) as u32,
        timed_out: r.get::<_, i64>(13)? != 0,
        output_tail: r.get(14)?,
        alarm_text: r.get(15)?,
        alarm_since: r.get(16)?,
        held_text: r.get(17)?,
        held_reason: r.get(18)?,
        held_paths: serde_json::from_str(&raw_paths).unwrap_or_default(),
        held_since: r.get(20)?,
        updated_at: r.get(21)?,
        failed_tests: serde_json::from_str(&raw_failed).unwrap_or_default(),
        report_error: r.get(23)?,
        report_error_since: r.get(24)?,
        told_change: r.get(25)?,
    })
}

fn open_and_init(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(crate::readset::SCHEMA)?;
    conn.execute_batch(crate::coverage::SCHEMA)?;
    migrate_columns(&conn)?;
    // Touch a table so corruption in the header/schema is caught on open.
    let sql = "SELECT value FROM meta WHERE key='last_tested'";
    let _: Option<String> = conn.query_row(sql, [], |r| r.get(0)).optional()?;
    Ok(conn)
}

/// Add columns introduced after the initial `state.db` schema.
/// Goes once no pre-JUnit `state.db` remains.
fn migrate_columns(conn: &Connection) -> rusqlite::Result<()> {
    let migrations: &[(&str, &str, &str)] = &[
        ("block_state", "failed_tests", "TEXT NOT NULL DEFAULT '[]'"),
        ("block_state", "report_error", "TEXT"),
        ("block_state", "report_error_since", "INTEGER"),
        ("block_state", "told_change", "TEXT"),
        ("cache", "report_error", "TEXT"),
        ("cache", "report_cases", "TEXT"),
    ];
    for &(table, col, def) in migrations {
        if !has_column(conn, table, col)? {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def};"))?;
        }
    }
    Ok(())
}

fn has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == col {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_corruption(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

fn quarantine_corrupt_db(db_path: &Path, why: &str) {
    let backup = db_path.with_extension("db.bad");
    let _ = fs::rename(db_path, &backup);
    for suffix in ["-wal", "-shm"] {
        let mut s = db_path.as_os_str().to_os_string();
        s.push(suffix);
        let _ = fs::remove_file(s);
    }
    eprintln!(
        "aigit-test: 状态库损坏（{why}），已移至 {} 并重建",
        backup.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn migrates_legacy_state_db_without_losing_rows() {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("aigit-test-migrate-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_FILE);

        // Create a pre-JUnit schema without `failed_tests`, `report_error`, `report_cases`, etc.
        let legacy = Connection::open(&db_path).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE block_state (
                     block_key TEXT PRIMARY KEY, display_name TEXT NOT NULL,
                     last_passed_commit TEXT, last_tested_commit TEXT, state TEXT NOT NULL,
                     first_failed_commit TEXT, last_good_commit TEXT, culprit_commit TEXT,
                     culprit_change TEXT, culprit_dir TEXT, culprit_external INTEGER NOT NULL DEFAULT 0,
                     told_dir TEXT, subsequent_failures INTEGER NOT NULL DEFAULT 0,
                     timed_out INTEGER NOT NULL DEFAULT 0, output_tail TEXT NOT NULL DEFAULT '',
                     alarm_text TEXT, alarm_since INTEGER, held_text TEXT, held_reason TEXT,
                     held_paths TEXT NOT NULL DEFAULT '[]', held_since INTEGER, updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE cache (
                     cache_key TEXT PRIMARY KEY, block_key TEXT NOT NULL, passed INTEGER NOT NULL,
                     timed_out INTEGER NOT NULL, timeout_secs INTEGER NOT NULL,
                     output_tail TEXT NOT NULL, tested_at INTEGER NOT NULL
                 );
                 INSERT INTO meta(key, value) VALUES('last_tested', 'abc123');
                 INSERT INTO block_state(block_key, display_name, state, updated_at)
                     VALUES('block:a', 'a', 'ok', 100);",
            )
            .unwrap();
        drop(legacy);

        let db = StateDb::open(&dir).unwrap();
        assert_eq!(
            db.get_meta("last_tested").unwrap().as_deref(),
            Some("abc123")
        );
        let blk = db.get_block("block:a").unwrap().unwrap();
        assert_eq!(blk.display_name, "a");
        assert!(blk.failed_tests.is_empty());
        assert!(blk.report_error.is_none());
        assert!(db.list_test_cases("block:a").unwrap().is_empty());
        assert!(db.list_gone_alarms(0).unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
