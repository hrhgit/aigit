//! Queries over `origins` and transitional migration of legacy CLI `meta["dir:*"]` rows.
//! Kept as named kernel methods so CLI never touches `Store.db` directly.
//! (Note: upcoming `wdfixk` will replace these origin queries with explicit attachment state.)
use super::Store;
use super::db::{now, one, rows};
use crate::error::Result;

/// An open change that originated from a work directory on this machine.
pub struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

impl Store {
    /// Open changes originating from work directories on `machine`, joined with `changes`.
    pub fn open_local_origins(&self, machine: &str) -> Result<Vec<LocalOrigin>> {
        let sql = "SELECT o.change_id,
                          json_extract(o.dir, '$.git_dir'),
                          json_extract(o.dir, '$.id')
                   FROM changes c
                   JOIN origins o ON o.change_id = c.id
                   WHERE c.state = 'open'
                     AND json_extract(o.dir, '$.machine') = ?1
                     AND json_extract(o.dir, '$.git_dir') IS NOT NULL
                   ORDER BY o.change_id";
        Ok(
            rows::<(String, String, Option<String>)>(&self.db, sql, [machine])?
                .into_iter()
                .map(|(change, git_dir, id)| LocalOrigin {
                    change,
                    git_dir,
                    id,
                })
                .collect(),
        )
    }

    /// Open changes originating from `dir_id` on `machine` that have never been
    /// closed (nor reopened by a revert).
    pub fn unclosed_dir_changes(&self, machine: &str, dir_id: &str) -> Result<Vec<String>> {
        let sql = "SELECT c.id
                   FROM changes c
                   JOIN origins o ON o.change_id = c.id
                   WHERE c.state = 'open'
                     AND json_extract(o.dir, '$.machine') = ?1
                     AND json_extract(o.dir, '$.id') = ?2
                     AND NOT EXISTS (
                       SELECT 1 FROM events e
                       WHERE e.change_id = c.id
                         AND (e.kind = 'closed'
                              OR (e.kind = 'reverted' AND json_extract(e.data, '$.reopened') = 1))
                     )
                   ORDER BY c.id";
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

    /// Transitional compat: persist migrated `(change, dir_json)` origins and
    /// remove legacy `meta["dir:*"]` rows in one transaction.
    /// Delete when `FORMAT` (`store/mod.rs`) is next raised.
    pub fn apply_legacy_dir_origins(&self, prepared: &[(String, String)]) -> Result<()> {
        self.write(|db| {
            let at = now();
            for (change, dir) in prepared {
                if one::<i64>(db, "SELECT 1 FROM changes WHERE id=?1", [change])?.is_none() {
                    continue;
                }
                db.execute(
                    "INSERT OR IGNORE INTO origins(change_id, dir, time) VALUES(?1, ?2, ?3)",
                    (change, dir, at),
                )?;
            }
            db.execute("DELETE FROM meta WHERE key >= 'dir:' AND key < 'dir;'", [])?;
            Ok(())
        })
    }
}
