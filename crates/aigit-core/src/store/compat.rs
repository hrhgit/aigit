//! Transitional compatibility for `FORMAT = "1"` data directories.
//!
//! Everything in the kernel that brings an older format-1 center up to `SCHEMA`
//! (column additions, backfills, cache rebuilds, legacy `meta["dir:*"]` import)
//! lives here in one place. `SCHEMA` already creates every column/table in a
//! new center.
//!
//! Deletion condition: remove this module (and `compat_tests.rs`) when `FORMAT`
//! (`store/schema.rs`) is next raised, since older format-1 data directories
//! will then be refused on open. Until then each step stays in `STEPS`, oldest
//! first; new steps are added at the end with the date they came in.
//! `store::schema_mark()` hashes `STEPS` alongside `SCHEMA`, so adding or
//! changing any step automatically changes `PRAGMA user_version` and triggers
//! migration on existing centers.
use super::Store;
use super::db::{fnv_more, meta_new, meta_set, now, one, rows};
use crate::error::Result;
use rusqlite::{Connection, params};

/// Per-center marker in `meta` recording that legacy CLI `meta["dir:*"]` rows
/// have already been migrated into `origins` (or were absent on open/init).
pub const DIR_META_MIGRATED: &str = "dir_meta_migrated";

/// One legacy `meta["dir:<change>"]` row, resolved outside the SQLite write lock.
pub struct LegacyOrigin {
    pub key: String,
    pub change: String,
    pub machine: String,
    pub path: Option<String>,
    pub git_dir: String,
    pub id: Option<String>,
}

/// One migration step from an older format-1 center up to `SCHEMA`.
/// Both `hash_slice` and `apply` match exhaustively on `Step`, so every new
/// step automatically participates in `schema_mark()`.
enum Step {
    Column {
        table: &'static str,
        col: &'static str,
        decl: &'static str,
    },
    /// Add a column with a default and, only when it was added just now,
    /// fill it in from what the older center has, in the same migration
    /// transaction (a power cut loses both, and the next open does both).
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
    /// Fill or update rows `SCHEMA` expects from what an older center has:
    /// idempotent, run with every migration.
    Fill {
        table: &'static str,
        sql: &'static str,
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
    // 2026-12-11 (unified 2026-12-14): `origins` split columns and `attached`.
    // Every open change (including one reopened by a revert) backfills to
    // `attached = 1`, matching `apply_legacy_dir_origins` and wdfix3's rule.
    col("origins", "machine", "TEXT"),
    col("origins", "dir_id", "TEXT"),
    col("origins", "git_dir", "TEXT"),
    Step::ColumnBackfill {
        table: "origins",
        col: "attached",
        decl: "INTEGER NOT NULL DEFAULT 0",
        backfill: "UPDATE origins SET
                     machine = CASE WHEN json_valid(dir) AND json_type(dir, '$.machine')='text'
                                    THEN json_extract(dir, '$.machine') END,
                     dir_id = CASE WHEN json_valid(dir) AND json_type(dir, '$.id')='text'
                                   THEN json_extract(dir, '$.id') END,
                     git_dir = CASE WHEN json_valid(dir) AND json_type(dir, '$.git_dir')='text'
                                    THEN json_extract(dir, '$.git_dir') END;
                   UPDATE origins SET attached=1
                     WHERE change_id IN (SELECT id FROM changes WHERE state='open');",
    },
    // 2026-12-11: `asked`, the entry each queue request got, for good.
    Step::Fill {
        table: "asked",
        sql: "INSERT OR IGNORE INTO asked(request_id, entry, version, digest)
              SELECT q.request_id, q.id, q.version,
                     COALESCE((SELECT r.digest FROM requests r WHERE r.id=q.request_id), '')
              FROM queue q WHERE q.request_id IS NOT NULL ORDER BY q.id",
    },
    // 2026-12-11: `events_change_kind` replaces `events_change`.
    Step::Fill {
        table: "events",
        sql: "DROP INDEX IF EXISTS events_change",
    },
    // 2026-12-12: `versions.head`, the work directory's HEAD when published.
    col("versions", "head", "TEXT"),
    // 2026-12-13: `queue_holders`, plugins that answered pending with `ask_cancel: true`.
    Step::Fill {
        table: "queue_holders",
        sql: "INSERT OR IGNORE INTO queue_holders(entry, by, since)
              SELECT id, json_extract(detail, '$.by'), updated
              FROM queue
              WHERE state='waiting'
                AND json_valid(detail)
                AND json_type(detail, '$.ask_cancel')='true'
                AND json_type(detail, '$.by')='text'
                AND json_extract(detail, '$.by')<>''",
    },
    // 2026-12-14: `origins.path` completes the split origin columns so `show`
    // and `latest` read only columns and `origins.dir` JSON is no longer used.
    Step::ColumnBackfill {
        table: "origins",
        col: "path",
        decl: "TEXT",
        backfill: "UPDATE origins SET
                     path = CASE WHEN json_valid(dir) AND json_type(dir, '$.path')='text'
                                 THEN json_extract(dir, '$.path') END,
                     machine = COALESCE(machine, CASE WHEN json_valid(dir) AND json_type(dir, '$.machine')='text'
                                 THEN json_extract(dir, '$.machine') END),
                     dir_id = COALESCE(dir_id, CASE WHEN json_valid(dir) AND json_type(dir, '$.id')='text'
                                 THEN json_extract(dir, '$.id') END),
                     git_dir = COALESCE(git_dir, CASE WHEN json_valid(dir) AND json_type(dir, '$.git_dir')='text'
                                 THEN json_extract(dir, '$.git_dir') END);",
    },
    // 2026-12-14: backfill pre-2026-12-08 `landings` author columns from
    // `versions` so `publish::query` and `names::db` read `landings` directly.
    Step::Fill {
        table: "landings",
        sql: "UPDATE landings SET
                name = (SELECT v.name FROM versions v WHERE v.commit_sha=landings.version),
                email = (SELECT v.email FROM versions v WHERE v.commit_sha=landings.version),
                machine = (SELECT v.machine FROM versions v WHERE v.commit_sha=landings.version),
                machine_id = (SELECT v.machine_id FROM versions v WHERE v.commit_sha=landings.version),
                agent = (SELECT v.agent FROM versions v WHERE v.commit_sha=landings.version)
              WHERE name IS NULL
                AND EXISTS (SELECT 1 FROM versions v WHERE v.commit_sha=landings.version);",
    },
    // 2026-12-15: `asked.withdrawn` records per-request withdrawal on shared queue entries.
    col("asked", "withdrawn", "INTEGER NOT NULL DEFAULT 0"),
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
            Step::Fill { table, sql } => {
                for part in ["fill", *table, *sql] {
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

/// Add `col` to `table` unless it has it. Says whether it did.
fn ensure_column(db: &Connection, table: &str, col: &str, decl: &str) -> Result<bool> {
    if has_column(db, table, col)? {
        return Ok(false);
    }
    db.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    Ok(true)
}

/// Apply every migration step in `STEPS` inside an existing write transaction.
pub(crate) fn apply(db: &Connection) -> Result<()> {
    for step in STEPS {
        match step {
            Step::Column { table, col, decl } => {
                ensure_column(db, table, col, decl)?;
            }
            Step::ColumnBackfill {
                table,
                col,
                decl,
                backfill,
            } => {
                if ensure_column(db, table, col, decl)? {
                    db.execute_batch(backfill)?;
                }
            }
            Step::RebuildCache { table, col, ddl } => {
                if !has_column(db, table, col)? {
                    db.execute_batch(ddl)?;
                }
            }
            Step::Fill { sql, .. } => db.execute_batch(sql)?,
        }
    }
    Ok(())
}

/// Record `dir_meta_migrated = "1"` during schema setup/upgrade when no legacy
/// `meta["dir:*"]` rows exist, so read-only commands (`status`) never write to
/// `state.db` on normal centers.
pub(super) fn mark_dir_meta_migrated_if_clean(db: &Connection) -> Result<()> {
    let has_legacy = one::<i64>(
        db,
        "SELECT 1 FROM meta WHERE key >= 'dir:' AND key < 'dir;' LIMIT 1",
        [],
    )?
    .is_some();
    if !has_legacy {
        meta_new(db, DIR_META_MIGRATED, "1")?;
    }
    Ok(())
}

impl Store {
    /// Whether this center has already finished migrating legacy `meta["dir:*"]` rows.
    pub fn dir_meta_migrated(&self) -> Result<bool> {
        Ok(self.meta(DIR_META_MIGRATED)?.as_deref() == Some("1"))
    }

    /// Read legacy `meta["dir:<change>"]` rows written by older CLIs.
    pub fn legacy_dir_metas(&self) -> Result<Vec<(String, String)>> {
        rows::<(String, String)>(
            &self.db,
            "SELECT key, value FROM meta WHERE key >= 'dir:' AND key < 'dir;' ORDER BY key",
            [],
        )
    }

    /// Persist migrated origins, remove the legacy `meta["dir:*"]` rows they
    /// came from, and record `dir_meta_migrated = "1"` in one transaction.
    /// Every open change (including reopened after revert) gets `attached = 1`.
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
                    "INSERT OR IGNORE INTO origins(change_id, dir, time, machine, path, dir_id, git_dir, attached)
                     VALUES(?1, '', ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        o.change,
                        at,
                        o.machine,
                        o.path,
                        o.id,
                        o.git_dir,
                        i64::from(state == "open")
                    ],
                )?;
            }
            meta_set(db, DIR_META_MIGRATED, "1")
        })
    }
}

/// Run every migration step in `STEPS` in one immediate transaction.
#[cfg(test)]
pub(crate) fn columns(db: &Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    apply(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Legacy comment written by older `aigit init` into unchained
/// `reference-transaction` hooks before `aigit.mainHookChained` existed.
///
/// Deletion condition: remove with the rest of `store::compat` when `FORMAT`
/// (`store/schema.rs`) is next raised.
const LEGACY_BRANCHES_ONLY: &str = "# aigit: only refs/heads/ moves are looked at";

/// Transitional fallback when `aigit.mainHookChained` is unset: treat a
/// `reference-transaction` hook file as skippable for `refs/aigit/*` writes
/// only when it does not exist or still carries `LEGACY_BRANCHES_ONLY`.
///
/// Deletion condition: remove with the rest of `store::compat` when `FORMAT`
/// (`store/schema.rs`) is next raised.
pub(crate) fn legacy_ref_hook_skippable(path: &std::path::Path) -> bool {
    use gix::bstr::ByteSlice;
    match std::fs::read(path) {
        Ok(bytes) => bytes
            .lines()
            .any(|line| line.trim_end() == LEGACY_BRANCHES_ONLY.as_bytes()),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Transitional fallback for rollback commits made before `Aigit-Rollback-Upto`
/// existed: settle local rollback entries only by exact candidate commit id
/// (cannot match across centers by `(target, upto)`).
///
/// Deletion condition: remove with the rest of `store::compat` when `FORMAT`
/// (`store/schema.rs`) is next raised (or once no pre-`Aigit-Rollback-Upto`
/// centers can produce rollback commits).
pub(crate) fn settle_legacy_rollback(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    super::reconcile::landed_candidate(db, commit)
}

#[cfg(test)]
#[path = "compat_tests.rs"]
mod tests;
