//! Per-test-case baseline persistence and `tests_gone` alarm storage in `state.db`.
//!
//! Designed for blocks with thousands of individual test cases:
//! - `test_cases` is a `WITHOUT ROWID` table clustered by `(block_key, test_name)`,
//!   so reading one block's baseline is a single sequential range scan.
//! - Updating a block's baseline computes the exact diff in memory and writes ONLY
//!   inserted, changed, or removed rows inside one transaction (zero writes when
//!   nothing changed).

use crate::Result;
use crate::junit::{CaseStatus, TestCase};
use crate::state::StateDb;
use rusqlite::params;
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

/// One persisted `tests_gone` alarm in `gone_alarms`.
#[derive(Debug, Clone)]
pub struct GoneAlarm {
    pub id: i64,
    pub block_key: String,
    pub display_name: String,
    pub commit_sha: String,
    pub text: String,
    pub gone_tests: Vec<String>,
    pub skipped_tests: Vec<String>,
    pub added_tests: Vec<String>,
    pub created_at: i64,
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
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        if !to_delete.is_empty() {
            let mut del =
                tx.prepare("DELETE FROM test_cases WHERE block_key=?1 AND test_name=?2")?;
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
        tx.commit()?;
        Ok(stats)
    }

    /// Record a new `tests_gone` alarm and prune expired alarms older than `cutoff`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_gone_alarm(
        &self,
        block_key: &str,
        display_name: &str,
        commit_sha: &str,
        text: &str,
        gone_tests: &[String],
        skipped_tests: &[String],
        added_tests: &[String],
        cutoff: i64,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO gone_alarms(
                block_key, display_name, commit_sha, text,
                gone_tests, skipped_tests, added_tests, created_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                block_key,
                display_name,
                commit_sha,
                text,
                serde_json::to_string(gone_tests)?,
                serde_json::to_string(skipped_tests)?,
                serde_json::to_string(added_tests)?,
                crate::now(),
            ],
        )?;
        let _ = self
            .conn()
            .execute("DELETE FROM gone_alarms WHERE created_at < ?1", [cutoff]);
        Ok(())
    }

    /// List active `tests_gone` alarms created at or after `cutoff`.
    pub fn list_gone_alarms(&self, cutoff: i64) -> Result<Vec<GoneAlarm>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, block_key, display_name, commit_sha, text,
                    gone_tests, skipped_tests, added_tests, created_at
             FROM gone_alarms
             WHERE created_at >= ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([cutoff], |r| {
            let gone_raw: String = r.get(5)?;
            let skip_raw: String = r.get(6)?;
            let add_raw: String = r.get(7)?;
            Ok(GoneAlarm {
                id: r.get(0)?,
                block_key: r.get(1)?,
                display_name: r.get(2)?,
                commit_sha: r.get(3)?,
                text: r.get(4)?,
                gone_tests: serde_json::from_str(&gone_raw).unwrap_or_default(),
                skipped_tests: serde_json::from_str(&skip_raw).unwrap_or_default(),
                added_tests: serde_json::from_str(&add_raw).unwrap_or_default(),
                created_at: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Delete any `tests_gone` alarms for `block_key` whose disappeared/skipped
    /// tests are all passing again in `curr`.
    pub fn resolve_restored_gone_alarms(&self, block_key: &str, curr: &[TestCase]) -> Result<()> {
        let passing: HashSet<&str> = curr
            .iter()
            .filter(|c| c.status == CaseStatus::Pass)
            .map(|c| c.name.as_str())
            .collect();
        let mut stmt = self
            .conn()
            .prepare("SELECT id, gone_tests, skipped_tests FROM gone_alarms WHERE block_key=?1")?;
        let mut to_remove = Vec::new();
        let mut rows = stmt.query([block_key])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let gone: Vec<String> =
                serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default();
            let skipped: Vec<String> =
                serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default();
            if (!gone.is_empty() || !skipped.is_empty())
                && gone
                    .iter()
                    .chain(&skipped)
                    .all(|t| passing.contains(t.as_str()))
            {
                to_remove.push(id);
            }
        }
        drop(rows);
        drop(stmt);
        for id in to_remove {
            self.conn()
                .execute("DELETE FROM gone_alarms WHERE id=?1", [id])?;
        }
        Ok(())
    }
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
}
