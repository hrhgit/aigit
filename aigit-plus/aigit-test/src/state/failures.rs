//! Per-item failure rows (`failures` table) shared by fast compile and full suite.

use crate::Result;
use crate::config::Config;
use crate::git::Repo;
use crate::item::Item;
use crate::junit::full_case_name;
use crate::state::StateDb;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// One failing item tracked in `state.db`'s `failures` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureRow {
    /// `"fast"` or `"full"`.
    pub source: String,
    pub block_key: String,
    pub item_key: String,
    pub item: Item,
    /// `"failing"`, `"flaky"`, `"unresolved"`, or `"pending"`.
    pub state: String,
    pub since_commit: String,
    pub last_good_commit: Option<String>,
    pub culprit_commit: Option<String>,
    pub culprit_change: Option<String>,
    pub culprit_dir: Option<String>,
    pub culprit_external: bool,
    pub candidates: Vec<String>,
    pub searched: bool,
    pub updated_at: i64,
}

/// Legacy single-value block summary fields derived directly from `failures`
/// (never duplicated in `block_state`). When a block has multiple culprits,
/// single-value fields belong to the earliest culprit commit.
#[derive(Debug, Clone, Default)]
pub struct DerivedFailureSummary {
    pub culprit_commit: Option<String>,
    pub culprit_change: Option<String>,
    pub culprit_dir: Option<String>,
    pub culprit_external: bool,
    pub failed_tests: Vec<String>,
    pub failed_files: Vec<String>,
}

/// Pick the failure row with the earliest `culprit_commit` (preferring git
/// ancestry when `repo` is available, falling back to `updated_at` / commit SHA).
pub(crate) fn earliest_culprit<'a>(
    repo: Option<&Repo>,
    rows: &'a [FailureRow],
) -> Option<&'a FailureRow> {
    let mut best: Option<&'a FailureRow> = None;
    for row in rows {
        let Some(c) = row.culprit_commit.as_deref() else {
            continue;
        };
        let replace = match best {
            None => true,
            Some(cur) => {
                let cur_c = cur.culprit_commit.as_deref().unwrap_or("");
                if cur_c == c {
                    false
                } else if let Some(r) = repo {
                    if r.is_ancestor(c, cur_c).unwrap_or(false) {
                        true
                    } else if r.is_ancestor(cur_c, c).unwrap_or(false) {
                        false
                    } else {
                        (row.updated_at, c) < (cur.updated_at, cur_c)
                    }
                } else {
                    (row.updated_at, c) < (cur.updated_at, cur_c)
                }
            }
        };
        if replace {
            best = Some(row);
        }
    }
    best
}

/// Derive block-level single-value culprit and failed test/file lists from `rows`.
pub(crate) fn derive_block_summary(
    repo: Option<&Repo>,
    rows: &[FailureRow],
) -> DerivedFailureSummary {
    let mut out = DerivedFailureSummary::default();
    if let Some(first) = earliest_culprit(repo, rows) {
        out.culprit_commit = first.culprit_commit.clone();
        out.culprit_change = first.culprit_change.clone();
        out.culprit_dir = first.culprit_dir.clone();
        out.culprit_external = first.culprit_external;
    }
    let mut tests = BTreeSet::new();
    let mut files = BTreeSet::new();
    for row in rows {
        if row.state == "flaky" {
            continue;
        }
        if let Item::Test { class, name, file } = &row.item {
            tests.insert(full_case_name(class, name));
            if let Some(f) = file {
                files.insert(f.clone());
            }
        }
    }
    out.failed_tests = tests.into_iter().collect();
    out.failed_files = files.into_iter().collect();
    out
}

const FAILURE_COLUMNS: &str = "source, block_key, item_key, item_json, state, since_commit, \
    last_good_commit, culprit_commit, culprit_change, culprit_dir, culprit_external, \
    candidates, searched, updated_at";

pub(crate) fn failure_rows(db: &Connection) -> Result<Vec<FailureRow>> {
    let sql =
        format!("SELECT {FAILURE_COLUMNS} FROM failures ORDER BY block_key, source, item_key");
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_failure)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

impl StateDb {
    pub fn list_failures(&self) -> Result<Vec<FailureRow>> {
        failure_rows(self.conn())
    }
    pub fn list_block_failures(&self, block_key: &str) -> Result<Vec<FailureRow>> {
        let sql = format!(
            "SELECT {FAILURE_COLUMNS} FROM failures WHERE block_key=?1 ORDER BY source, item_key"
        );
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map([block_key], row_to_failure)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn has_pending_failures(&self, block_key: &str) -> Result<bool> {
        let found: Option<i64> = self
            .conn()
            .query_row(
                "SELECT 1 FROM failures WHERE block_key=?1 AND searched=0 LIMIT 1",
                [block_key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn any_pending_full_failures(&self, config: &Config) -> Result<bool> {
        let mut stmt = self.conn().prepare(
            "SELECT DISTINCT block_key FROM failures WHERE source='full' AND searched=0",
        )?;
        let keys: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(keys.iter().any(|k| config.has_unit_key(k)))
    }

    pub fn any_pending_fast_failures(&self, config: &Config) -> Result<bool> {
        let mut stmt = self.conn().prepare(
            "SELECT DISTINCT block_key FROM failures WHERE source='fast' AND searched=0",
        )?;
        let keys: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(keys.iter().any(|k| config.has_fast_command(k)))
    }

    pub(crate) fn replace_source_failures(
        &self,
        repo: &Repo,
        source: &str,
        block_key: &str,
        rows: &[FailureRow],
    ) -> Result<()> {
        let subscribers = crate::changed::subscribers(repo)?;
        let tx = self.immediate_tx()?;
        let watch = crate::changed::Watch::start(subscribers, &tx)?;
        replace_source_failures_tx(&tx, source, block_key, rows)?;
        let plugins = watch.finish(&tx)?;
        tx.commit()?;
        crate::changed::notify(repo, plugins);
        Ok(())
    }
}

pub(crate) fn clear_source_failures_tx(
    tx: &Transaction<'_>,
    source: &str,
    block_key: &str,
) -> Result<()> {
    tx.execute(
        "DELETE FROM failures WHERE source=?1 AND block_key=?2",
        params![source, block_key],
    )?;
    Ok(())
}

pub(crate) fn replace_source_failures_tx(
    tx: &Transaction<'_>,
    source: &str,
    block_key: &str,
    rows: &[FailureRow],
) -> Result<()> {
    clear_source_failures_tx(tx, source, block_key)?;
    if rows.is_empty() {
        return Ok(());
    }
    let marks = (1..=14)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("INSERT OR REPLACE INTO failures({FAILURE_COLUMNS}) VALUES({marks})");
    let mut stmt = tx.prepare(&sql)?;
    for row in rows {
        stmt.execute(params![
            source,
            block_key,
            row.item_key,
            serde_json::to_string(&row.item)?,
            row.state,
            row.since_commit,
            row.last_good_commit,
            row.culprit_commit,
            row.culprit_change,
            row.culprit_dir,
            i64::from(row.culprit_external),
            serde_json::to_string(&row.candidates)?,
            i64::from(row.searched),
            row.updated_at,
        ])?;
    }
    Ok(())
}

fn row_to_failure(r: &rusqlite::Row<'_>) -> rusqlite::Result<FailureRow> {
    let raw_item: String = r.get(3)?;
    let raw_cands: String = r.get(11)?;
    let item: Item = serde_json::from_str(&raw_item).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(FailureRow {
        source: r.get(0)?,
        block_key: r.get(1)?,
        item_key: r.get(2)?,
        item,
        state: r.get(4)?,
        since_commit: r.get(5)?,
        last_good_commit: r.get(6)?,
        culprit_commit: r.get(7)?,
        culprit_change: r.get(8)?,
        culprit_dir: r.get(9)?,
        culprit_external: r.get::<_, i64>(10)? != 0,
        candidates: serde_json::from_str(&raw_cands).unwrap_or_default(),
        searched: r.get::<_, i64>(12)? != 0,
        updated_at: r.get(13)?,
    })
}
