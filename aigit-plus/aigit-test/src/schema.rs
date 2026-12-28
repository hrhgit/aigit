//! SQLite schema definition, format version check, and `PRAGMA user_version`
//! fingerprinting for `<AIGIT_DIR>/test/state.db`.

use crate::{Error, Result, err};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// `state.db` format version stored in `meta['format']`.
/// Existing databases must also match the schema fingerprint exactly.
pub const FORMAT: &str = "4";

/// Max time to retry `SQLITE_BUSY` / `SQLITE_LOCKED` during concurrent WAL switch or init.
const INIT_BUSY_WAIT: Duration = Duration::from_secs(30);
static BUSY_JITTER: AtomicU64 = AtomicU64::new(0);

/// Error returned while opening or initializing `state.db`, distinguishing an
/// unrecognized format version (which must be reported explicitly without
/// overwriting or quarantining) from SQLite I/O or corruption errors.
#[derive(Debug)]
pub enum SchemaError {
    Format(Error),
    Sql(rusqlite::Error),
}

impl From<SchemaError> for Error {
    fn from(e: SchemaError) -> Self {
        match e {
            SchemaError::Format(err) => err,
            SchemaError::Sql(err) => err.into(),
        }
    }
}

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
    subsequent_failures INTEGER NOT NULL DEFAULT 0,
    timed_out INTEGER NOT NULL DEFAULT 0,
    output_tail TEXT NOT NULL DEFAULT '',
    alarm_text TEXT,
    alarm_since INTEGER,
    updated_at INTEGER NOT NULL,
    report_error TEXT,
    report_error_since INTEGER,
    cases_commit TEXT,
    read_set_at INTEGER
);
CREATE TABLE IF NOT EXISTS failures (
    source TEXT NOT NULL,
    block_key TEXT NOT NULL,
    item_key TEXT NOT NULL,
    item_json TEXT NOT NULL,
    state TEXT NOT NULL,
    since_commit TEXT NOT NULL,
    last_good_commit TEXT,
    culprit_commit TEXT,
    culprit_change TEXT,
    culprit_dir TEXT,
    culprit_external INTEGER NOT NULL DEFAULT 0,
    candidates TEXT NOT NULL DEFAULT '[]',
    searched INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (source, block_key, item_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS failures_block ON failures(block_key);
CREATE TABLE IF NOT EXISTS tells (
    target_dir TEXT NOT NULL,
    tell_key TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    confirmed_main TEXT NOT NULL,
    block_key TEXT NOT NULL,
    culprit_commit TEXT NOT NULL,
    PRIMARY KEY (target_dir, tell_key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS held_tells (
    tell_key TEXT PRIMARY KEY,
    block_key TEXT NOT NULL,
    display_name TEXT NOT NULL,
    culprit_commit TEXT NOT NULL,
    culprit_change TEXT,
    dir TEXT,
    paths TEXT NOT NULL DEFAULT '[]',
    text TEXT NOT NULL,
    reason TEXT NOT NULL,
    since INTEGER NOT NULL
) WITHOUT ROWID;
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
    told_dir TEXT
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
CREATE TABLE IF NOT EXISTS unit_defs (
    block_key TEXT PRIMARY KEY,
    def TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pending_tells (
    target_dir TEXT NOT NULL,
    tell_key TEXT NOT NULL,
    action TEXT NOT NULL,
    main_commit TEXT NOT NULL,
    new_blocks TEXT NOT NULL DEFAULT '[]',
    payload TEXT,
    PRIMARY KEY (target_dir, tell_key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS run_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    block_key TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    phase TEXT NOT NULL,
    merged INTEGER NOT NULL DEFAULT 0,
    outcome TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    cpu_user_ms INTEGER,
    cpu_sys_ms INTEGER,
    tested_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS run_history_time ON run_history(tested_at);
CREATE INDEX IF NOT EXISTS run_history_block ON run_history(block_key, tested_at);
";

/// Stable 31-bit fingerprint of `SCHEMA` stored in `PRAGMA user_version`.
pub fn schema_mark() -> i64 {
    schema_mark_for(SCHEMA)
}

fn schema_mark_for(schema: &str) -> i64 {
    let mut h = aigit_plugin_kit::util::Fnv1a64::new();
    h.update(schema.as_bytes());
    (h.finish() & 0x7fff_ffff) as i64
}

/// Refuse a `state.db` whose `meta['format']` does not match `FORMAT`, telling
/// the user which files to remove to rebuild it.
pub fn check_format(db_path: &Path, format: Option<&str>) -> Result<()> {
    if format == Some(FORMAT) {
        return Ok(());
    }
    let got = match format {
        Some(v) if !v.is_empty() => v,
        Some(_) => "空",
        None => "无（旧版未写格式号）",
    };
    format_error(db_path, &format!("格式是 {got}，这一版只认格式 {FORMAT}"))
}

fn format_error(db_path: &Path, reason: &str) -> Result<()> {
    err(
        "format",
        format!(
            "aigit-test 状态库 {} 的{reason}。\
             请在测试结束后运行 aigit setup --repair，移开旧库并重新建立测试状态。",
            db_path.display()
        ),
    )
}

/// Inspect an opened connection without writing anything.
///
/// Only an uninitialized database returns `Ok(false)`. Existing tables require
/// both the expected format and schema mark, including on read-only opens.
pub fn inspect_existing_format(
    conn: &Connection,
    db_path: &Path,
) -> std::result::Result<bool, SchemaError> {
    // One statement, one snapshot: read apart, a schema committed by another
    // opener in between looked like tables without `meta`, an old format.
    // `meta` and its format row are only ever created in one transaction.
    let (has_meta, any_table, mark): (bool, bool, i64) = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta'), \
                    EXISTS(SELECT 1 FROM sqlite_master WHERE type='table'), \
                    (SELECT user_version FROM pragma_user_version)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(SchemaError::Sql)?;
    if !any_table && mark == 0 {
        return Ok(false);
    }
    let format: Option<String> = if has_meta {
        conn.query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(SchemaError::Sql)?
    } else {
        None
    };
    check_format(db_path, format.as_deref()).map_err(SchemaError::Format)?;
    let expected = schema_mark();
    if mark != expected {
        format_error(
            db_path,
            &format!("表结构指纹是 {mark}，这一版只认 {expected}"),
        )
        .map_err(SchemaError::Format)?;
    }
    Ok(true)
}

/// Initialize a fresh `state.db` or verify an existing one atomically under
/// `BEGIN IMMEDIATE`. Refuses mismatched format versions before switching
/// journal mode or writing anything.
pub fn ensure_current(
    conn: &mut Connection,
    db_path: &Path,
) -> std::result::Result<(), SchemaError> {
    let deadline = Instant::now() + INIT_BUSY_WAIT;
    let mut attempt: u32 = 0;
    loop {
        match try_ensure_current(conn, db_path) {
            Ok(()) => return Ok(()),
            Err(SchemaError::Sql(e)) if is_busy(&e) && Instant::now() < deadline => {
                let base_ms = (5u64 << attempt.min(4)).min(80);
                let jitter_ms = (BUSY_JITTER.fetch_add(1, Ordering::Relaxed) % 11) + 1;
                std::thread::sleep(Duration::from_millis(base_ms + jitter_ms));
                attempt = attempt.saturating_add(1);
            }
            Err(e) => return Err(e),
        }
    }
}

fn try_ensure_current(
    conn: &mut Connection,
    db_path: &Path,
) -> std::result::Result<(), SchemaError> {
    if inspect_existing_format(conn, db_path)? {
        return Ok(());
    }
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(SchemaError::Sql)?;
    if !mode.eq_ignore_ascii_case("wal") {
        let _: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .map_err(SchemaError::Sql)?;
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(SchemaError::Sql)?;
    // Re-check inside `BEGIN IMMEDIATE` so concurrent openers serialize cleanly.
    if !inspect_existing_format(&tx, db_path)? {
        tx.execute_batch(SCHEMA).map_err(SchemaError::Sql)?;
        tx.execute(
            "INSERT INTO meta(key, value) VALUES('format', ?1)",
            [FORMAT],
        )
        .map_err(SchemaError::Sql)?;
        tx.pragma_update(None, "user_version", schema_mark())
            .map_err(SchemaError::Sql)?;
    }
    tx.commit().map_err(SchemaError::Sql)
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{StateDb, WorkerLock};
    use std::path::PathBuf;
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

    /// Many openers race on one brand-new file, again and again: none of them
    /// may take the schema another one is committing for an old format.
    #[test]
    fn fresh_db_writes_format_and_handles_concurrent_open() {
        for round in 0..20 {
            concurrent_fresh_open(&format!("concurrent-fresh-{round}"));
        }
    }

    fn concurrent_fresh_open(tag: &str) {
        let dir = temp_dir(tag);
        let barrier = Arc::new(Barrier::new(6));
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..6 {
                let d = dir.clone();
                let b = Arc::clone(&barrier);
                handles.push(s.spawn(move || {
                    b.wait();
                    let db = StateDb::open(&d).expect("concurrent StateDb::open must not fail");
                    assert_eq!(db.get_meta("format").unwrap().as_deref(), Some(FORMAT));
                    assert!(db.list_gone_alarms(0).is_ok());
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_mismatch_refuses_without_overwriting_or_quarantining() {
        for (tag, sql) in [
            (
                "missing-format",
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('last_tested', 'c0');",
            ),
            (
                "old-format",
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('format', '1');",
            ),
            (
                "future-format",
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('format', '99');",
            ),
            (
                "no-meta-table",
                "CREATE TABLE other (id INTEGER PRIMARY KEY);",
            ),
            (
                "missing-schema-mark",
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('format', '2');",
            ),
            (
                "wrong-schema-mark",
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('format', '2');
                 PRAGMA user_version = 1;",
            ),
        ] {
            let dir = temp_dir(tag);
            let db_path = dir.join("state.db");
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(sql).unwrap();
            drop(conn);
            let before = std::fs::read(&db_path).unwrap();

            let err_ro = StateDb::open_if_exists(&dir)
                .err()
                .expect("open_if_exists must refuse mismatched format");
            assert_eq!(err_ro.code, "format", "{tag}: {err_ro:?}");
            assert!(
                err_ro.message.contains(&db_path.display().to_string()),
                "{tag}: {err_ro:?}"
            );
            assert!(
                err_ro.message.contains("setup --repair"),
                "{tag}: {err_ro:?}"
            );

            let err_rw = StateDb::open(&dir)
                .err()
                .expect("open must refuse mismatched format");
            assert_eq!(err_rw.code, "format", "{tag}: {err_rw:?}");
            assert!(
                err_rw.message.contains(&db_path.display().to_string()),
                "{tag}: {err_rw:?}"
            );

            assert!(
                !dir.join("state.db.bad").exists(),
                "{tag}: must not quarantine"
            );
            assert!(
                !dir.join("state.db-wal").exists(),
                "{tag}: must not switch to WAL"
            );
            assert_eq!(
                std::fs::read(&db_path).unwrap(),
                before,
                "{tag}: state.db must stay untouched"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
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
    fn schema_mark_is_deterministic_and_sensitive_to_schema() {
        assert_eq!(schema_mark_for(""), schema_mark_for(""));
        assert_ne!(
            schema_mark_for("CREATE TABLE t(id INTEGER);"),
            schema_mark_for("CREATE TABLE t(id TEXT);")
        );
        assert!(schema_mark() > 0);
    }
}
