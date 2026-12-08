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
use rusqlite::Connection;

/// One migration step from an older format-1 center up to `SCHEMA`.
/// Both `hash_steps` and `columns` match exhaustively on `Step`, so every new
/// step automatically participates in `schema_mark()`.
enum Step {
    Column {
        table: &'static str,
        col: &'static str,
        decl: &'static str,
    },
    /// Add a column with a default and run an idempotent backfill statement
    /// in the same migration transaction.
    ColumnBackfill {
        table: &'static str,
        col: &'static str,
        decl: &'static str,
        backfill: &'static str,
    },
    /// Rebuild a recomputable cache table when an older center lacks `col`
    /// (e.g. changing its PRIMARY KEY, which SQLite `ALTER TABLE` cannot do).
    RebuildCache {
        table: &'static str,
        col: &'static str,
        ddl: &'static str,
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
    // 2026-12-10: `queue.request_id`, the request that put an entry in line
    // (`docs/core/merge.md`, "排队和落地").
    col("queue", "request_id", "TEXT"),
    // 2026-12-08: `merges.rules` in PRIMARY KEY so concurrent merge-rule
    // switches cannot poison cached merges across rules (#6).
    Step::RebuildCache {
        table: "merges",
        col: "rules",
        ddl: "DROP TABLE IF EXISTS merges;
              CREATE TABLE merges(
                rules TEXT NOT NULL, base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
                tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
                PRIMARY KEY(rules, base, ours, theirs));
              CREATE INDEX IF NOT EXISTS merges_time ON merges(time);",
    },
    // 2026-12-08: `diffs.kinds` records Added/Deleted/Modified per path so
    // `Store::diff` and `Git::diff` share one cache without extra git diffs.
    Step::RebuildCache {
        table: "diffs",
        col: "kinds",
        ddl: "DROP TABLE IF EXISTS diffs;
              CREATE TABLE diffs(
                a TEXT NOT NULL, b TEXT NOT NULL, paths TEXT NOT NULL, links TEXT NOT NULL,
                kinds TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(a, b));
              CREATE INDEX IF NOT EXISTS diffs_time ON diffs(time);",
    },
    // 2026-12-08: `queue.kind` ('land' | 'revert' | 'rollback') replaces
    // `NOT IN (SELECT entry FROM reverts)` subqueries and empty-string sentinels.
    Step::ColumnBackfill {
        table: "queue",
        col: "kind",
        decl: "TEXT NOT NULL DEFAULT 'land'",
        backfill: "UPDATE queue SET kind='revert'
                     WHERE kind='land' AND id IN (SELECT entry FROM reverts);
                   UPDATE queue SET kind='rollback'
                     WHERE kind='land' AND id IN (SELECT entry FROM rollbacks);",
    },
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
            Step::ColumnBackfill {
                table,
                col,
                decl,
                backfill,
            } => {
                for part in ["col_backfill", *table, *col, *decl, *backfill] {
                    h = fnv_more(h, part.as_bytes());
                    h = fnv_more(h, b"\0");
                }
            }
            Step::RebuildCache { table, col, ddl } => {
                for part in ["rebuild", *table, *col, *ddl] {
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

fn has_column(db: &Connection, table: &str, col: &str) -> Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
    Ok(db.query_row(&sql, [col], |r| r.get(0))?)
}

/// Add `col` to `table` unless it has it.
fn ensure_column(db: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    if !has_column(db, table, col)? {
        db.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    }
    Ok(())
}

/// Apply every migration step in `STEPS` inside an existing write transaction.
pub(crate) fn apply(db: &Connection) -> Result<()> {
    for step in STEPS {
        match step {
            Step::Column { table, col, decl } => ensure_column(db, table, col, decl)?,
            Step::ColumnBackfill {
                table,
                col,
                decl,
                backfill,
            } => {
                ensure_column(db, table, col, decl)?;
                db.execute_batch(backfill)?;
            }
            Step::RebuildCache { table, col, ddl } => {
                if !has_column(db, table, col)? {
                    db.execute_batch(ddl)?;
                }
            }
        }
    }
    Ok(())
}

/// Run every migration step in `STEPS` in one immediate transaction.
#[cfg(test)]
pub(crate) fn columns(db: &Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    apply(&tx)?;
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
                Step::ColumnBackfill {
                    table,
                    col,
                    decl,
                    backfill,
                } => extended.push(Step::ColumnBackfill {
                    table,
                    col,
                    decl,
                    backfill,
                }),
                Step::RebuildCache { table, col, ddl } => {
                    extended.push(Step::RebuildCache { table, col, ddl })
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
            let (table, col) = match step {
                Step::Column { table, col, .. }
                | Step::ColumnBackfill { table, col, .. }
                | Step::RebuildCache { table, col, .. } => (*table, *col),
            };
            let sql =
                format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
            let has: bool = db.query_row(&sql, [col], |r| r.get(0)).unwrap();
            assert!(has, "SCHEMA is missing migrated column {table}.{col}");
        }
    }

    #[test]
    fn schema_indexes_are_used_by_hot_query_plans() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let expected = [
            "changes_state",
            "queue_change",
            "queue_candidate",
            "reverts_landing",
            "conflicts_b",
        ];
        for idx in expected {
            let has: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                    [idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(has, "missing index {idx}");
        }
        let plan = |sql: &str| -> String {
            let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let details: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            details.join(" | ")
        };
        assert!(
            plan("SELECT id FROM changes WHERE state='open'").contains("changes_state"),
            "{}",
            plan("SELECT id FROM changes WHERE state='open'")
        );
        assert!(
            plan(
                "SELECT id FROM queue WHERE change_id='c1' AND kind='land' ORDER BY id DESC LIMIT 1"
            )
            .contains("queue_change"),
            "{}",
            plan(
                "SELECT id FROM queue WHERE change_id='c1' AND kind='land' ORDER BY id DESC LIMIT 1"
            )
        );
        assert!(
            plan("UPDATE queue SET state='landed' WHERE candidate='abc' AND state<>'landed'")
                .contains("queue_candidate"),
            "{}",
            plan("UPDATE queue SET state='landed' WHERE candidate='abc' AND state<>'landed'")
        );
        assert!(
            plan("SELECT entry FROM reverts WHERE landing='abc'").contains("reverts_landing"),
            "{}",
            plan("SELECT entry FROM reverts WHERE landing='abc'")
        );
        let conf_plan = plan("SELECT a, b FROM conflicts WHERE a='c1' OR b='c1'");
        assert!(
            conf_plan.contains("conflicts_b") && !conf_plan.contains("SCAN conflicts"),
            "{conf_plan}"
        );
        let res_plan = plan("SELECT id FROM changes WHERE id>='0000' AND id<'0001' LIMIT 2");
        assert!(
            res_plan.contains("SEARCH changes") && !res_plan.contains("SCAN changes"),
            "{res_plan}"
        );
        // #20: `conflict::latest_open` must seek versions by `(change_id=? AND seq=?)`, not scan all V versions.
        let latest_open_plan = plan(
            "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v
             JOIN changes c ON c.id=v.change_id WHERE c.state='open'
             AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id",
        );
        assert!(
            latest_open_plan.contains("change_id=? AND seq=?"),
            "latest_open must point-seek on (change_id, seq): {latest_open_plan}"
        );
        // #24: `publish::events` with a change filter must use `events_change` via MULTI-INDEX OR.
        let events_plan = plan(
            "SELECT seq, time, kind, change_id, data FROM events
             WHERE seq>0 AND seq<=100 AND (change_id='c1' OR change_id IS NULL)
             ORDER BY seq LIMIT 100",
        );
        assert!(
            events_plan.contains("events_change"),
            "events query should use events_change index: {events_plan}"
        );
    }

    #[test]
    fn legacy_merges_without_rules_column_rebuilds_cleanly() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch(
            "DROP TABLE merges;
             CREATE TABLE merges(
               base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
               tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
               PRIMARY KEY(base, ours, theirs));
             INSERT INTO merges VALUES('b','o','t','x','[]',1);",
        )
        .unwrap();
        columns(&db).unwrap();
        assert!(has_column(&db, "merges", "rules").unwrap());
        let left: i64 = db
            .query_row("SELECT COUNT(*) FROM merges", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn legacy_queue_without_kind_migrates_and_backfills() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch(
            "DROP TABLE queue;
             CREATE TABLE queue(
               id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
               message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
               detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
               attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
               files INTEGER, alarmed INTEGER, request_id TEXT);
             INSERT INTO queue(id, change_id, version, state, enqueued, updated)
               VALUES (1, 'c1', 'v1', 'landed', 1, 1),
                      (2, 'c1', 'v1', 'queued', 2, 2),
                      (3, '', '', 'queued', 3, 3);
             INSERT INTO reverts(entry, landing) VALUES (2, 'm1');
             INSERT INTO rollbacks(entry, target, upto) VALUES (3, 'm0', 'm1');",
        )
        .unwrap();
        columns(&db).unwrap();
        assert!(has_column(&db, "queue", "kind").unwrap());
        let kinds: Vec<(i64, String)> =
            crate::store::rows(&db, "SELECT id, kind FROM queue ORDER BY id", []).unwrap();
        assert_eq!(
            kinds,
            vec![
                (1, "land".to_string()),
                (2, "revert".to_string()),
                (3, "rollback".to_string()),
            ]
        );
    }
}
