//! Which work directories are at work on which changes (`origins.attached`),
//! and transitional migration of legacy CLI `meta["dir:*"]` rows. Kept as
//! named kernel methods so the CLI never touches `Store.db` directly.
//!
//! One record says it: `publish` with a `dir` attaches the change to that
//! directory, and closing the change detaches it in the same write. A change
//! a revert opens again stays detached until a directory publishes it again.
//! A power cut loses a publish or a close whole, its `attached` with it, so
//! what is read here always agrees with `changes` and `versions`.
use super::Store;
use super::db::{now, one, rows};
use crate::error::Result;
use crate::queue;
use rusqlite::params;

/// A change a work directory on this machine is at work on.
pub struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

impl Store {
    /// The changes the work directories on `machine` are at work on, but for
    /// those with a landing on its way (that landing says how they end).
    pub fn attached_on(&self, machine: &str) -> Result<Vec<LocalOrigin>> {
        let sql = format!(
            "SELECT o.change_id, o.git_dir, o.dir_id FROM origins o
             WHERE o.attached=1 AND o.machine=?1 AND o.git_dir IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM queue q WHERE q.change_id=o.change_id
                               AND q.kind='land' AND q.state IN {})
             ORDER BY o.change_id",
            queue::listed(queue::IN_LINE)
        );
        Ok(
            rows::<(String, String, Option<String>)>(&self.db, &sql, [machine])?
                .into_iter()
                .map(|(change, git_dir, id)| LocalOrigin {
                    change,
                    git_dir,
                    id,
                })
                .collect(),
        )
    }

    /// The changes the work directory with `dir_id` on `machine` is at work on.
    pub fn attached_to(&self, machine: &str, dir_id: &str) -> Result<Vec<String>> {
        let sql = "SELECT change_id FROM origins
                   WHERE attached=1 AND machine=?1 AND dir_id=?2 LIMIT 2";
        Ok(rows::<(String,)>(&self.db, sql, [machine, dir_id])?
            .into_iter()
            .map(|(id,)| id)
            .collect())
    }

    /// Transitional compat: read legacy `meta["dir:<change>"]` rows written by older CLIs.
    /// Delete when `FORMAT` (`store/mod.rs`) is next raised.
    pub fn legacy_dir_metas(&self) -> Result<Vec<(String, String)>> {
        rows::<(String, String)>(
            &self.db,
            "SELECT key, value FROM meta WHERE key >= 'dir:' AND key < 'dir;' ORDER BY key",
            [],
        )
    }

    /// Transitional compat: persist migrated origins and remove the legacy
    /// `meta["dir:*"]` rows they came from, in one transaction. A change still
    /// open is taken to be attached, as older CLIs took it.
    /// Delete when `FORMAT` (`store/mod.rs`) is next raised.
    pub fn apply_legacy_dir_origins(&self, prepared: &[LegacyOrigin]) -> Result<()> {
        self.write(|db| {
            let at = now();
            for o in prepared {
                db.execute("DELETE FROM meta WHERE key=?1", [&o.key])?;
                let state: Option<String> =
                    one(db, "SELECT state FROM changes WHERE id=?1", [&o.change])?;
                let Some(state) = state else {
                    continue;
                };
                db.execute(
                    "INSERT OR IGNORE INTO origins(change_id, dir, time, machine, dir_id, git_dir, attached)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        o.change,
                        o.dir,
                        at,
                        o.machine,
                        o.id,
                        o.git_dir,
                        i64::from(state == "open")
                    ],
                )?;
            }
            Ok(())
        })
    }
}

/// Transitional compat: one legacy `meta["dir:<change>"]` row, worked out.
/// Delete when `FORMAT` (`store/mod.rs`) is next raised.
pub struct LegacyOrigin {
    pub key: String,
    pub change: String,
    pub dir: String,
    pub machine: String,
    pub git_dir: String,
    pub id: Option<String>,
}
