//! Persistent plugin state stored in `<AIGIT_DIR>/test/state.db` (SQLite WAL)
//! plus the exclusive worker file lock `<AIGIT_DIR>/test/worker.lock`.

use crate::Result;
use crate::junit::TestCase;
use crate::runner::RunOutcome;
use crate::schema::SchemaError;
use aigit_plugin_kit::fsutil::{self, FileLock};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::Arc;

const DB_FILE: &str = "state.db";
#[derive(Serialize, Deserialize)]
struct CachedRun {
    cases: Option<Vec<TestCase>>,
    attempt: Option<crate::records::Attempt>,
    diagnostics: Vec<aigit_plugin_kit::diagnostics::Diagnostic>,
}
const LOCK_FILE: &str = "worker.lock";
/// Prune cached test outcomes older than 30 days.
const CACHE_TTL_SECS: i64 = 30 * 86400;
/// Prune `run_history` rows older than 90 days.
const HISTORY_TTL_SECS: i64 = 90 * 86400;

/// The columns of `block_state`, in the order `row_to_block` reads them.
const BLOCK_COLUMNS: &str = "block_key, display_name, last_passed_commit, last_tested_commit, \
    state, first_failed_commit, last_good_commit, culprit_commit, culprit_change, culprit_dir, \
    culprit_external, told_dir, subsequent_failures, timed_out, output_tail, alarm_text, \
    alarm_since, held_text, held_reason, held_paths, held_since, updated_at, \
    failed_tests, report_error, report_error_since, failed_files, cases_commit, read_set_at";

/// Probing `worker.lock` also takes it briefly. Serialize probes, DB recovery
/// and nonblocking claims so only a real worker can make a wakeup stand down.
/// Never wait for `worker.lock` or run tests while holding this guard.
fn lock_worker_start(state_dir: &Path) -> Result<FileLock> {
    Ok(fsutil::lock_exclusive(
        &state_dir.join("worker.start.lock"),
    )?)
}

/// Exclusive OS file lock held by the single running worker or foreground `run`.
pub struct WorkerLock {
    _lock: FileLock,
}

impl WorkerLock {
    /// Wait out a probe, but coalesce with an active worker immediately.
    pub fn try_acquire(state_dir: &Path) -> Result<Option<Self>> {
        let _start = lock_worker_start(state_dir)?;
        Ok(
            fsutil::try_lock_exclusive(&state_dir.join(LOCK_FILE))?
                .map(|lock| Self { _lock: lock }),
        )
    }

    /// Foreground runs wait for either kind of holder without blocking wakeups.
    pub fn acquire_blocking(state_dir: &Path) -> Result<Self> {
        Ok(Self {
            _lock: fsutil::lock_exclusive(&state_dir.join(LOCK_FILE))?,
        })
    }
}

/// A missing worker lock also means status has no state directory to create.
pub fn is_worker_locked(state_dir: &Path) -> Result<bool> {
    let path = state_dir.join(LOCK_FILE);
    if !path.try_exists()? {
        return Ok(false);
    }
    let _start = lock_worker_start(state_dir)?;
    Ok(fsutil::probe_lock_busy(&path)?)
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningInfo {
    pub pid: u32,
    pub commit: String,
    pub phase: String,
    pub block: String,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commit: Option<String>,
    /// Active test-command process group ID, used to clean up orphans after a worker crash.
    #[serde(skip_serializing)]
    pub child_pgid: Option<u32>,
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
    /// Where the words went: the local working directory.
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
    /// JUnit `file` paths from the failing test cases, preserved for resends.
    pub failed_files: Vec<String>,
    /// Main commit whose JUnit report last synced `test_cases` for this block.
    pub cases_commit: Option<String>,
    /// Unix timestamp of the last recorded passing read set. If absent, check stored paths.
    pub read_set_at: Option<i64>,
}

impl BlockRecord {
    /// Both outcomes count against the round and appear in status.
    pub(crate) fn is_problem(&self) -> bool {
        matches!(self.state.as_str(), "failing" | "flaky")
    }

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
        fresh.cases_commit = self.cases_commit.clone();
        fresh.read_set_at = self.read_set_at;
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

/// Explicit repair and normal writes must agree on the lock and active database.
pub fn repair_format(repo: &crate::git::Repo) -> Result<Vec<std::path::PathBuf>> {
    let Some(_lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
        return crate::err(
            "busy",
            "测试正在运行，请待测试结束后重跑 aigit setup --repair",
        );
    };
    let config = crate::config::Config::load(repo)?;
    let dir = crate::shared::db_dir(repo, &config);
    let path = dir.join(DB_FILE);
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    match open_readonly(&path) {
        Ok(_) => return Ok(Vec::new()),
        Err(SchemaError::Sql(e)) => return Err(e.into()),
        Err(SchemaError::Format(_)) => {}
    }
    let sidecars = [
        dir.join("state.db-shm"),
        dir.join("state.db-wal"),
        dir.join("state.db-journal"),
    ];
    let preserved = fsutil::preserve_incompatible(&dir, &path, &sidecars)?;
    StateDb::open(&dir)?;
    Ok(vec![preserved])
}

impl StateDb {
    /// Open or create `<state_dir>/state.db`. Format mismatches return an explicit
    /// `format` error without modifying the file; corrupted databases are moved aside
    /// and recreated.
    pub fn open(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join(DB_FILE);
        let conn = match open_and_init(&db_path) {
            Ok(conn) => conn,
            Err(SchemaError::Format(e)) => return Err(e),
            Err(SchemaError::Sql(e)) if is_corruption(&e) => {
                quarantine_corrupt_db(&db_path, &e.to_string());
                open_and_init(&db_path)?
            }
            Err(SchemaError::Sql(e)) => return Err(e.into()),
        };
        Ok(Self { conn })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub(crate) fn immediate_tx(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
    }

    /// Open `state.db` read-only if it exists, without running WAL/DDL
    /// initialization or competing for SQLite write locks during `status`.
    ///
    /// Format mismatches return an explicit `format` error without touching the
    /// file. Never initializes or quarantines `state.db` without exclusively
    /// holding `worker.lock` and re-verifying inside the lock, so a read-only
    /// `status` call can never destroy an active worker's freshly rebuilt WAL database.
    pub fn open_if_exists(state_dir: &Path) -> Result<Option<Self>> {
        let db_path = state_dir.join(DB_FILE);
        if !db_path.is_file() {
            return Ok(None);
        }
        match open_readonly(&db_path) {
            Ok(Some(conn)) => Ok(Some(Self { conn })),
            Ok(None) => recover_if_unlocked(state_dir, &db_path, None),
            Err(SchemaError::Format(e)) => Err(e),
            Err(SchemaError::Sql(e)) if is_corruption(&e) => {
                recover_if_unlocked(state_dir, &db_path, Some(&e.to_string()))
            }
            Err(SchemaError::Sql(e)) if !db_path.is_file() => {
                let _ = e;
                Ok(None)
            }
            Err(SchemaError::Sql(e)) => Err(e.into()),
        }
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
        let sql = "SELECT pid, commit_sha, phase, block_name, started_at, target_commit, child_pgid \
                   FROM running WHERE id=1";
        let read = |r: &rusqlite::Row<'_>| {
            let child_pgid: Option<i64> = r.get(6)?;
            Ok(RunningInfo {
                pid: r.get::<_, i64>(0)? as u32,
                commit: r.get(1)?,
                phase: r.get(2)?,
                block: r.get(3)?,
                started_at: r.get(4)?,
                target_commit: r.get(5)?,
                child_pgid: child_pgid.filter(|&p| p > 0).map(|p| p as u32),
            })
        };
        Ok(self.conn.query_row(sql, [], read).optional()?)
    }

    pub fn set_running(&self, i: &RunningInfo) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO running(
                id, pid, commit_sha, phase, block_name, started_at, target_commit, child_pgid
             ) VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                i.pid as i64,
                i.commit,
                i.phase,
                i.block,
                i.started_at,
                i.target_commit,
                i.child_pgid.map(i64::from),
            ],
        )?;
        Ok(())
    }

    pub fn set_running_child_pgid(&self, pgid: Option<u32>) -> Result<()> {
        self.conn.execute(
            "UPDATE running SET child_pgid=?1 WHERE id=1",
            [pgid.map(i64::from)],
        )?;
        Ok(())
    }

    /// Keep a failed cleanup visible to the next owner of worker.lock.
    pub fn clear_finished(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM running WHERE id=1 AND child_pgid IS NULL", [])?;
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
        let tx = self.immediate_tx()?;
        upsert_block_tx(&tx, b)?;
        tx.commit()?;
        Ok(())
    }

    /// A remembered outcome, and the timeout it ran under.
    pub fn get_cache(&self, cache_key: &str) -> Result<Option<(RunOutcome, u64)>> {
        let sql = "SELECT passed, timed_out, output_tail, timeout_secs, report_error, report_cases
                   FROM cache WHERE cache_key=?1";
        let read = |r: &rusqlite::Row<'_>| {
            let cases_raw: Option<String> = r.get(5)?;
            let cached: CachedRun = serde_json::from_str(cases_raw.as_deref().unwrap_or_default())
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        5,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            let outcome = RunOutcome {
                system: None,
                attempt: cached.attempt.map(Arc::new),
                diagnostics: cached.diagnostics,
                passed: r.get::<_, i64>(0)? != 0,
                timed_out: r.get::<_, i64>(1)? != 0,
                output_tail: r.get(2)?,
                test_cases: cached.cases,
                report_error: r.get(4)?,
                duration_ms: 0,
                cpu_user_ms: None,
                cpu_sys_ms: None,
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
        let report_cases = serde_json::to_string(&CachedRun {
            cases: outcome.test_cases.clone(),
            attempt: outcome.attempt.as_deref().cloned(),
            diagnostics: outcome.diagnostics.clone(),
        })?;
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

    /// Append one command execution (or cache hit) to `run_history` and prune expired rows.
    #[allow(clippy::too_many_arguments)]
    pub fn record_run(
        &self,
        block_key: &str,
        commit_sha: &str,
        phase: &str,
        merged: bool,
        outcome: &str,
        duration_ms: u64,
        cpu_user_ms: Option<u64>,
        cpu_sys_ms: Option<u64>,
    ) -> Result<()> {
        let now = crate::now();
        self.conn.execute(
            "INSERT INTO run_history(
                block_key, commit_sha, phase, merged, outcome,
                duration_ms, cpu_user_ms, cpu_sys_ms, tested_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                block_key,
                commit_sha,
                phase,
                i64::from(merged),
                outcome,
                duration_ms as i64,
                cpu_user_ms.map(|v| v as i64),
                cpu_sys_ms.map(|v| v as i64),
                now,
            ],
        )?;
        let cutoff = now - HISTORY_TTL_SECS;
        let _ = self
            .conn()
            .execute("DELETE FROM run_history WHERE tested_at < ?1", [cutoff]);
        Ok(())
    }
}

pub(crate) fn set_meta_tx(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        [key, value],
    )?;
    Ok(())
}

pub(crate) fn upsert_block_tx(tx: &Transaction<'_>, b: &BlockRecord) -> Result<()> {
    let marks = (1..=28)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("INSERT OR REPLACE INTO block_state({BLOCK_COLUMNS}) VALUES({marks})");
    tx.execute(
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
            serde_json::to_string(&b.failed_files)?,
            b.cases_commit,
            b.read_set_at,
        ],
    )?;
    Ok(())
}

fn row_to_block(r: &rusqlite::Row<'_>) -> rusqlite::Result<BlockRecord> {
    let raw_paths: String = r.get(19)?;
    let raw_failed: String = r.get(22)?;
    let raw_files: String = r.get(25)?;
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
        failed_files: serde_json::from_str(&raw_files).unwrap_or_default(),
        cases_commit: r.get(26)?,
        read_set_at: r.get(27)?,
    })
}

fn recover_if_unlocked(
    state_dir: &Path,
    db_path: &Path,
    corrupt: Option<&str>,
) -> Result<Option<StateDb>> {
    // Recovery never checks for new landings, so keep the start guard until
    // the temporary worker lock is released, including the in-lock recheck.
    let _start = lock_worker_start(state_dir)?;
    let Some(_lock) = fsutil::try_lock_exclusive(&state_dir.join(LOCK_FILE))? else {
        if let Some(why) = corrupt {
            eprintln!("aigit-test: 状态库损坏（{why}），后台任务正在运行，跳过只读隔离");
        }
        return Ok(None);
    };
    if !db_path.is_file() {
        return Ok(None);
    }
    // Re-verify inside `worker.lock`: a concurrent worker may have just
    // initialized or rebuilt a healthy `state.db` before releasing the lock.
    match open_readonly(db_path) {
        Ok(Some(conn)) => Ok(Some(StateDb { conn })),
        Ok(None) => Ok(Some(StateDb::open(state_dir)?)),
        Err(SchemaError::Format(e)) => Err(e),
        Err(SchemaError::Sql(e)) if is_corruption(&e) => {
            quarantine_corrupt_db(db_path, &e.to_string());
            Ok(None)
        }
        Err(SchemaError::Sql(e)) => Err(e.into()),
    }
}

fn open_readonly(path: &Path) -> std::result::Result<Option<Connection>, SchemaError> {
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let rw = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let probe = |flags| -> std::result::Result<Option<Connection>, SchemaError> {
        let conn = Connection::open_with_flags(path, flags).map_err(SchemaError::Sql)?;
        conn.execute_batch("PRAGMA busy_timeout = 15000; PRAGMA query_only = ON;")
            .map_err(SchemaError::Sql)?;
        if !crate::schema::inspect_existing_format(&conn, path)? {
            return Ok(None);
        }
        let sql = "SELECT value FROM meta WHERE key='last_tested'";
        let _: Option<String> = conn
            .query_row(sql, [], |r| r.get(0))
            .optional()
            .map_err(SchemaError::Sql)?;
        Ok(Some(conn))
    };
    match probe(ro) {
        Err(SchemaError::Sql(e))
            if matches!(
                e.sqlite_error_code(),
                Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly)
            ) =>
        {
            // A WAL database with no live writer needs `-shm` created to open read-only.
            probe(rw)
        }
        other => other,
    }
}

fn open_and_init(path: &Path) -> std::result::Result<Connection, SchemaError> {
    let mut conn = Connection::open(path).map_err(SchemaError::Sql)?;
    conn.execute_batch("PRAGMA busy_timeout = 30000; PRAGMA synchronous = NORMAL;")
        .map_err(SchemaError::Sql)?;
    crate::schema::ensure_current(&mut conn, path)?;
    // Touch a table so corruption in the header/schema is caught on open.
    let sql = "SELECT value FROM meta WHERE key='last_tested'";
    let _: Option<String> = conn
        .query_row(sql, [], |r| r.get(0))
        .optional()
        .map_err(SchemaError::Sql)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn recover_if_unlocked_rechecks_inside_lock_and_keeps_rebuilt_healthy_db() {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("aigit-test-recheck-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let healthy = StateDb::open(&dir).unwrap();
        healthy.set_meta("last_tested", "rebuilt-ok").unwrap();
        drop(healthy);

        // Simulate `open_readonly` having seen a corrupt old inode right before a
        // worker rebuilt `state.db` and released `worker.lock`.
        let db = recover_if_unlocked(&dir, &dir.join(DB_FILE), Some("stale corrupt error"))
            .unwrap()
            .expect("must open the rebuilt healthy DB instead of quarantining it");
        assert_eq!(
            db.get_meta("last_tested").unwrap().as_deref(),
            Some("rebuilt-ok")
        );
        assert!(!dir.join("state.db.bad").exists());
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
}
