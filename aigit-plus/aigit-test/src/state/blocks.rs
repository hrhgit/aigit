//! Per-block state (`block_state` table) and `not_run` alarm metadata.

use crate::Result;
use crate::state::StateDb;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const META_NOT_RUN: &str = "not_run";

/// The columns of `block_state`, in the order `row_to_block` reads them.
const BLOCK_COLUMNS: &str = "block_key, display_name, last_passed_commit, last_tested_commit, \
    state, first_failed_commit, last_good_commit, culprit_commit, culprit_change, culprit_dir, \
    culprit_external, told_dir, subsequent_failures, timed_out, output_tail, alarm_text, \
    alarm_since, held_text, held_reason, held_paths, held_since, updated_at, \
    failed_tests, report_error, report_error_since, failed_files, cases_commit, read_set_at";

/// One block whose test command could not start (exit 126/127 or spawn failure).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotRunRecord {
    pub block_key: String,
    pub block: String,
    pub command: String,
    pub reason: String,
    pub since: i64,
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

impl StateDb {
    pub fn get_block(&self, block_key: &str) -> Result<Option<BlockRecord>> {
        let sql = format!("SELECT {BLOCK_COLUMNS} FROM block_state WHERE block_key=?1");
        Ok(self
            .conn()
            .query_row(&sql, [block_key], row_to_block)
            .optional()?)
    }

    pub fn list_blocks(&self) -> Result<Vec<BlockRecord>> {
        let sql =
            format!("SELECT {BLOCK_COLUMNS} FROM block_state ORDER BY display_name, block_key");
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map([], row_to_block)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn upsert_block(&self, b: &BlockRecord) -> Result<()> {
        let tx = self.immediate_tx()?;
        upsert_block_tx(&tx, b)?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_not_run(&self) -> Result<BTreeMap<String, NotRunRecord>> {
        let raw = self.get_meta(META_NOT_RUN)?;
        Ok(raw
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default())
    }
}

pub(crate) fn update_not_run_tx(
    tx: &Transaction<'_>,
    added: &BTreeMap<String, NotRunRecord>,
    cleared: &BTreeSet<String>,
    pruned: &[String],
) -> Result<()> {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM meta WHERE key=?1", [META_NOT_RUN], |r| {
            r.get(0)
        })
        .optional()?;
    let mut map: BTreeMap<String, NotRunRecord> = raw
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    for key in cleared {
        map.remove(key);
    }
    for key in pruned {
        map.remove(key);
    }
    for (key, rec) in added {
        let since = map.get(key).map(|old| old.since).unwrap_or(rec.since);
        let mut next = rec.clone();
        next.since = since;
        map.insert(key.clone(), next);
    }
    if map.is_empty() {
        tx.execute("DELETE FROM meta WHERE key=?1", [META_NOT_RUN])?;
    } else {
        crate::state::set_meta_tx(tx, META_NOT_RUN, &serde_json::to_string(&map)?)?;
    }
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
