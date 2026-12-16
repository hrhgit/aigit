//! Persistent storage for `tests_gone` alarms (`gone_alarms` table in `state.db`).

use crate::Result;
use crate::junit::{CaseStatus, TestCase};
use crate::state::StateDb;
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::{BTreeSet, HashSet};

/// Undelivered `tests_gone` author note held for `aigit test status`.
#[derive(Debug, Clone)]
pub struct GoneHeld {
    pub dir: Option<String>,
    pub change: Option<String>,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
}

/// A previously notified `tests_gone` target whose agent note should be cleared
/// once no active `gone_alarms` remain for `(block_key, told_dir)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GoneTarget {
    pub display_name: String,
    pub told_dir: String,
}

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
    pub held: Option<&'a GoneHeld>,
    pub told_dir: Option<&'a str>,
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
    pub held_text: Option<String>,
    pub held_reason: Option<String>,
    pub held_paths: Vec<String>,
    pub held_dir: Option<String>,
    pub held_change: Option<String>,
    pub told_dir: Option<String>,
}

impl StateDb {
    /// Record a new `tests_gone` alarm (and optional undelivered note for `held`)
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
        held: Option<&GoneHeld>,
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
                held,
                told_dir: None,
            },
        )?;
        let _ = prune_expired_gone_alarms_tx(&tx, cutoff)?;
        tx.commit()?;
        Ok(())
    }

    /// List active `tests_gone` alarms created at or after `cutoff`.
    pub fn list_gone_alarms(&self, cutoff: i64) -> Result<Vec<GoneAlarm>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, block_key, display_name, commit_sha, text,
                    gone_tests, skipped_tests, added_tests, created_at,
                    held_text, held_reason, held_paths, held_dir, held_change,
                    told_dir
             FROM gone_alarms
             WHERE created_at >= ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([cutoff], |r| {
            let gone_raw: String = r.get(5)?;
            let skip_raw: String = r.get(6)?;
            let add_raw: String = r.get(7)?;
            let held_paths_raw: String = r.get(11)?;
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
                held_text: r.get(9)?,
                held_reason: r.get(10)?,
                held_paths: serde_json::from_str(&held_paths_raw).unwrap_or_default(),
                held_dir: r.get(12)?,
                held_change: r.get(13)?,
                told_dir: r.get(14)?,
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
    let held_paths = a
        .held
        .map(|h| serde_json::to_string(&h.paths))
        .transpose()?
        .unwrap_or_else(|| "[]".to_string());
    tx.execute(
        "INSERT INTO gone_alarms(
            block_key, display_name, commit_sha, text,
            gone_tests, skipped_tests, added_tests, created_at,
            held_text, held_reason, held_paths, held_dir, held_change,
            told_dir
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            a.block_key,
            a.display_name,
            a.commit_sha,
            a.text,
            serde_json::to_string(a.gone_tests)?,
            serde_json::to_string(a.skipped_tests)?,
            serde_json::to_string(a.added_tests)?,
            a.created_at,
            a.held.map(|h| h.text.as_str()),
            a.held.map(|h| h.reason.as_str()),
            held_paths,
            a.held.and_then(|h| h.dir.as_deref()),
            a.held.and_then(|h| h.change.as_deref()),
            a.told_dir,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn mark_gone_alarm_held_tx(
    tx: &Transaction<'_>,
    alarm_id: i64,
    held: &GoneHeld,
) -> Result<()> {
    tx.execute(
        "UPDATE gone_alarms
            SET told_dir=NULL,
                held_text=?1, held_reason=?2, held_paths=?3, held_dir=?4, held_change=?5
          WHERE id=?6",
        params![
            held.text,
            held.reason,
            serde_json::to_string(&held.paths)?,
            held.dir,
            held.change,
            alarm_id,
        ],
    )?;
    Ok(())
}

/// Return every distinct `(display_name, told_dir)` that had a
/// `tests_gone` note delivered for `block_key` (used before deleting a block).
pub(crate) fn list_block_gone_targets_tx(
    tx: &Transaction<'_>,
    block_key: &str,
) -> Result<Vec<GoneTarget>> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT display_name, told_dir
         FROM gone_alarms WHERE block_key=?1 AND told_dir IS NOT NULL",
    )?;
    let rows = stmt.query_map([block_key], |r| {
        Ok(GoneTarget {
            display_name: r.get(0)?,
            told_dir: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Delete restored `tests_gone` alarms for `block_key` and return every
/// `(display_name, told_dir)` that now has zero remaining alarms for `block_key`.
pub(crate) fn resolve_restored_gone_alarms_tx(
    tx: &Transaction<'_>,
    block_key: &str,
    curr: &[TestCase],
) -> Result<Vec<GoneTarget>> {
    let passing: HashSet<&str> = curr
        .iter()
        .filter(|c| c.status == CaseStatus::Pass)
        .map(|c| c.name.as_str())
        .collect();
    let mut stmt = tx.prepare(
        "SELECT id, display_name, gone_tests, skipped_tests, told_dir
         FROM gone_alarms WHERE block_key=?1",
    )?;
    let mut to_remove = Vec::new();
    let mut candidates = BTreeSet::new();
    let mut rows = stmt.query([block_key])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let display_name: String = r.get(1)?;
        let gone: Vec<String> = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default();
        let skipped: Vec<String> =
            serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
        let told_dir: Option<String> = r.get(4)?;
        if (!gone.is_empty() || !skipped.is_empty())
            && gone
                .iter()
                .chain(&skipped)
                .all(|t| passing.contains(t.as_str()))
        {
            to_remove.push(id);
            if let Some(dir) = told_dir {
                candidates.insert(GoneTarget {
                    display_name,
                    told_dir: dir,
                });
            }
        }
    }
    drop(rows);
    drop(stmt);
    for id in to_remove {
        tx.execute("DELETE FROM gone_alarms WHERE id=?1", [id])?;
    }
    filter_cleared_gone_targets(
        tx,
        candidates
            .into_iter()
            .map(|t| (block_key.to_string(), t))
            .collect(),
    )
}

/// Delete expired `tests_gone` alarms (`created_at < cutoff`) and return every
/// `(display_name, told_dir)` that now has zero remaining alarms for its block.
pub(crate) fn prune_expired_gone_alarms_tx(
    tx: &Transaction<'_>,
    cutoff: i64,
) -> Result<Vec<GoneTarget>> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT block_key, display_name, told_dir
         FROM gone_alarms WHERE created_at < ?1 AND told_dir IS NOT NULL",
    )?;
    let candidates = stmt
        .query_map([cutoff], |r| {
            Ok((
                r.get::<_, String>(0)?,
                GoneTarget {
                    display_name: r.get(1)?,
                    told_dir: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    tx.execute("DELETE FROM gone_alarms WHERE created_at < ?1", [cutoff])?;
    filter_cleared_gone_targets(tx, candidates)
}

pub(crate) fn remove_gone_alarms_tx(
    tx: &Transaction<'_>,
    removed: &[i64],
) -> Result<Vec<GoneTarget>> {
    let mut targets = BTreeSet::new();
    for id in removed {
        let dir = tx.query_row(
            "DELETE FROM gone_alarms WHERE id=?1 RETURNING block_key, display_name, told_dir",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )?;
        if let (key, display_name, Some(told_dir)) = dir {
            targets.insert((
                key,
                GoneTarget {
                    display_name,
                    told_dir,
                },
            ));
        }
    }
    filter_cleared_gone_targets(tx, targets.into_iter().collect())
}

fn filter_cleared_gone_targets(
    tx: &Transaction<'_>,
    candidates: Vec<(String, GoneTarget)>,
) -> Result<Vec<GoneTarget>> {
    let mut out = Vec::new();
    for (block_key, target) in candidates {
        let still_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM gone_alarms WHERE block_key=?1 AND told_dir=?2 LIMIT 1",
                params![block_key, target.told_dir],
                |r| r.get(0),
            )
            .optional()?;
        if still_exists.is_none() {
            out.push(target);
        }
    }
    Ok(out)
}
