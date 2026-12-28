//! Delivered agent todos (`tells` table), undelivered desired todos
//! (`held_tells` table), and the `tells.lock` file lock shared between the
//! fast compile worker and the ordinary test worker.

use crate::Result;
use crate::state::StateDb;
use aigit_plugin_kit::fsutil::{self, FileLock};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;
use std::path::Path;

const TELLS_LOCK_FILE: &str = "tells.lock";

/// File lock serializing failure-todo reconciliation across fast and full workers.
pub struct TellsLock {
    _lock: FileLock,
}

impl TellsLock {
    pub fn acquire(state_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(state_dir)?;
        Ok(Self {
            _lock: fsutil::lock_exclusive(&state_dir.join(TELLS_LOCK_FILE))?,
        })
    }
}

/// One delivered failure todo tracked in `state.db`'s `tells` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TellRow {
    pub target_dir: String,
    pub tell_key: String,
    pub content_hash: String,
    pub confirmed_main: String,
    pub block_key: String,
    pub culprit_commit: String,
}

/// One desired failure todo that could not currently be delivered locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldTellRow {
    pub tell_key: String,
    pub block_key: String,
    pub display_name: String,
    pub culprit_commit: String,
    pub culprit_change: Option<String>,
    pub dir: Option<String>,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
}

impl HeldTellRow {
    pub fn is_retryable(&self) -> bool {
        matches!(self.reason.as_str(), "no_agent" | "tell_failed")
    }
}

impl StateDb {
    pub fn lock_tells(&self) -> Result<TellsLock> {
        TellsLock::acquire(&self.db_dir)
    }

    pub fn list_tells(&self) -> Result<Vec<TellRow>> {
        let mut stmt = self.conn().prepare(
            "SELECT target_dir, tell_key, content_hash, confirmed_main, block_key, culprit_commit
             FROM tells ORDER BY target_dir, tell_key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TellRow {
                target_dir: r.get(0)?,
                tell_key: r.get(1)?,
                content_hash: r.get(2)?,
                confirmed_main: r.get(3)?,
                block_key: r.get(4)?,
                culprit_commit: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn upsert_tell(&self, row: &TellRow) -> Result<()> {
        let tx = self.immediate_tx()?;
        tx.execute(
            "INSERT OR REPLACE INTO tells(
                target_dir, tell_key, content_hash, confirmed_main, block_key, culprit_commit
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row.target_dir,
                row.tell_key,
                row.content_hash,
                row.confirmed_main,
                row.block_key,
                row.culprit_commit,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_tell(&self, target_dir: &str, tell_key: &str) -> Result<()> {
        let tx = self.immediate_tx()?;
        tx.execute(
            "DELETE FROM tells WHERE target_dir=?1 AND tell_key=?2",
            params![target_dir, tell_key],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_held_tells(&self) -> Result<Vec<HeldTellRow>> {
        let mut stmt = self.conn().prepare(
            "SELECT tell_key, block_key, display_name, culprit_commit, culprit_change,
                    dir, paths, text, reason, since
             FROM held_tells ORDER BY block_key, tell_key",
        )?;
        let rows = stmt.query_map([], |r| {
            let raw_paths: String = r.get(6)?;
            Ok(HeldTellRow {
                tell_key: r.get(0)?,
                block_key: r.get(1)?,
                display_name: r.get(2)?,
                culprit_commit: r.get(3)?,
                culprit_change: r.get(4)?,
                dir: r.get(5)?,
                paths: serde_json::from_str(&raw_paths).unwrap_or_default(),
                text: r.get(7)?,
                reason: r.get(8)?,
                since: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn has_retryable_held_tells(&self) -> Result<bool> {
        let found: Option<i64> = self
            .conn()
            .query_row(
                "SELECT 1 FROM held_tells WHERE reason IN ('no_agent', 'tell_failed') LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn replace_held_tells(&self, rows: &[HeldTellRow]) -> Result<()> {
        let prev_since: BTreeMap<String, i64> = self
            .list_held_tells()?
            .into_iter()
            .map(|h| (h.tell_key, h.since))
            .collect();
        let tx = self.immediate_tx()?;
        tx.execute("DELETE FROM held_tells", [])?;
        if !rows.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO held_tells(
                    tell_key, block_key, display_name, culprit_commit, culprit_change,
                    dir, paths, text, reason, since
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for row in rows {
                let since = prev_since.get(&row.tell_key).copied().unwrap_or(row.since);
                stmt.execute(params![
                    row.tell_key,
                    row.block_key,
                    row.display_name,
                    row.culprit_commit,
                    row.culprit_change,
                    row.dir,
                    serde_json::to_string(&row.paths)?,
                    row.text,
                    row.reason,
                    since,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
