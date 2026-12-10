//! CLI-owned key-value state database (`<data-dir>/cli/state.db`).
//!
//! Holds all marks that belong to the command-line layer rather than the kernel
//! (each key's missing-value semantics are documented below so losing this
//! database or its last few writes never breaks any command):
//! - `branch_seen:<branch>`: last commit observed on the mirrored `main` branch.
//!   Missing -> treat as never aligned; re-decide from ancestry between the branch
//!   and `refs/aigit/main`.
//! - `branch_note`: JSON note recorded when the `main` branch cannot align with
//!   `refs/aigit/main`. Missing -> treat as no alarm; re-recorded on the next
//!   alignment if the mismatch persists.
//! - `event_seen:<plugin>`: last event sequence number delivered to `<plugin>`.
//!   Missing -> treat as a newly registered plugin and start from the current
//!   newest event sequence (no historical replay).
//! - `event_failed:<plugin>`: JSON failure/backoff state for `<plugin>`.
//!   Missing -> treat as healthy and retry delivery immediately.
//! - `spread_seen`: last `refs/aigit/main` commit spread to connected work
//!   directories. Missing -> treat as not spread yet and re-spread current main.
//! - `hook_health:<program>`: JSON center-wide infrastructure alarm for a
//!   `pre-land` check program. Missing -> treat as healthy; re-detected on the
//!   next check if the failure persists.
use aigit_core::error::{Error, Result};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS state(key TEXT PRIMARY KEY, value TEXT NOT NULL);";
const LOG_PAGES: u32 = 64;

fn db_err(e: rusqlite::Error) -> Error {
    Error::new("db", format!("命令行状态库出错：{e}"))
}

fn is_missing_table(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(_, Some(msg)) if msg.contains("no such table"))
}

/// Lazy handle to `<data-dir>/cli/state.db`.
///
/// Read calls never create the file when absent (returning `None`/empty), and
/// avoid executing WAL/write PRAGMAs until the first write so read-only
/// commands pay minimal SQL statements.
pub struct CliDb {
    path: PathBuf,
    conn: RefCell<Option<Connection>>,
    write_ready: Cell<bool>,
}

impl CliDb {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            conn: RefCell::new(None),
            write_ready: Cell::new(false),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Close any open connection (e.g. if `cli/state.db` was deleted/replaced).
    pub fn reset(&self) {
        self.conn.borrow_mut().take();
        self.write_ready.set(false);
    }

    /// Open `cli/state.db` for reading if it already exists on disk; returns
    /// `Ok(None)` without creating the file when absent.
    fn with_read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<Option<T>> {
        let mut slot = self.conn.borrow_mut();
        if slot.is_none() {
            if !self.path.is_file() {
                return Ok(None);
            }
            let db = open_connection(&self.path)?;
            *slot = Some(db);
        }
        let db = slot.as_ref().expect("opened cli db");
        f(db).map(Some)
    }

    /// Open (creating if missing) and configure WAL + schema for writes, then
    /// run `f` inside one `IMMEDIATE` transaction.
    fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut slot = self.conn.borrow_mut();
        if slot.is_none() {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let init_schema = std::fs::metadata(&self.path).map_or(true, |m| m.len() == 0);
            let db = open_connection(&self.path)?;
            configure_write(&db, init_schema)?;
            self.write_ready.set(true);
            *slot = Some(db);
        } else if !self.write_ready.get() {
            let init_schema = std::fs::metadata(&self.path).map_or(true, |m| m.len() == 0);
            let db = slot.as_ref().expect("opened cli db");
            configure_write(db, init_schema)?;
            self.write_ready.set(true);
        }
        let db = slot.as_ref().expect("opened cli db");
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(db_err)?;
        let val = f(&tx)?;
        tx.commit().map_err(db_err)?;
        Ok(val)
    }

    /// Ensure the `state` table exists (called on `init` or when a read/write
    /// encounters a brand-new or truncated file).
    pub fn ensure_created(&self) -> Result<()> {
        let mut slot = self.conn.borrow_mut();
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = match slot.as_ref() {
            Some(db) => db,
            None => {
                let db = open_connection(&self.path)?;
                *slot = Some(db);
                slot.as_ref().expect("opened cli db")
            }
        };
        configure_write(db, true)?;
        self.write_ready.set(true);
        Ok(())
    }

    /// Read one key; returns `Ok(None)` when the database or key is absent.
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.with_read(|db| get_in(db, key))?.flatten())
    }

    /// Read several keys in one SQL query; missing database/keys are omitted.
    pub fn get_many(&self, keys: &[&str]) -> Result<BTreeMap<String, String>> {
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let Some(found) = self.with_read(|db| {
            let marks = vec!["?"; keys.len()].join(",");
            let sql = format!("SELECT key, value FROM state WHERE key IN ({marks})");
            let mut stmt = match db.prepare(&sql) {
                Ok(s) => s,
                Err(e) if is_missing_table(&e) => return Ok(BTreeMap::new()),
                Err(e) => return Err(db_err(e)),
            };
            let rows = stmt
                .query_map(rusqlite::params_from_iter(keys.iter().copied()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            let mut map = BTreeMap::new();
            for row in rows {
                let (k, v) = row.map_err(db_err)?;
                map.insert(k, v);
            }
            Ok(map)
        })?
        else {
            return Ok(BTreeMap::new());
        };
        Ok(found)
    }

    /// Write one key atomically.
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.write(|db| set_in(db, key, value))
    }

    /// Delete one key atomically (no-op if the database does not exist yet).
    pub fn delete(&self, key: &str) -> Result<()> {
        self.delete_many(&[key])
    }

    /// Delete keys atomically in one transaction (no-op if the database does not exist yet).
    pub fn delete_many(&self, keys: &[&str]) -> Result<()> {
        if keys.is_empty() || (self.conn.borrow().is_none() && !self.path.is_file()) {
            return Ok(());
        }
        self.write(|db| {
            let mut stmt = db
                .prepare_cached("DELETE FROM state WHERE key=?1")
                .map_err(db_err)?;
            for key in keys {
                stmt.execute([key]).map_err(db_err)?;
            }
            Ok(())
        })
    }

    /// Compare-and-swap one key and delete another key atomically in one
    /// transaction (`del_key` is always deleted even if `key` moved ahead).
    pub fn cas_and_delete(
        &self,
        key: &str,
        expected: Option<&str>,
        value: &str,
        del_key: &str,
    ) -> Result<bool> {
        self.write(|db| {
            let updated = if get_in(db, key)?.as_deref() == expected {
                set_in(db, key, value)?;
                true
            } else {
                false
            };
            db.prepare_cached("DELETE FROM state WHERE key=?1")
                .map_err(db_err)?
                .execute([del_key])
                .map_err(db_err)?;
            Ok(updated)
        })
    }

    /// Compare-and-swap one key atomically. Returns whether the write happened.
    pub fn cas(&self, key: &str, expected: Option<&str>, value: &str) -> Result<bool> {
        self.write(|db| {
            if get_in(db, key)?.as_deref() != expected {
                return Ok(false);
            }
            set_in(db, key, value)?;
            Ok(true)
        })
    }

    /// Insert any absent `(key, value)` pairs in one transaction (`INSERT OR IGNORE`).
    pub fn set_new_many(&self, pairs: &[(&str, &str)]) -> Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        self.write(|db| {
            let mut stmt = db
                .prepare_cached("INSERT OR IGNORE INTO state(key, value) VALUES(?1, ?2)")
                .map_err(db_err)?;
            for (k, v) in pairs {
                stmt.execute([k, v]).map_err(db_err)?;
            }
            Ok(())
        })
    }
}

fn open_connection(path: &Path) -> Result<Connection> {
    let db = Connection::open(path).map_err(db_err)?;
    db.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
    db.set_prepared_statement_cache_capacity(16);
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .map_err(db_err)?;
    Ok(db)
}

fn configure_write(db: &Connection, init_schema: bool) -> Result<()> {
    if init_schema {
        let _: String = db
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .map_err(db_err)?;
    }
    db.execute_batch(&format!(
        "PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint={LOG_PAGES};"
    ))
    .map_err(db_err)?;
    if init_schema {
        db.execute_batch(SCHEMA).map_err(db_err)?;
    }
    Ok(())
}

fn get_in(db: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = match db.prepare_cached("SELECT value FROM state WHERE key=?1") {
        Ok(s) => s,
        Err(e) if is_missing_table(&e) => return Ok(None),
        Err(e) => return Err(db_err(e)),
    };
    stmt.query_row([key], |r| r.get(0))
        .optional()
        .map_err(db_err)
}

fn set_in(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO state(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2",
    )
    .map_err(db_err)?
    .execute([key, value])
    .map_err(db_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_db_handles_missing_file_and_crud_operations() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-clidb-unit-{}-{}",
            std::process::id(),
            aigit_core::platform::now()
        ));
        let path = dir.join("cli").join("state.db");
        let db = CliDb::new(path.clone());

        // Missing DB reads cleanly without creating the file.
        assert_eq!(db.get("k").unwrap(), None);
        assert!(db.get_many(&["a", "b"]).unwrap().is_empty());
        assert!(!path.exists());

        // Write creates DB and supports CAS, cas_and_delete, delete/delete_many, set_new_many.
        assert!(!db.cas("k", Some("wrong"), "v1").unwrap());
        assert!(db.cas("k", None, "v1").unwrap());
        assert!(db.cas("k", Some("v1"), "v2").unwrap());
        assert_eq!(db.get("k").unwrap().as_deref(), Some("v2"));

        db.set("hook_health:a", "1").unwrap();
        db.set("hook_health:b", "2").unwrap();
        let got = db.get_many(&["hook_health:a", "hook_health:b"]).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got["hook_health:a"], "1");
        db.set_new_many(&[("once", "first")]).unwrap();
        db.set_new_many(&[("once", "second")]).unwrap();
        assert_eq!(db.get("once").unwrap().as_deref(), Some("first"));

        assert!(
            db.cas_and_delete("once", Some("first"), "third", "hook_health:b")
                .unwrap()
        );
        assert_eq!(db.get("once").unwrap().as_deref(), Some("third"));
        assert_eq!(db.get("hook_health:b").unwrap(), None);

        db.delete("k").unwrap();
        db.delete_many(&["hook_health:a"]).unwrap();
        assert_eq!(db.get("k").unwrap(), None);
        assert!(
            db.get_many(&["hook_health:a", "hook_health:b"])
                .unwrap()
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
