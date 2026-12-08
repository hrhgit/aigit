//! Per-test-case baseline persistence and `tests_gone` alarm storage in `state.db`.
//!
//! Designed for blocks with thousands of individual test cases:
//! - `test_cases` is a `WITHOUT ROWID` table clustered by `(block_key, test_name)`,
//!   so reading one block's baseline is a single sequential range scan.
//! - Updating a block's baseline computes the exact diff in memory and writes ONLY
//!   inserted, changed, or removed rows inside one transaction (zero writes when
//!   nothing changed).

use crate::Result;
use crate::gone_store::list_block_gone_targets_tx;
pub use crate::gone_store::{GoneAlarm, GoneHeld, GoneTarget};
use crate::junit::{CaseStatus, TestCase};
use crate::state::StateDb;
use rusqlite::{Transaction, params};
use std::collections::{HashMap, HashSet};

/// One stored test case in `test_cases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTestCase {
    pub status: CaseStatus,
    pub file: Option<String>,
}

/// Statistics returned by `sync_test_cases` (useful for verification and benchmarks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
}

impl StateDb {
    /// Load all stored test cases for `block_key` in a single clustered range scan.
    pub fn list_test_cases(&self, block_key: &str) -> Result<HashMap<String, StoredTestCase>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT test_name, status, file FROM test_cases WHERE block_key=?1")?;
        let mut rows = stmt.query([block_key])?;
        let mut map = HashMap::new();
        while let Some(r) = rows.next()? {
            let name: String = r.get(0)?;
            let raw_status: String = r.get(1)?;
            let file: Option<String> = r.get(2)?;
            if let Some(status) = CaseStatus::parse(&raw_status) {
                map.insert(name, StoredTestCase { status, file });
            }
        }
        Ok(map)
    }

    /// Incrementally update `test_cases` for `block_key` from `prev` to `curr`.
    /// Performs zero SQL writes if nothing changed; otherwise applies only the
    /// delta inside one SQLite transaction.
    pub fn sync_test_cases(
        &self,
        block_key: &str,
        prev: &HashMap<String, StoredTestCase>,
        curr: &[TestCase],
    ) -> Result<SyncStats> {
        let tx = self.conn().unchecked_transaction()?;
        let stats = sync_test_cases_tx(&tx, block_key, prev, curr)?;
        if stats.inserted > 0 || stats.updated > 0 || stats.deleted > 0 {
            tx.commit()?;
        }
        Ok(stats)
    }

    /// Record the main commit whose JUnit report last synced `test_cases`.
    pub fn set_block_cases_commit(&self, block_key: &str, commit: &str) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        set_block_cases_commit_tx(&tx, block_key, commit)?;
        tx.commit()?;
        Ok(())
    }

    /// Remove all persisted rows for a deleted config block (`block_state`,
    /// `test_cases`, `gone_alarms`, `read_sets`, `uncovered`).
    pub fn delete_block(&self, block_key: &str) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        delete_block_tx(&tx, block_key)?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn sync_test_cases_tx(
    tx: &Transaction<'_>,
    block_key: &str,
    prev: &HashMap<String, StoredTestCase>,
    curr: &[TestCase],
) -> Result<SyncStats> {
    let mut stats = SyncStats::default();
    let mut seen: HashSet<&str> = HashSet::with_capacity(curr.len());
    let mut to_upsert: Vec<&TestCase> = Vec::new();
    for case in curr {
        seen.insert(case.name.as_str());
        match prev.get(&case.name) {
            None => {
                stats.inserted += 1;
                to_upsert.push(case);
            }
            Some(old) if old.status != case.status || old.file != case.file => {
                stats.updated += 1;
                to_upsert.push(case);
            }
            Some(_) => {}
        }
    }
    let to_delete: Vec<&str> = prev
        .keys()
        .filter(|name| !seen.contains(name.as_str()))
        .map(String::as_str)
        .collect();
    stats.deleted = to_delete.len();
    if to_upsert.is_empty() && to_delete.is_empty() {
        return Ok(stats);
    }
    let ts = crate::now();
    if !to_delete.is_empty() {
        let mut del = tx.prepare("DELETE FROM test_cases WHERE block_key=?1 AND test_name=?2")?;
        for name in to_delete {
            del.execute(params![block_key, name])?;
        }
    }
    if !to_upsert.is_empty() {
        let mut ins = tx.prepare(
            "INSERT INTO test_cases(block_key, test_name, status, file, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(block_key, test_name) DO UPDATE SET
               status=excluded.status,
               file=excluded.file,
               updated_at=excluded.updated_at",
        )?;
        for case in to_upsert {
            ins.execute(params![
                block_key,
                case.name,
                case.status.as_str(),
                case.file,
                ts,
            ])?;
        }
    }
    Ok(stats)
}

pub(crate) fn set_block_cases_commit_tx(
    tx: &Transaction<'_>,
    block_key: &str,
    commit: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE block_state SET cases_commit=?1 WHERE block_key=?2",
        params![commit, block_key],
    )?;
    Ok(())
}

/// Delete all rows for `block_key` and return every previously told
/// `tests_gone` target whose agent note must now be `--clear`ed.
pub(crate) fn delete_block_tx(tx: &Transaction<'_>, block_key: &str) -> Result<Vec<GoneTarget>> {
    let targets = list_block_gone_targets_tx(tx, block_key)?;
    for table in [
        "block_state",
        "test_cases",
        "gone_alarms",
        "read_sets",
        "uncovered",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE block_key=?1"),
            [block_key],
        )?;
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_db(tag: &str) -> (std::path::PathBuf, StateDb) {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("aigit-test-cases-{}-{n}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = StateDb::open(&dir).unwrap();
        (dir, db)
    }

    #[test]
    fn incremental_sync_handles_thousands_of_tests_without_rewriting_unchanged() {
        let (dir, db) = temp_db("bulk");
        let mut cases: Vec<TestCase> = (0..3000)
            .map(|i| TestCase {
                name: format!("suite::test_{i:04}"),
                status: CaseStatus::Pass,
                file: Some(format!("tests/t{}.rs", i % 50)),
            })
            .collect();

        // Initial seed inserts all 3000 rows in one transaction.
        let prev0 = db.list_test_cases("block:big").unwrap();
        let st1 = db.sync_test_cases("block:big", &prev0, &cases).unwrap();
        assert_eq!(
            st1,
            SyncStats {
                inserted: 3000,
                updated: 0,
                deleted: 0
            }
        );

        // Identical run performs zero writes.
        let prev1 = db.list_test_cases("block:big").unwrap();
        assert_eq!(prev1.len(), 3000);
        let changes_before = db.conn().total_changes();
        let st2 = db.sync_test_cases("block:big", &prev1, &cases).unwrap();
        assert_eq!(st2, SyncStats::default());
        assert_eq!(db.conn().total_changes(), changes_before);

        // Modify 1 test, delete 1 test, add 1 test -> only 3 SQLite row mutations!
        cases[10].status = CaseStatus::Skip;
        cases.remove(20);
        cases.push(TestCase {
            name: "suite::test_new".to_string(),
            status: CaseStatus::Pass,
            file: None,
        });
        let changes_before = db.conn().total_changes();
        let st3 = db.sync_test_cases("block:big", &prev1, &cases).unwrap();
        assert_eq!(
            st3,
            SyncStats {
                inserted: 1,
                updated: 1,
                deleted: 1
            }
        );
        assert_eq!(db.conn().total_changes() - changes_before, 3);

        let after = db.list_test_cases("block:big").unwrap();
        assert_eq!(after.len(), 3000);
        assert_eq!(after["suite::test_0010"].status, CaseStatus::Skip);
        assert!(!after.contains_key("suite::test_0020"));
        assert_eq!(after["suite::test_new"].status, CaseStatus::Pass);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gone_alarms_expire_by_cutoff_and_clear_when_restored() {
        let (dir, db) = temp_db("gone");
        let now = crate::now();
        db.add_gone_alarm(
            "block:a",
            "a",
            "deadbeef",
            "t1 gone",
            &["s::t1".to_string()],
            &[],
            &[],
            None,
            now - 14 * 86400,
        )
        .unwrap();
        assert_eq!(db.list_gone_alarms(now - 14 * 86400).unwrap().len(), 1);
        assert!(db.list_gone_alarms(now + 10).unwrap().is_empty());

        // Restoring `s::t1` as Pass clears the alarm.
        db.resolve_restored_gone_alarms(
            "block:a",
            &[TestCase {
                name: "s::t1".to_string(),
                status: CaseStatus::Pass,
                file: None,
            }],
        )
        .unwrap();
        assert!(db.list_gone_alarms(0).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_state_db_without_losing_rows() {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("aigit-test-migrate-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("state.db");

        // Pre-JUnit schema without `failed_tests`, `failed_files`, `cases_commit`, etc.
        let legacy = rusqlite::Connection::open(&db_path).unwrap();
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
        assert!(blk.failed_files.is_empty());
        assert!(blk.cases_commit.is_none());
        assert!(blk.report_error.is_none());
        assert!(db.list_test_cases("block:a").unwrap().is_empty());
        assert!(db.list_gone_alarms(0).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readonly_open_succeeds_while_writer_holds_write_lock() {
        let (dir, writer) = temp_db("ro-lock");
        writer.set_meta("last_tested", "deadbeef").unwrap();
        writer.conn().execute_batch("BEGIN IMMEDIATE;").unwrap();

        let ro = StateDb::open_if_exists(&dir).unwrap().unwrap();
        assert_eq!(
            ro.get_meta("last_tested").unwrap().as_deref(),
            Some("deadbeef")
        );
        // Query-only connection rejects writes instead of taking a write lock.
        assert!(ro.set_meta("x", "y").is_err());
        drop(ro);
        writer.conn().execute_batch("COMMIT;").unwrap();
        drop(writer);

        // Also succeeds after all writers close and WAL/SHM are cleaned up.
        let ro2 = StateDb::open_if_exists(&dir).unwrap().unwrap();
        assert_eq!(
            ro2.get_meta("last_tested").unwrap().as_deref(),
            Some("deadbeef")
        );
        drop(ro2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
