//! Shadow records of one account. Runs mostly see the same files and
//! variables, so each distinct set is stored once.

use super::Parts;
use crate::{Result, now_ms};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

const DB_FILE: &str = "shadow.db";
const KEEP_MS: u64 = 30 * 86_400_000;
const SCHEMA: &str = "CREATE TABLE sets (
        id INTEGER PRIMARY KEY,
        hash BLOB NOT NULL UNIQUE,
        parts TEXT NOT NULL
     );
     CREATE TABLE runs (
        id INTEGER PRIMARY KEY,
        started_at_ms INTEGER NOT NULL,
        run_ms INTEGER NOT NULL,
        exit_code INTEGER NOT NULL,
        moved INTEGER NOT NULL,
        command_key TEXT NOT NULL,
        command TEXT NOT NULL,
        files INTEGER NOT NULL REFERENCES sets(id),
        environment INTEGER NOT NULL REFERENCES sets(id)
     );
     CREATE INDEX by_start ON runs(started_at_ms);";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Run<P = Parts> {
    pub command_key: String,
    pub command: String,
    pub files: P,
    pub environment: P,
    pub started_at_ms: u64,
    pub run_ms: u64,
    pub exit_code: i32,
    /// The files were not the same before and after.
    pub moved: bool,
}

// A long history query should not hold up a finisher. Prepare the WAL database
// privately so simultaneous first writers never race to change the journal mode.
fn open_db(path: &Path, schema: &str) -> Result<Connection> {
    if !path.try_exists()? {
        let home = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(home)?;
        let staging = tempfile::NamedTempFile::new_in(home)?.into_temp_path();
        let db = Connection::open(&staging)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(schema)?;
        db.close().map_err(|(_, error)| error)?;
        if let Err(error) = staging.persist_noclobber(path)
            && error.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.error.into());
        }
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    // Each process writes one row. Merging the log on every close would wait for
    // the disk each time, so leave that to the automatic merge of a longer log.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(db)
}

pub(super) fn save(home: &Path, run: &Run) -> Result<()> {
    let mut db = open_db(&home.join(DB_FILE), SCHEMA)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let files = set(&tx, &run.files)?;
    let environment = set(&tx, &run.environment)?;
    tx.execute(
        "INSERT INTO runs(started_at_ms, run_ms, exit_code, moved, command_key, command, files, environment)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run.started_at_ms as i64,
            run.run_ms as i64,
            run.exit_code,
            run.moved,
            run.command_key,
            run.command,
            files,
            environment
        ],
    )?;
    let oldest = now_ms().saturating_sub(KEEP_MS) as i64;
    if tx.execute("DELETE FROM runs WHERE started_at_ms < ?1", [oldest])? > 0 {
        tx.execute(
            "DELETE FROM sets WHERE id NOT IN
             (SELECT files FROM runs UNION SELECT environment FROM runs)",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn set(db: &Connection, parts: &Parts) -> Result<i64> {
    let json = serde_json::to_string(parts)?;
    let hash = blake3::hash(json.as_bytes());
    db.execute(
        "INSERT INTO sets(hash, parts) VALUES (?1, ?2) ON CONFLICT(hash) DO NOTHING",
        params![hash.as_bytes(), json],
    )?;
    Ok(db.query_row(
        "SELECT id FROM sets WHERE hash = ?1",
        [hash.as_bytes()],
        |row| row.get(0),
    )?)
}

/// Runs since `since_ms`, oldest first. Equal sets share one allocation.
pub(super) fn load(home: &Path, since_ms: u64) -> Result<Vec<Run<Rc<Parts>>>> {
    let path = home.join(DB_FILE);
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut sets: HashMap<i64, Rc<Parts>> = HashMap::new();
    let mut parts = db.prepare("SELECT parts FROM sets WHERE id = ?1")?;
    let mut load = |id: i64| -> Result<Rc<Parts>> {
        if let Some(set) = sets.get(&id) {
            return Ok(set.clone());
        }
        let json: String = parts.query_row([id], |row| row.get(0))?;
        let set = Rc::new(serde_json::from_str::<Parts>(&json)?);
        sets.insert(id, set.clone());
        Ok(set)
    };
    let mut runs = db.prepare(
        "SELECT command_key, command, files, environment, started_at_ms, run_ms, exit_code, moved
         FROM runs WHERE started_at_ms >= ?1 ORDER BY started_at_ms, id",
    )?;
    runs.query_and_then([since_ms as i64], |row| {
        Ok(Run {
            command_key: row.get(0)?,
            command: row.get(1)?,
            files: load(row.get(2)?)?,
            environment: load(row.get(3)?)?,
            started_at_ms: row.get::<_, i64>(4)? as u64,
            run_ms: row.get::<_, i64>(5)? as u64,
            exit_code: row.get(6)?,
            moved: row.get(7)?,
        })
    })?
    .collect()
}
