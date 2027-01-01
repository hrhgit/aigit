//! Rebuildable, CLI-owned record observations and their due-time index.
use crate::center::{CliDb, db_err, is_missing_table};
use crate::workdir::Record;
use aigit_core::error::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS record_dir(
    id TEXT PRIMARY KEY, gitdir BLOB NOT NULL, dir TEXT NOT NULL,
    checked INTEGER NOT NULL DEFAULT 0, result TEXT, since INTEGER, version TEXT,
    revision INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS record_due ON record_dir(checked);
CREATE INDEX IF NOT EXISTS record_reports ON record_dir(id) WHERE result IS NOT NULL;";

pub(super) struct Directory {
    pub id: String,
    pub gitdir: Vec<u8>,
    pub dir: String,
}

pub(super) struct Observation {
    pub record: Record,
    pub since: Option<i64>,
    pub checked: i64,
    pub version: Option<String>,
    pub revision: i64,
}

impl CliDb {
    pub(super) fn register_record_dirs(
        &self,
        dirs: &[Directory],
        inventory: bool,
        registered_at: i64,
    ) -> Result<()> {
        self.write(|db| {
            db.execute_batch(SCHEMA).map_err(db_err)?;
            let mut insert = db
                .prepare_cached(
                    "INSERT INTO record_dir(id,gitdir,dir,checked) VALUES(?1,?2,?3,?4)
                ON CONFLICT(id) DO UPDATE SET gitdir=excluded.gitdir,dir=excluded.dir,checked=0,result=NULL,since=NULL,version=NULL,revision=0
                WHERE gitdir<>excluded.gitdir OR dir<>excluded.dir",
                )
                .map_err(db_err)?;
            for dir in dirs {
                insert
                    .execute(params![dir.id, dir.gitdir, dir.dir, registered_at])
                    .map_err(db_err)?;
            }
            if inventory {
                db.execute(
                    "INSERT OR REPLACE INTO state(key,value) VALUES('record_inventory','1')",
                    [],
                )
                .map_err(db_err)?;
            }
            Ok(())
        })
    }

    pub(super) fn record_inventory_ready(&self) -> Result<bool> {
        if self.get("record_inventory")?.is_none() {
            return Ok(false);
        }
        Ok(self
            .with_read(|db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='record_dir')",
                    [],
                    |row| row.get(0),
                )
                .map_err(db_err)
            })?
            .unwrap_or(false))
    }

    // The newest due check identifies the batch even while older entries
    // are being consumed. The index on checked serves this with one seek.
    pub(super) fn latest_record_due(&self, cutoff: i64) -> Result<Option<i64>> {
        Ok(self
            .with_read(|db| {
                db.query_row(
                    "SELECT max(checked) FROM record_dir WHERE checked<=?1",
                    [cutoff],
                    |row| row.get(0),
                )
                .map_err(db_err)
            })?
            .flatten())
    }

    pub(super) fn due_record_dirs(&self, cutoff: i64) -> Result<Vec<Directory>> {
        Ok(self.with_read(|db| {
            let mut stmt = db.prepare_cached("SELECT id,gitdir,dir FROM record_dir WHERE checked<=?1 ORDER BY checked,id").map_err(db_err)?;
            let rows = stmt.query_map([cutoff], |r| Ok(Directory { id: r.get(0)?, gitdir: r.get(1)?, dir: r.get(2)? })).map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?.unwrap_or_default())
    }

    pub(super) fn record_observation(&self, id: &str) -> Result<Option<Observation>> {
        Ok(self
            .with_read(|db| {
                let mut stmt = match db.prepare_cached(
                    "SELECT result,since,checked,version,revision FROM record_dir WHERE id=?1 AND revision>0",
                ) {
                    Ok(stmt) => stmt,
                    Err(error) if is_missing_table(&error) => return Ok(None),
                    Err(error) => return Err(db_err(error)),
                };
                let row: Option<(Option<String>, _, _, _, _)> = stmt
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                    .optional()
                    .map_err(db_err)?;
                row.map(|(record, since, checked, version, revision)| {
                    let record = record
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()?
                        .unwrap_or(Record::Clean);
                    Ok(Observation {
                        record,
                        since,
                        checked,
                        version,
                        revision,
                    })
                })
                .transpose()
            })?
            .flatten())
    }

    pub(super) fn save_record(
        &self,
        dir: &Directory,
        previous: Option<i64>,
        observation: &Observation,
    ) -> Result<()> {
        let result = (!matches!(observation.record, Record::Clean))
            .then(|| serde_json::to_string(&observation.record))
            .transpose()?;
        self.write(|db| {
            db.execute(
                "UPDATE record_dir SET checked=?1,result=?2,since=?3,version=?4,dir=?5,revision=revision+1
                WHERE id=?6 AND gitdir=?7 AND (?8 IS NULL OR revision=?8)",
                params![
                    observation.checked,
                    result,
                    observation.since,
                    observation.version,
                    dir.dir,
                    dir.id,
                    dir.gitdir,
                    previous
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub(super) fn remove_record_dir(&self, dir: &Directory) -> Result<()> {
        self.write(|db| {
            db.execute(
                "DELETE FROM record_dir WHERE id=?1 AND gitdir=?2",
                params![dir.id, dir.gitdir],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub(super) fn other_record_dirs(&self, id: Option<&str>, cutoff: i64) -> Result<Vec<Value>> {
        Ok(self.with_read(|db| {
            let mut stmt = match db.prepare_cached("SELECT id,dir,result,since,checked FROM record_dir WHERE result IS NOT NULL AND id IS NOT ?1 ORDER BY dir") {
                Ok(stmt) => stmt,
                Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
                Err(error) => return Err(db_err(error)),
            };
            let mut rows = stmt.query([id]).map_err(db_err)?;
            let mut result = Vec::new();
            while let Some(row) = rows.next().map_err(db_err)? {
                let record: Record = serde_json::from_str(&row.get::<_, String>(2).map_err(db_err)?)?;
                let since = row.get::<_, Option<i64>>(3).map_err(db_err)?;
                let mut value = record.report();
                value["dir_id"] = json!(row.get::<_, String>(0).map_err(db_err)?);
                value["dir"] = json!(row.get::<_, String>(1).map_err(db_err)?);
                value["since"] = json!(since);
                value["checked"] = json!(row.get::<_, i64>(4).map_err(db_err)?);
                value["alarm"] = json!(since.is_some_and(|at| at <= cutoff));
                result.push(value);
            }
            Ok(result)
        })?.unwrap_or_default())
    }
}
