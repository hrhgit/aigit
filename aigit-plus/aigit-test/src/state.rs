//! Persistent plugin state stored in `<AIGIT_DIR>/test/state.db` (SQLite WAL)
//! plus the exclusive worker file lock `<AIGIT_DIR>/test/worker.lock`.

use crate::{Result, platform};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use serde::{Deserialize, Serialize};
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
    alert_message TEXT,
    pending_message TEXT,
    pending_reason TEXT,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS cache (
    cache_key TEXT PRIMARY KEY,
    block_key TEXT NOT NULL,
    passed INTEGER NOT NULL,
    timed_out INTEGER NOT NULL,
    timeout_secs INTEGER NOT NULL,
    output_tail TEXT NOT NULL,
    tested_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS cache_time ON cache(tested_at);
CREATE TABLE IF NOT EXISTS change_dirs (
    change_id TEXT PRIMARY KEY,
    dir_path TEXT NOT NULL,
    seen_at INTEGER NOT NULL
);
";

/// Exclusive OS file lock held by the single running worker or foreground `run`.
/// Automatically released by the OS if the holding process crashes or is killed.
pub struct WorkerLock {
    _file: File,
}

impl WorkerLock {
    /// Attempt to acquire the worker lock without blocking. Returns `None` if already held.
    pub fn try_acquire(state_dir: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(state_dir)?;
        let file = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(state_dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Block until the worker lock is acquired.
    pub fn acquire_blocking(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let file = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(state_dir.join(LOCK_FILE))?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

/// Returns `true` iff a live OS process currently holds `worker.lock`.
pub fn is_worker_locked(state_dir: &Path) -> bool {
    let path = state_dir.join(LOCK_FILE);
    let Ok(file) = File::options().write(true).open(path) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningInfo {
    pub pid: u32,
    pub commit: String,
    pub phase: String,
    pub block: String,
    pub started_at: i64,
}

#[derive(Debug, Clone)]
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
    pub told_dir: Option<String>,
    pub subsequent_failures: u32,
    pub timed_out: bool,
    pub output_tail: String,
    pub alert_message: Option<String>,
    pub pending_message: Option<String>,
    pub pending_reason: Option<String>,
    pub updated_at: i64,
}

impl BlockRecord {
    pub fn new_ok(block_key: String, display_name: String) -> Self {
        Self {
            block_key,
            display_name,
            last_passed_commit: None,
            last_tested_commit: None,
            state: "ok".to_string(),
            first_failed_commit: None,
            last_good_commit: None,
            culprit_commit: None,
            culprit_change: None,
            culprit_dir: None,
            culprit_external: false,
            told_dir: None,
            subsequent_failures: 0,
            timed_out: false,
            output_tail: String::new(),
            alert_message: None,
            pending_message: None,
            pending_reason: None,
            updated_at: platform::now_secs(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub passed: bool,
    pub timed_out: bool,
    pub timeout_secs: u64,
    pub output_tail: String,
    pub tested_at: i64,
}

pub struct StateDb {
    conn: Connection,
}

impl StateDb {
    /// Open or create `<state_dir>/state.db`. If corrupted, move aside and recreate.
    pub fn open(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join(DB_FILE);
        match open_and_init(&db_path) {
            Ok(conn) => Ok(Self { conn }),
            Err(e) if is_corruption(&e) => {
                quarantine_corrupt_db(&db_path, &e.to_string());
                let conn = open_and_init(&db_path)?;
                Ok(Self { conn })
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Open `state.db` if it already exists, returning `None` when no state exists yet.
    pub fn open_if_exists(state_dir: &Path) -> Result<Option<Self>> {
        let db_path = state_dir.join(DB_FILE);
        if !db_path.is_file() {
            return Ok(None);
        }
        Ok(Some(Self::open(state_dir)?))
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn get_running(&self) -> Result<Option<RunningInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT pid, commit_sha, phase, block_name, started_at FROM running WHERE id=1",
                [],
                |r| {
                    Ok(RunningInfo {
                        pid: r.get::<_, i64>(0)? as u32,
                        commit: r.get(1)?,
                        phase: r.get(2)?,
                        block: r.get(3)?,
                        started_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_running(&self, info: &RunningInfo) -> Result<()> {
        self.conn.execute(
            "INSERT INTO running(id, pid, commit_sha, phase, block_name, started_at)
             VALUES(1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               pid=excluded.pid,
               commit_sha=excluded.commit_sha,
               phase=excluded.phase,
               block_name=excluded.block_name,
               started_at=excluded.started_at",
            params![
                info.pid as i64,
                info.commit,
                info.phase,
                info.block,
                info.started_at
            ],
        )?;
        Ok(())
    }

    pub fn clear_running(&self) -> Result<()> {
        self.conn.execute("DELETE FROM running WHERE id=1", [])?;
        Ok(())
    }

    pub fn get_block(&self, block_key: &str) -> Result<Option<BlockRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT block_key, display_name, last_passed_commit, last_tested_commit, state,
                        first_failed_commit, last_good_commit, culprit_commit, culprit_change,
                        culprit_dir, culprit_external, told_dir, subsequent_failures, timed_out,
                        output_tail, alert_message, pending_message, pending_reason, updated_at
                 FROM block_state WHERE block_key=?1",
                [block_key],
                row_to_block,
            )
            .optional()?)
    }

    pub fn list_blocks(&self) -> Result<Vec<BlockRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT block_key, display_name, last_passed_commit, last_tested_commit, state,
                    first_failed_commit, last_good_commit, culprit_commit, culprit_change,
                    culprit_dir, culprit_external, told_dir, subsequent_failures, timed_out,
                    output_tail, alert_message, pending_message, pending_reason, updated_at
             FROM block_state ORDER BY display_name, block_key",
        )?;
        let rows = stmt.query_map([], row_to_block)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn upsert_block(&self, b: &BlockRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO block_state(
                block_key, display_name, last_passed_commit, last_tested_commit, state,
                first_failed_commit, last_good_commit, culprit_commit, culprit_change,
                culprit_dir, culprit_external, told_dir, subsequent_failures, timed_out,
                output_tail, alert_message, pending_message, pending_reason, updated_at
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
             ON CONFLICT(block_key) DO UPDATE SET
                display_name=excluded.display_name,
                last_passed_commit=excluded.last_passed_commit,
                last_tested_commit=excluded.last_tested_commit,
                state=excluded.state,
                first_failed_commit=excluded.first_failed_commit,
                last_good_commit=excluded.last_good_commit,
                culprit_commit=excluded.culprit_commit,
                culprit_change=excluded.culprit_change,
                culprit_dir=excluded.culprit_dir,
                culprit_external=excluded.culprit_external,
                told_dir=excluded.told_dir,
                subsequent_failures=excluded.subsequent_failures,
                timed_out=excluded.timed_out,
                output_tail=excluded.output_tail,
                alert_message=excluded.alert_message,
                pending_message=excluded.pending_message,
                pending_reason=excluded.pending_reason,
                updated_at=excluded.updated_at",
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
                b.alert_message,
                b.pending_message,
                b.pending_reason,
                b.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_cache(&self, cache_key: &str) -> Result<Option<CacheEntry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT passed, timed_out, timeout_secs, output_tail, tested_at
                 FROM cache WHERE cache_key=?1",
                [cache_key],
                |r| {
                    Ok(CacheEntry {
                        passed: r.get::<_, i64>(0)? != 0,
                        timed_out: r.get::<_, i64>(1)? != 0,
                        timeout_secs: r.get::<_, i64>(2)? as u64,
                        output_tail: r.get(3)?,
                        tested_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn put_cache(&self, cache_key: &str, block_key: &str, entry: &CacheEntry) -> Result<()> {
        self.conn.execute(
            "INSERT INTO cache(cache_key, block_key, passed, timed_out, timeout_secs, output_tail, tested_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(cache_key) DO UPDATE SET
                block_key=excluded.block_key,
                passed=excluded.passed,
                timed_out=excluded.timed_out,
                timeout_secs=excluded.timeout_secs,
                output_tail=excluded.output_tail,
                tested_at=excluded.tested_at",
            params![
                cache_key,
                block_key,
                i64::from(entry.passed),
                i64::from(entry.timed_out),
                entry.timeout_secs as i64,
                entry.output_tail,
                entry.tested_at,
            ],
        )?;
        let cutoff = platform::now_secs() - CACHE_TTL_SECS;
        let _ = self
            .conn
            .execute("DELETE FROM cache WHERE tested_at < ?1", [cutoff]);
        Ok(())
    }

    pub fn delete_cache(&self, cache_key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM cache WHERE cache_key=?1", [cache_key])?;
        Ok(())
    }

    pub fn remember_change_dir(&self, change_id: &str, dir_path: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO change_dirs(change_id, dir_path, seen_at) VALUES(?1, ?2, ?3)
             ON CONFLICT(change_id) DO UPDATE SET dir_path=excluded.dir_path, seen_at=excluded.seen_at",
            params![change_id, dir_path, platform::now_secs()],
        )?;
        Ok(())
    }

    pub fn lookup_change_dir(&self, change_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT dir_path FROM change_dirs WHERE change_id=?1",
                [change_id],
                |r| r.get(0),
            )
            .optional()?)
    }
}

fn row_to_block(r: &rusqlite::Row<'_>) -> rusqlite::Result<BlockRecord> {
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
        alert_message: r.get(15)?,
        pending_message: r.get(16)?,
        pending_reason: r.get(17)?,
        updated_at: r.get(18)?,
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
    // Touch a table so corruption in the header/schema is caught on open.
    let _: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key='last_tested'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(conn)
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
