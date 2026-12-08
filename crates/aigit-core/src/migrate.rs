//! Bringing a data directory made by an older aigit up to `SCHEMA`.
//!
//! Transitional, like all code kept for an older format: everything that
//! adds to what an older center has is here, in one place. `SCHEMA` already
//! creates all of it in a new center.
//!
//! Remove when `FORMAT` (`store.rs`) is next raised: a program then refuses
//! every data directory of the old format, these included, and none is
//! left to bring up to date. Until then each step stays in `STEPS`, oldest
//! first; a new one is added at the end with the date it came in.
//! `store::schema_mark()` hashes `STEPS` alongside `SCHEMA`, so adding or
//! changing any step here always changes `PRAGMA user_version` and triggers
//! migration on existing centers automatically.
use crate::error::Result;
use crate::store::fnv_more;
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// One migration step from an older format-1 center up to `SCHEMA`.
/// Both `hash_steps` and `columns` match exhaustively on `Step`, so every new
/// step automatically participates in `schema_mark()`.
enum Step {
    Column {
        table: &'static str,
        col: &'static str,
        decl: &'static str,
    },
}

const fn col(table: &'static str, col: &'static str, decl: &'static str) -> Step {
    Step::Column { table, col, decl }
}

const STEPS: &[Step] = &[
    // 2026-12-06: `requests.digest`, the content an answer is kept for.
    col("requests", "digest", "TEXT NOT NULL DEFAULT ''"),
    // 2026-12-08: the three-part names of versions, landings, reverts and
    // rollbacks (`names.md`).
    col("versions", "machine", "TEXT"),
    col("versions", "machine_id", "TEXT"),
    col("versions", "agent", "TEXT"),
    col("landings", "name", "TEXT"),
    col("landings", "email", "TEXT"),
    col("landings", "machine", "TEXT"),
    col("landings", "machine_id", "TEXT"),
    col("landings", "agent", "TEXT"),
    col("reverts", "who", "TEXT"),
    col("rollbacks", "who", "TEXT"),
    // 2026-12-08: `queue.files`, how many changed files a landing names.
    col("queue", "files", "INTEGER"),
    // 2026-12-09: `queue.alarmed`, when a request that waited too long in
    // line was said to (`overdue.rs`).
    col("queue", "alarmed", "INTEGER"),
];

fn hash_slice(mut h: u64, steps: &[Step]) -> u64 {
    for step in steps {
        match step {
            Step::Column { table, col, decl } => {
                for part in ["col", *table, *col, *decl] {
                    h = fnv_more(h, part.as_bytes());
                    h = fnv_more(h, b"\0");
                }
            }
        }
    }
    h
}

/// Mix every migration step in `STEPS` into `schema_mark()`'s hash.
pub(crate) fn hash_steps(h: u64) -> u64 {
    hash_slice(h, STEPS)
}

/// Add `col` to `table` unless it has it.
fn ensure_column(db: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
    let has: bool = db.query_row(&sql, [col], |r| r.get(0))?;
    if !has {
        db.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    }
    Ok(())
}

/// Run every migration step in `STEPS` whenever a center was last brought up
/// to a different `schema_mark()`.
pub(crate) fn columns(db: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    for step in STEPS {
        match step {
            Step::Column { table, col, decl } => ensure_column(&tx, table, col, decl)?,
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SCHEMA, fnv, schema_mark};

    #[test]
    fn schema_mark_incorporates_steps_and_differs_from_schema_only_hashes() {
        let schema_only = (fnv(SCHEMA.as_bytes()) & 0x7fff_ffff) as i64;
        let mark = schema_mark();
        assert_ne!(mark, 0);
        assert_ne!(mark, 1100204805, "must differ from 280b5b0/4d45eaa mark");
        assert_ne!(mark, schema_only, "must differ from SCHEMA-only mark");

        // Adding another step without touching SCHEMA must change the hash.
        let mut extended = vec![];
        for step in STEPS {
            match step {
                Step::Column { table, col, decl } => {
                    extended.push(Step::Column { table, col, decl })
                }
            }
        }
        extended.push(col("meta", "extra", "TEXT"));
        let seed = fnv_more(fnv(SCHEMA.as_bytes()), b"\0");
        assert_ne!(hash_slice(seed, STEPS), hash_slice(seed, &extended));
    }

    #[test]
    fn every_migrated_column_is_present_in_schema() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        for step in STEPS {
            let Step::Column { table, col, .. } = step;
            let sql =
                format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
            let has: bool = db.query_row(&sql, [col], |r| r.get(0)).unwrap();
            assert!(has, "SCHEMA is missing migrated column {table}.{col}");
        }
    }
}
