//! Centralized SQLite schema definition, `PRAGMA user_version` fingerprinting,
//! and transactional legacy migrations for `<AIGIT_DIR>/test/state.db`.
//!
//! All backward-compatibility DDL/backfill code lives here so it can be removed
//! cleanly once pre-2026-12 `state.db` files are no longer in circulation.

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Bump whenever `migrate_columns` changes behavior even if `SCHEMA` text is unchanged.
const MIGRATION_VERSION: u64 = 1;
/// Max time to retry `SQLITE_BUSY` / `SQLITE_LOCKED` during concurrent WAL switch or migration.
const MIGRATE_BUSY_WAIT: Duration = Duration::from_secs(30);
static BUSY_JITTER: AtomicU64 = AtomicU64::new(0);

pub const SCHEMA: &str = "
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
    started_at INTEGER NOT NULL,
    target_commit TEXT,
    child_pgid INTEGER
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
    told_change TEXT,
    failed_files TEXT NOT NULL DEFAULT '[]',
    cases_commit TEXT,
    told_mail_id INTEGER,
    told_mail_box TEXT,
    read_set_at INTEGER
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
    created_at INTEGER NOT NULL,
    held_text TEXT,
    held_reason TEXT,
    held_paths TEXT NOT NULL DEFAULT '[]',
    held_dir TEXT,
    held_change TEXT,
    told_dir TEXT,
    told_change TEXT
);
CREATE INDEX IF NOT EXISTS gone_alarms_time ON gone_alarms(created_at);
CREATE TABLE IF NOT EXISTS read_sets (
    block_key TEXT NOT NULL,
    path TEXT NOT NULL,
    missing INTEGER NOT NULL,
    first_seen INTEGER NOT NULL,
    PRIMARY KEY (block_key, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS uncovered (
    block_key TEXT NOT NULL,
    path TEXT NOT NULL,
    source TEXT NOT NULL,
    since INTEGER NOT NULL,
    PRIMARY KEY (block_key, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pending_tells (
    target_dir TEXT NOT NULL,
    tell_key TEXT NOT NULL,
    target_change TEXT,
    action TEXT NOT NULL,
    main_commit TEXT NOT NULL,
    new_blocks TEXT NOT NULL DEFAULT '[]',
    payload TEXT,
    PRIMARY KEY (target_dir, tell_key)
) WITHOUT ROWID;
-- Where changes were worked on, kept here by aigit-test up to 2026-12:
-- `aigit show --json` says it now. Goes once no state.db of those is left.
DROP TABLE IF EXISTS change_dirs;
";

/// Stable 31-bit fingerprint of the current SQLite schema and migration logic
/// stored in `PRAGMA user_version`.
pub fn schema_mark() -> i64 {
    schema_mark_for(MIGRATION_VERSION, SCHEMA)
}

fn schema_mark_for(version: u64, schema: &str) -> i64 {
    let mut h = aigit_plugin_kit::util::Fnv1a64::new();
    h.update(&version.to_le_bytes()).update(schema.as_bytes());
    (h.finish() & 0x7fff_ffff) as i64
}

/// Initialize or migrate `conn` atomically under `BEGIN IMMEDIATE` when
/// `PRAGMA user_version` does not match `schema_mark()`.
///
/// Switching a legacy rollback-journal DB to WAL (`PRAGMA journal_mode = WAL`) requires an
/// exclusive lock upgrade where SQLite may return `SQLITE_BUSY` immediately instead of waiting
/// on `busy_timeout`. Retry with staggered backoff so concurrent openers serialize cleanly.
pub fn ensure_current(conn: &mut Connection) -> rusqlite::Result<()> {
    let target = schema_mark();
    let deadline = Instant::now() + MIGRATE_BUSY_WAIT;
    let mut attempt: u32 = 0;
    loop {
        match try_ensure_current(conn, target) {
            Ok(()) => return Ok(()),
            Err(e) if is_busy(&e) && Instant::now() < deadline => {
                let base_ms = (5u64 << attempt.min(4)).min(80);
                let jitter_ms = (BUSY_JITTER.fetch_add(1, Ordering::Relaxed) % 11) + 1;
                std::thread::sleep(Duration::from_millis(base_ms + jitter_ms));
                attempt = attempt.saturating_add(1);
            }
            Err(e) => return Err(e),
        }
    }
}

fn try_ensure_current(conn: &mut Connection, target: i64) -> rusqlite::Result<()> {
    let mark: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if mark == target {
        return Ok(());
    }
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Re-check inside `BEGIN IMMEDIATE` so concurrent openers never double-migrate.
    let inner_mark: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if inner_mark != target {
        tx.execute_batch(SCHEMA)?;
        migrate_columns(&tx)?;
        tx.execute_batch(&format!("PRAGMA user_version = {target};"))?;
    }
    tx.commit()
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Add columns introduced after the initial `state.db` schema and backfill
/// `block_state.cases_commit`.
/// Removal condition: drop once no pre-2026-12 `state.db` remains.
fn migrate_columns(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let migrations: &[(&str, &str, &str)] = &[
        ("running", "target_commit", "TEXT"),
        ("running", "child_pgid", "INTEGER"),
        ("block_state", "failed_tests", "TEXT NOT NULL DEFAULT '[]'"),
        ("block_state", "report_error", "TEXT"),
        ("block_state", "report_error_since", "INTEGER"),
        ("block_state", "told_change", "TEXT"),
        ("block_state", "failed_files", "TEXT NOT NULL DEFAULT '[]'"),
        ("block_state", "cases_commit", "TEXT"),
        ("block_state", "told_mail_id", "INTEGER"),
        ("block_state", "told_mail_box", "TEXT"),
        ("block_state", "read_set_at", "INTEGER"),
        ("cache", "report_error", "TEXT"),
        ("cache", "report_cases", "TEXT"),
        ("gone_alarms", "held_text", "TEXT"),
        ("gone_alarms", "held_reason", "TEXT"),
        ("gone_alarms", "held_paths", "TEXT NOT NULL DEFAULT '[]'"),
        ("gone_alarms", "held_dir", "TEXT"),
        ("gone_alarms", "held_change", "TEXT"),
        ("gone_alarms", "told_dir", "TEXT"),
        ("gone_alarms", "told_change", "TEXT"),
    ];
    for &(table, col, def) in migrations {
        if !has_column(tx, table, col)? {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def};"))?;
        }
    }
    // Backfill `cases_commit` for blocks whose `test_cases` baseline predates
    // the `cases_commit` column so an intervening `@all` pass does not erase
    // their JUnit baseline commit.
    tx.execute_batch(
        "UPDATE block_state
            SET cases_commit = last_passed_commit
          WHERE cases_commit IS NULL
            AND last_passed_commit IS NOT NULL
            AND EXISTS (
                SELECT 1 FROM test_cases WHERE test_cases.block_key = block_state.block_key
            );
         UPDATE block_state
            SET read_set_at = updated_at
          WHERE read_set_at IS NULL
            AND EXISTS (
                SELECT 1 FROM read_sets WHERE read_sets.block_key = block_state.block_key
            );",
    )?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{StateDb, WorkerLock};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "aigit-test-schema-{}-{n}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_legacy_db(dir: &Path) {
        let legacy = Connection::open(dir.join("state.db")).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE running (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     pid INTEGER NOT NULL, commit_sha TEXT NOT NULL,
                     phase TEXT NOT NULL, block_name TEXT NOT NULL,
                     started_at INTEGER NOT NULL
                 );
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
                 CREATE TABLE test_cases (
                     block_key TEXT NOT NULL, test_name TEXT NOT NULL, status TEXT NOT NULL,
                     file TEXT, updated_at INTEGER NOT NULL, PRIMARY KEY (block_key, test_name)
                 ) WITHOUT ROWID;
                 CREATE TABLE gone_alarms (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, block_key TEXT NOT NULL,
                     display_name TEXT NOT NULL, commit_sha TEXT NOT NULL, text TEXT NOT NULL,
                     gone_tests TEXT NOT NULL DEFAULT '[]', skipped_tests TEXT NOT NULL DEFAULT '[]',
                     added_tests TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL,
                     held_text TEXT
                 );
                 CREATE TABLE read_sets (
                     block_key TEXT NOT NULL, path TEXT NOT NULL,
                     missing INTEGER NOT NULL, first_seen INTEGER NOT NULL,
                     PRIMARY KEY (block_key, path)
                 ) WITHOUT ROWID;
                 INSERT INTO meta(key, value) VALUES('last_tested', 'c0');
                 INSERT INTO running(id, pid, commit_sha, phase, block_name, started_at)
                     VALUES(1, 42, 'c0', 'testing', 'a', 100);
                 INSERT INTO block_state(block_key, display_name, last_passed_commit, state, updated_at)
                     VALUES('block:a', 'a', 'c0', 'ok', 100);
                 INSERT INTO block_state(block_key, display_name, last_passed_commit, state, updated_at)
                     VALUES('block:b', 'b', 'c0', 'ok', 100);
                 INSERT INTO test_cases(block_key, test_name, status, file, updated_at)
                     VALUES('block:a', 's::t1', 'pass', NULL, 100);
                 INSERT INTO read_sets(block_key, path, missing, first_seen)
                     VALUES('block:a', 'a/lib.rs', 0, 100);",
            )
            .unwrap();
    }

    #[test]
    fn half_migrated_gone_alarms_and_cases_commit_backfill_upgrade_cleanly() {
        let dir = temp_dir("half-migrated");
        write_legacy_db(&dir);

        // `gone_alarms` has `held_text` (column 1 of 5) but misses `held_reason`/`held_change`.
        // `open_if_exists` must detect stale `user_version` and migrate cleanly without error.
        let db = StateDb::open_if_exists(&dir).unwrap().unwrap();
        assert!(db.list_gone_alarms(0).unwrap().is_empty());

        // `block:a` had `test_cases` and `read_sets` -> both backfilled; `told_mail_id` defaults to `None`.
        let a = db.get_block("block:a").unwrap().unwrap();
        assert_eq!(a.cases_commit.as_deref(), Some("c0"));
        assert_eq!(a.read_set_at, Some(100));
        assert_eq!(a.told_mail_id, None);
        assert_eq!(a.told_mail_box, None);
        // `block:b` had neither -> both stay `None`.
        let b = db.get_block("block:b").unwrap().unwrap();
        assert_eq!(b.cases_commit, None);
        assert_eq!(b.read_set_at, None);
        // Legacy `running` table gained `target_commit` and `child_pgid`.
        let running = db.get_running().unwrap().unwrap();
        assert_eq!(running.pid, 42);
        assert_eq!(running.child_pgid, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_open_on_legacy_db_migrates_without_duplicate_column_error() {
        let dir = temp_dir("concurrent-migrate");
        write_legacy_db(&dir);

        let barrier = Arc::new(Barrier::new(6));
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..6 {
                let d = dir.clone();
                let b = Arc::clone(&barrier);
                handles.push(s.spawn(move || {
                    b.wait();
                    let db = StateDb::open(&d).expect("concurrent StateDb::open must not fail");
                    assert!(db.list_gone_alarms(0).is_ok());
                    assert_eq!(
                        db.get_block("block:a")
                            .unwrap()
                            .unwrap()
                            .cases_commit
                            .as_deref(),
                        Some("c0")
                    );
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_if_exists_never_quarantines_corrupt_db_while_worker_lock_is_held() {
        let dir = temp_dir("locked-corrupt");
        let db_path = dir.join("state.db");
        let wal_path = dir.join("state.db-wal");
        let shm_path = dir.join("state.db-shm");
        std::fs::write(&db_path, b"corrupt bytes!!!").unwrap();
        std::fs::write(&wal_path, b"active-wal").unwrap();
        std::fs::write(&shm_path, b"active-shm").unwrap();

        let _lock = WorkerLock::try_acquire(&dir)
            .unwrap()
            .expect("acquire lock");
        // While a worker holds `worker.lock`, read-only `status` must NOT rename
        // `state.db` or delete `-wal`/`-shm`!
        let opened = StateDb::open_if_exists(&dir).unwrap();
        assert!(opened.is_none());
        assert!(
            db_path.is_file(),
            "state.db must remain untouched while locked"
        );
        assert!(
            wal_path.is_file(),
            "state.db-wal must remain untouched while locked"
        );
        assert!(
            shm_path.is_file(),
            "state.db-shm must remain untouched while locked"
        );
        assert!(!dir.join("state.db.bad").exists());

        // Once the worker releases `worker.lock`, `open_if_exists` acquires the lock,
        // re-verifies corruption, and safely quarantines `state.db`.
        drop(_lock);
        let opened2 = StateDb::open_if_exists(&dir).unwrap();
        assert!(opened2.is_none());
        assert!(dir.join("state.db.bad").is_file());
        assert!(!wal_path.exists());
        assert!(!shm_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_mark_pins_pre_migration_fnv_values() {
        assert_eq!(schema_mark_for(1, ""), 0x1d2a_efa4);
        assert_eq!(
            schema_mark_for(1, "CREATE TABLE t(id INTEGER);"),
            0x4583_1cf3
        );
        assert_eq!(
            schema_mark_for(2, "CREATE TABLE t(id INTEGER);"),
            0x5e8f_0ba2
        );
        assert_eq!(schema_mark(), 0x0e8e_202a);
    }
}
