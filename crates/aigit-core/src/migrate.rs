//! Bringing a data directory made by an older aigit up to `SCHEMA`.
//!
//! Transitional, like all code kept for an older format: everything that
//! adds to what an older center has is here, in one place. `SCHEMA` already
//! creates all of it in a new center.
//!
//! Remove when `FORMAT` (`store.rs`) is next raised: a program then refuses
//! every data directory of the old format, these included, and none is
//! left to bring up to date. Until then each step stays, oldest first; a
//! new one is added at the end, with the date it came in:
//!
//! - 2026-12-06: `requests.digest`, the content an answer is kept for.
//! - 2026-12-08: the three-part names of versions, landings, reverts and
//!   rollbacks (`names.md`).
//! - 2026-12-08: `queue.files`, how many changed files a landing names.
//! - 2026-12-09: `queue.alarmed`, when a request that waited too long in
//!   line was said to (`overdue.rs`).
use crate::error::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// Add `col` to `table` unless it has it.
fn ensure_column(db: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
    let has: bool = db.query_row(&sql, [col], |r| r.get(0))?;
    if !has {
        db.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    }
    Ok(())
}

/// The columns `SCHEMA` has that an older center's tables may not: run
/// after `SCHEMA` whenever a center was last brought up to another one.
pub(crate) fn columns(db: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    ensure_column(&tx, "requests", "digest", "TEXT NOT NULL DEFAULT ''")?;
    for col in ["machine", "machine_id", "agent"] {
        ensure_column(&tx, "versions", col, "TEXT")?;
    }
    for col in ["name", "email", "machine", "machine_id", "agent"] {
        ensure_column(&tx, "landings", col, "TEXT")?;
    }
    ensure_column(&tx, "reverts", "who", "TEXT")?;
    ensure_column(&tx, "rollbacks", "who", "TEXT")?;
    ensure_column(&tx, "queue", "files", "INTEGER")?;
    ensure_column(&tx, "queue", "alarmed", "INTEGER")?;
    tx.commit()?;
    Ok(())
}
