//! Persistent storage for `tests_gone` alarms (`gone_alarms` table in `state.db`).

use crate::Result;
use crate::junit::{CaseStatus, TestCase};
use crate::state::StateDb;
use rusqlite::{Transaction, params};
use std::collections::HashSet;

/// Parameters for inserting a new row into `gone_alarms`.
pub struct NewGoneAlarm<'a> {
    pub created_at: i64,
    pub block_key: &'a str,
    pub display_name: &'a str,
    pub commit_sha: &'a str,
    pub text: &'a str,
    pub gone_tests: &'a [String],
    pub skipped_tests: &'a [String],
    pub added_tests: &'a [String],
    pub paths: &'a [String],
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
    pub paths: Vec<String>,
}

impl StateDb {
    /// Record a new `tests_gone` alarm
    /// and prune expired alarms older than `cutoff`.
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
        paths: &[String],
        cutoff: i64,
    ) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        add_gone_alarm_tx(
            &tx,
            &NewGoneAlarm {
                created_at: crate::now(),
                block_key,
                display_name,
                commit_sha,
                text,
                gone_tests,
                skipped_tests,
                added_tests,
                paths,
            },
        )?;
        prune_expired_gone_alarms_tx(&tx, cutoff)?;
        tx.commit()?;
        Ok(())
    }

    /// List active `tests_gone` alarms created at or after `cutoff`.
    pub fn list_gone_alarms(&self, cutoff: i64) -> Result<Vec<GoneAlarm>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, block_key, display_name, commit_sha, text,
                    gone_tests, skipped_tests, added_tests, created_at,
                    paths
             FROM gone_alarms
             WHERE created_at >= ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([cutoff], |r| {
            let gone_raw: String = r.get(5)?;
            let skip_raw: String = r.get(6)?;
            let add_raw: String = r.get(7)?;
            let paths_raw: String = r.get(9)?;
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
                paths: serde_json::from_str(&paths_raw).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Delete any `tests_gone` alarms for `block_key` whose disappeared/skipped
    /// tests are all passing again in `curr`.
    pub fn resolve_restored_gone_alarms(&self, block_key: &str, curr: &[TestCase]) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        resolve_restored_gone_alarms_tx(&tx, block_key, curr)?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn add_gone_alarm_tx(tx: &Transaction<'_>, a: &NewGoneAlarm<'_>) -> Result<i64> {
    tx.execute(
        "INSERT INTO gone_alarms(
            block_key, display_name, commit_sha, text,
            gone_tests, skipped_tests, added_tests, created_at,
            paths) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            a.block_key,
            a.display_name,
            a.commit_sha,
            a.text,
            serde_json::to_string(a.gone_tests)?,
            serde_json::to_string(a.skipped_tests)?,
            serde_json::to_string(a.added_tests)?,
            a.created_at,
            serde_json::to_string(a.paths)?,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn resolve_restored_gone_alarms_tx(
    tx: &Transaction<'_>,
    block_key: &str,
    curr: &[TestCase],
) -> Result<()> {
    let passing: HashSet<&str> = curr
        .iter()
        .filter(|c| c.status == CaseStatus::Pass)
        .map(|c| c.name.as_str())
        .collect();
    let mut stmt = tx.prepare(
        "SELECT id, gone_tests, skipped_tests
         FROM gone_alarms WHERE block_key=?1",
    )?;
    let mut to_remove = Vec::new();
    let mut rows = stmt.query([block_key])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let gone: Vec<String> = serde_json::from_str(&r.get::<_, String>(1)?)?;
        let skipped: Vec<String> = serde_json::from_str(&r.get::<_, String>(2)?)?;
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
        tx.execute("DELETE FROM gone_alarms WHERE id=?1", [id])?;
    }
    Ok(())
}
pub(crate) fn prune_expired_gone_alarms_tx(tx: &Transaction<'_>, cutoff: i64) -> Result<()> {
    tx.execute("DELETE FROM gone_alarms WHERE created_at < ?1", [cutoff])?;
    Ok(())
}
pub(crate) fn remove_gone_alarms_tx(tx: &Transaction<'_>, removed: &[i64]) -> Result<()> {
    for id in removed {
        tx.execute("DELETE FROM gone_alarms WHERE id=?1", [id])?;
    }
    Ok(())
}
