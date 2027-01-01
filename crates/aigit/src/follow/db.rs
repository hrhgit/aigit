//! Rebuildable scheduling hints. No transaction spans a Git or callback operation.
use crate::center::{CliDb, db_err, is_missing_table, set_in};
use aigit_core::error::Result;
use aigit_core::names;
use rusqlite::{Connection, OptionalExtension, params};

// Only an external request for new work invalidates a dispatch at the same
// main. Completing tickets or making progress on inventory must not do so.
const LAST_WAKE: &str = "follow_wake";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS follow_target(
    id INTEGER PRIMARY KEY CHECK(id=1), epoch TEXT NOT NULL,
    round INTEGER NOT NULL, main TEXT NOT NULL, config TEXT NOT NULL,
    inventory_round INTEGER NOT NULL DEFAULT 0,
    inventory_issues INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS follow_dir(
    dir_id TEXT PRIMARY KEY, gitdir BLOB NOT NULL, checked INTEGER NOT NULL DEFAULT 0,
    poke TEXT, reason TEXT, dependency BLOB, wait_id TEXT);
CREATE INDEX IF NOT EXISTS follow_behind ON follow_dir(checked, dir_id) WHERE poke IS NULL;
CREATE INDEX IF NOT EXISTS follow_poked ON follow_dir(checked, dir_id) WHERE poke IS NOT NULL;
CREATE INDEX IF NOT EXISTS follow_waiting ON follow_dir(wait_id) WHERE reason='busy';";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    epoch: String,
    pub round: i64,
    pub main: String,
    pub config: String,
    pub inventory_round: i64,
    pub inventory_issues: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Ticket {
    pub id: String,
    pub gitdir: Vec<u8>,
    checked: i64,
    poke: Option<String>,
    wait_id: Option<String>,
}

impl Ticket {
    pub(super) fn requested(&self) -> bool {
        self.poke.is_some()
    }
}

/// Advance each index separately. A worker can request another page while a
/// sibling is still processing a previous row, without claiming either row.
#[derive(Default)]
pub(super) struct Cursor {
    poked: (i64, String),
    behind: (i64, String),
}

fn is_missing_schema(e: &rusqlite::Error) -> bool {
    is_missing_table(e)
        || matches!(
            e,
            rusqlite::Error::SqliteFailure(_, Some(msg)) if msg.contains("no such column")
        )
}

fn read_target(db: &Connection) -> Result<Option<Target>> {
    let result = db
        .query_row(
            "SELECT epoch,round,main,config,inventory_round,inventory_issues
             FROM follow_target WHERE id=1
             AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='follow_dir')",
            [],
            |r| {
                Ok(Target {
                    epoch: r.get(0)?,
                    round: r.get(1)?,
                    main: r.get(2)?,
                    config: r.get(3)?,
                    inventory_round: r.get(4)?,
                    inventory_issues: r.get::<_, i64>(5)? != 0,
                })
            },
        )
        .optional();
    match result {
        Err(e) if is_missing_schema(&e) => Ok(None),
        other => other.map_err(db_err),
    }
}

impl CliDb {
    pub(crate) fn follow_wake(&self) -> Result<Option<String>> {
        self.get(LAST_WAKE)
    }

    pub(super) fn follow_target(&self) -> Result<Option<Target>> {
        Ok(self.with_read(read_target)?.flatten())
    }

    /// Read the old target *before* sampling Git. An older observer cannot
    /// publish over a newer one. A lost target invalidates every previous ticket.
    pub(super) fn publish_target(
        &self,
        old: Option<&Target>,
        main: &str,
        config: &str,
    ) -> Result<Option<Target>> {
        if let Some(t) = old
            && t.main == main
            && t.config == config
        {
            return Ok(Some(t.clone()));
        }
        self.write(|db| {
            if read_target(db)?.as_ref() != old {
                return Ok(None);
            }
            if old.is_none() {
                db.execute("DROP TABLE IF EXISTS follow_target", [])
                    .map_err(db_err)?;
                db.execute_batch(SCHEMA).map_err(db_err)?;
                db.execute(
                    "UPDATE follow_dir SET checked=0, reason=NULL, dependency=NULL, wait_id=NULL",
                    [],
                )
                .map_err(db_err)?;
                db.execute(
                    "INSERT INTO follow_target(id,epoch,round,main,config) VALUES(1,?1,1,?2,?3)",
                    params![names::new_id()?, main, config],
                )
                .map_err(db_err)?;
            } else {
                db.execute(
                    "UPDATE follow_target SET round=round+1, main=?1, config=?2 WHERE id=1",
                    [main, config],
                )
                .map_err(db_err)?;
            }
            read_target(db)
        })
    }

    /// A connection is visible even if another process is partway through
    /// discovery. Never clear a request on behalf of a scanner.
    pub(super) fn poke_follow_dir(&self, id: &str, gitdir: &[u8]) -> Result<()> {
        let poke = names::new_id()?;
        self.write(|db| {
            if read_target(db)?.is_none() {
                db.execute("DROP TABLE IF EXISTS follow_target", [])
                    .map_err(db_err)?;
                db.execute_batch(SCHEMA).map_err(db_err)?;
            }
            db.execute(
                "INSERT INTO follow_dir(dir_id,gitdir,poke) VALUES(?1,?2,?3)
                ON CONFLICT(dir_id) DO UPDATE SET poke=excluded.poke,gitdir=excluded.gitdir",
                params![id, gitdir, poke],
            )
            .map_err(db_err)?;
            set_in(db, LAST_WAKE, &poke)
        })
    }

    pub(super) fn all_follow_dirs(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let rows = self.with_read(|db| {
            let mut stmt = db
                .prepare_cached("SELECT dir_id,gitdir FROM follow_dir WHERE poke IS NULL")
                .map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Directories checked on `target.round` that still carry a deferral reason
    /// (`held`, `blocked`, `busy`, `deferred`, `identity`, `unavailable`, `error`).
    pub(super) fn deferred_dirs(&self, target: &Target) -> Result<Vec<(String, Vec<u8>, String)>> {
        let rows = self.with_read(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT dir_id,gitdir,reason FROM follow_dir
                     WHERE checked=?1 AND poke IS NULL AND reason IS NOT NULL",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([target.round], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// Record a freshly connected directory whose HEAD already matches `main`
    /// without waking the background runner; if `follow_target` has already
    /// moved ahead of `head`, poke the directory instead.
    pub(super) fn record_connected(&self, id: &str, gitdir: &[u8], head: &str) -> Result<()> {
        let poke = names::new_id()?;
        self.write(|db| {
            let Some(target) = read_target(db)? else {
                return Ok(());
            };
            if target.main == head {
                db.execute(
                    "INSERT INTO follow_dir(dir_id,gitdir,checked) VALUES(?1,?2,?3)
                    ON CONFLICT(dir_id) DO UPDATE SET gitdir=excluded.gitdir,
                    checked=CASE WHEN poke IS NULL AND reason IS NULL
                        THEN MAX(checked, excluded.checked) ELSE checked END",
                    params![id, gitdir, target.round],
                )
                .map_err(db_err)?;
            } else {
                db.execute(
                    "INSERT INTO follow_dir(dir_id,gitdir,poke) VALUES(?1,?2,?3)
                    ON CONFLICT(dir_id) DO UPDATE SET poke=excluded.poke,gitdir=excluded.gitdir",
                    params![id, gitdir, poke],
                )
                .map_err(db_err)?;
                set_in(db, LAST_WAKE, &poke)?;
            }
            Ok(())
        })
    }

    #[cfg(test)]
    pub(super) fn inventory(
        &self,
        target: &Target,
        dirs: &[(String, Vec<u8>, bool)],
    ) -> Result<bool> {
        self.inventory_with(target, dirs, &[], false)
    }

    pub(super) fn inventory_with(
        &self,
        target: &Target,
        dirs: &[(String, Vec<u8>, bool)],
        prune: &[(String, Vec<u8>)],
        has_issues: bool,
    ) -> Result<bool> {
        self.write(|db| {
            if read_target(db)?.as_ref() != Some(target) {
                return Ok(false);
            }
            let mut insert = db
                .prepare_cached(
                    "INSERT INTO follow_dir(dir_id,gitdir) VALUES(?1,?2)
                ON CONFLICT(dir_id) DO UPDATE SET gitdir=excluded.gitdir, checked=0,
                wait_id=NULL, reason=NULL, dependency=NULL
                WHERE gitdir<>excluded.gitdir AND poke IS NULL",
                )
                .map_err(db_err)?;
            let mut retry = db
                .prepare_cached(
                    "UPDATE follow_dir SET poke=?1 WHERE dir_id=?2 AND checked=?3 AND poke IS NULL",
                )
                .map_err(db_err)?;
            for (id, path, recheck) in dirs {
                insert.execute(params![id, path]).map_err(db_err)?;
                if *recheck {
                    retry
                        .execute(params![names::new_id()?, id, target.round])
                        .map_err(db_err)?;
                }
            }
            if !prune.is_empty() {
                let mut remove = db
                    .prepare_cached(
                        "DELETE FROM follow_dir WHERE dir_id=?1 AND gitdir=?2 AND poke IS NULL",
                    )
                    .map_err(db_err)?;
                for (id, path) in prune {
                    remove.execute(params![id, path]).map_err(db_err)?;
                }
            }
            if target.inventory_round != target.round || target.inventory_issues != has_issues {
                db.execute(
                    "UPDATE follow_target SET inventory_round=round, inventory_issues=?1 WHERE id=1",
                    [i64::from(has_issues)],
                )
                .map_err(db_err)?;
            }
            Ok(true)
        })
    }

    pub(super) fn due(&self, target: &Target) -> Result<bool> {
        if target.round != target.inventory_round {
            return Ok(true);
        }
        Ok(self
            .with_read(|db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM follow_dir WHERE poke IS NOT NULL)
                 OR EXISTS(SELECT 1 FROM follow_dir WHERE poke IS NULL AND checked<?1)",
                    [target.round],
                    |r| r.get(0),
                )
                .map_err(db_err)
            })?
            .unwrap_or(true))
    }

    pub(super) fn waits(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let rows = self.with_read(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT wait_id,dependency FROM follow_dir WHERE reason='busy' AND poke IS NULL"
            ).map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        Ok(rows.unwrap_or_default())
    }

    pub(super) fn wake(&self, wait: &str) -> Result<bool> {
        let poke = names::new_id()?;
        self.write(|db| {
            let changed = db
                .execute(
                    "UPDATE follow_dir SET poke=?1
                 WHERE reason='busy' AND wait_id=?2 AND poke IS NULL",
                    params![poke, wait],
                )
                .map_err(db_err)?;
            if changed == 1 {
                set_in(db, LAST_WAKE, &poke)?;
            }
            Ok(changed == 1)
        })
    }

    #[cfg(test)]
    pub(super) fn candidates(&self, target: &Target, batch: usize) -> Result<Vec<Ticket>> {
        self.next_page(target, batch, &mut Cursor::default())
    }

    /// Each pair of reads shares a snapshot. Changes behind the cursors are
    /// picked up on the final pending check, after the workers have joined.
    pub(super) fn next_page(
        &self,
        target: &Target,
        batch: usize,
        cursor: &mut Cursor,
    ) -> Result<Vec<Ticket>> {
        let limit = i64::try_from(batch).unwrap_or(i64::MAX);
        let page = self.with_read(|db| {
            let tx = db.unchecked_transaction().map_err(db_err)?;
            let read = |predicate: &str, after: &(i64, String)| -> Result<_> {
                let sql = format!(
                    "SELECT dir_id,gitdir,checked,poke,wait_id FROM follow_dir
                     WHERE {predicate} AND (checked,dir_id) > (?2,?3)
                     ORDER BY checked,dir_id LIMIT ?4"
                );
                let mut stmt = tx.prepare_cached(&sql).map_err(db_err)?;
                let rows = stmt
                    .query_map(params![target.round, after.0, after.1, limit], ticket)
                    .map_err(db_err)?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
            };
            let mut poked = read("poke IS NOT NULL", &cursor.poked)?.into_iter();
            let mut behind = read("poke IS NULL AND checked < ?1", &cursor.behind)?.into_iter();
            tx.commit().map_err(db_err)?;
            let mut result = Vec::new();
            while result.len() < batch {
                let next = if result.len() % 2 == 0 {
                    poked.next().or_else(|| behind.next())
                } else {
                    behind.next().or_else(|| poked.next())
                };
                let Some(row) = next else { break };
                let key = if row.poke.is_some() {
                    &mut cursor.poked
                } else {
                    &mut cursor.behind
                };
                *key = (row.checked, row.id.clone());
                result.push(row);
            }
            Ok(result)
        })?;
        Ok(page.unwrap_or_default())
    }

    pub(super) fn current(&self, target: &Target, row: &Ticket) -> Result<bool> {
        let current = self.with_read(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM follow_dir WHERE dir_id=?1 AND gitdir=?2
                 AND checked=?3 AND poke IS ?4 AND wait_id IS ?5
                 AND EXISTS(SELECT 1 FROM follow_target WHERE epoch=?6 AND round=?7))",
                params![
                    row.id,
                    row.gitdir,
                    row.checked,
                    row.poke,
                    row.wait_id,
                    target.epoch,
                    target.round
                ],
                |r| r.get(0),
            )
            .map_err(db_err)
        })?;
        Ok(current.unwrap_or(false))
    }

    /// A wait id is also a fence against a competing worker that observed a
    /// busy directory and finished registration before the writer returned.
    pub(super) fn settle(
        &self,
        target: &Target,
        row: &Ticket,
        reason: Option<&str>,
        dependency: Option<&[u8]>,
    ) -> Result<bool> {
        let wait = dependency.map(|_| names::new_id()).transpose()?;
        self.write(|db| {
            Ok(db
                .prepare_cached(
                    "UPDATE follow_dir SET checked=?7,poke=NULL,reason=?8,dependency=?9,wait_id=?10
            WHERE dir_id=?1 AND gitdir=?2 AND checked=?3 AND poke IS ?4 AND wait_id IS ?5
            AND EXISTS(SELECT 1 FROM follow_target WHERE epoch=?6 AND round=?7)",
                )
                .map_err(db_err)?
                .execute(params![
                    row.id,
                    row.gitdir,
                    row.checked,
                    row.poke,
                    row.wait_id,
                    target.epoch,
                    target.round,
                    reason,
                    dependency,
                    wait
                ])
                .map_err(db_err)?
                == 1)
        })
    }
}

fn ticket(r: &rusqlite::Row<'_>) -> rusqlite::Result<Ticket> {
    Ok(Ticket {
        id: r.get(0)?,
        gitdir: r.get(1)?,
        checked: r.get(2)?,
        poke: r.get(3)?,
        wait_id: r.get(4)?,
    })
}

#[cfg(test)]
mod tests;
