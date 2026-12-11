//! SQLite schema DDL, format check, version mark, and connection setup.
use super::db::{fnv, meta_get, meta_new};
use crate::error::{Result, err};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Data directory format version.
/// 格式 2 是 2026-12-09 定的；以后再有旧程序不能读的改动才提。
pub(super) const FORMAT: &str = "2";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS changes(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, name TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'open', created INTEGER NOT NULL,
  closed INTEGER, close_reason TEXT,
  time INTEGER, machine TEXT, path TEXT, dir_id TEXT, git_dir TEXT,
  attached INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS changes_state ON changes(state);
CREATE INDEX IF NOT EXISTS origins_attached ON changes(machine, dir_id) WHERE attached=1;
CREATE TABLE IF NOT EXISTS versions(
  commit_sha TEXT PRIMARY KEY, change_id TEXT NOT NULL, seq INTEGER NOT NULL,
  tree TEXT NOT NULL, base TEXT NOT NULL, name TEXT NOT NULL, email TEXT NOT NULL,
  title TEXT NOT NULL, labels TEXT NOT NULL, created INTEGER NOT NULL,
  machine TEXT, machine_id TEXT, agent TEXT, head TEXT,
  UNIQUE(change_id, seq));
CREATE INDEX IF NOT EXISTS versions_head ON versions(head, change_id) WHERE head IS NOT NULL;
-- Transitional format-2 legacy tables (`landings`, `reverted`): projected from
-- `trunk_landings` solely so format-2 readers prior to `trunk_landings` keep
-- working. Deletion condition: remove once format bumps to 3 (or pre-`trunk_landings`
-- format-2 binaries are no longer supported).
CREATE TABLE IF NOT EXISTS landings(
  main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  created INTEGER NOT NULL, name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
CREATE INDEX IF NOT EXISTS landings_change ON landings(change_id);
CREATE TABLE IF NOT EXISTS reverted(
  landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS trunk_landings(
  main_commit TEXT PRIMARY KEY,
  change_id TEXT NOT NULL,
  version TEXT NOT NULL,
  step_no INTEGER NOT NULL,
  batch_ord INTEGER NOT NULL,
  on_first_parent INTEGER NOT NULL DEFAULT 1,
  reverted_by TEXT,
  reverted_step INTEGER,
  reverted_ord INTEGER,
  reverted_intent TEXT,
  created INTEGER NOT NULL,
  name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
CREATE INDEX IF NOT EXISTS trunk_landings_change ON trunk_landings(change_id, step_no, batch_ord);
CREATE INDEX IF NOT EXISTS trunk_landings_step ON trunk_landings(step_no, batch_ord);
CREATE INDEX IF NOT EXISTS trunk_landings_rev_step ON trunk_landings(reverted_step, reverted_ord) WHERE reverted_step IS NOT NULL;
CREATE TABLE IF NOT EXISTS events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, time INTEGER NOT NULL, kind TEXT NOT NULL,
  change_id TEXT, data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS events_change_kind ON events(change_id, seq, kind);
CREATE INDEX IF NOT EXISTS events_non_main ON events(seq, kind) WHERE kind <> 'main_advanced';
CREATE INDEX IF NOT EXISTS events_change_non_main ON events(change_id, seq, kind) WHERE kind <> 'main_advanced';
CREATE TABLE IF NOT EXISTS conflicts(
  a TEXT NOT NULL, b TEXT NOT NULL, a_version TEXT NOT NULL, b_version TEXT NOT NULL,
  paths TEXT NOT NULL, since INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS conflicts_b ON conflicts(b);
CREATE TABLE IF NOT EXISTS queue(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL DEFAULT 'land',
  change_id TEXT NOT NULL,
  version TEXT NOT NULL,
  reverts TEXT,
  target TEXT,
  upto TEXT,
  who TEXT,
  intent TEXT,
  message TEXT NOT NULL DEFAULT '',
  files INTEGER NOT NULL DEFAULT 0,
  enqueued INTEGER NOT NULL,
  candidate TEXT,
  main_at TEXT,
  attempts INTEGER NOT NULL DEFAULT 0,
  outcome TEXT,
  reason TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT 'null',
  ended INTEGER);
CREATE INDEX IF NOT EXISTS queue_active ON queue(id) WHERE outcome IS NULL;
CREATE INDEX IF NOT EXISTS queue_change ON queue(change_id, id);
CREATE INDEX IF NOT EXISTS queue_candidate ON queue(candidate) WHERE candidate IS NOT NULL;
CREATE INDEX IF NOT EXISTS queue_reverts ON queue(reverts) WHERE reverts IS NOT NULL;
CREATE INDEX IF NOT EXISTS queue_rollback ON queue(target, upto) WHERE target IS NOT NULL;
CREATE TABLE IF NOT EXISTS verdicts(
  by TEXT NOT NULL,
  commit_sha TEXT NOT NULL,
  decision TEXT NOT NULL,
  message TEXT NOT NULL DEFAULT '',
  paths TEXT,
  auto INTEGER NOT NULL DEFAULT 0,
  infra TEXT,
  time INTEGER NOT NULL,
  PRIMARY KEY(by, commit_sha));
CREATE INDEX IF NOT EXISTS verdicts_commit ON verdicts(commit_sha);
CREATE TABLE IF NOT EXISTS merges(
  rules TEXT NOT NULL, base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
  tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
  PRIMARY KEY(rules, base, ours, theirs));
CREATE TABLE IF NOT EXISTS stale(id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS diffs(
  a TEXT NOT NULL, b TEXT NOT NULL, paths TEXT NOT NULL, links TEXT NOT NULL,
  kinds TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS merges_time ON merges(time);
CREATE INDEX IF NOT EXISTS diffs_time ON diffs(time);
";

/// What `SCHEMA` is, in the 31 bits SQLite keeps for it (`user_version`).
pub(crate) fn schema_mark() -> i64 {
    (fnv(SCHEMA.as_bytes()) & 0x7fff_ffff) as i64
}

/// Refuse a data directory whose `meta["format"]` is not `FORMAT`.
pub(super) fn check_format(format: Option<&str>) -> Result<()> {
    if format == Some(FORMAT) {
        return Ok(());
    }
    let text = match format {
        // Transitional format 1 -> 2 upgrade hint: remove once `/srv/aigit` has
        // switched to format 2 and one stable release has been cut afterward.
        Some("1") => {
            "这个中心是旧格式（1），这一版 aigit 只认格式 2。用 aigit init --upgrade 升级；先看要做什么加 --dry-run。"
                .to_string()
        }
        Some(v) if !v.is_empty() => format!("数据目录的格式是 {v}，这个程序只认 {FORMAT}。"),
        Some(_) => format!("数据目录的格式是 空，这个程序只认 {FORMAT}。"),
        None => format!("数据目录的格式是 无，这个程序只认 {FORMAT}。"),
    };
    err("format", text)
}

/// Verify an already-opened `state.db`'s `meta.format == FORMAT` without
/// modifying the database or switching journal mode. When `meta` table is
/// missing, returns `format` (unless `allow_empty` is true and the file has
/// no tables yet, e.g. an interrupted `Store::init`).
pub(super) fn check_db_format(db: &Connection, allow_empty: bool) -> Result<()> {
    match meta_get(db, "format") {
        Ok(format) => check_format(format.as_deref()),
        Err(e) => {
            let has_meta: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(true);
            if has_meta {
                return Err(e);
            }
            if allow_empty {
                let any_table: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
                    [],
                    |r| r.get(0),
                )?;
                if !any_table {
                    return Ok(());
                }
            }
            err(
                "format",
                format!("数据目录缺少 meta 表，不是这个程序能认的格式 {FORMAT}。"),
            )
        }
    }
}

/// Before `Store::init` touches an existing `state.db`, verify its `meta.format`
/// without switching journal mode or writing anything. An empty SQLite file
/// with no tables (e.g. from an interrupted `init`) is allowed to proceed.
pub(super) fn check_existing_db_format(dir: &Path) -> Result<()> {
    let db = open_raw(dir)?;
    check_db_format(&db, true)
}

const REQUIRED_TABLES: &[&str] = &[
    "changes",
    "conflicts",
    "diffs",
    "events",
    "landings",
    "merges",
    "meta",
    "queue",
    "reverted",
    "stale",
    "trunk_landings",
    "verdicts",
    "versions",
];

const REQUIRED_INDEXES: &[&str] = &[
    "changes_state",
    "origins_attached",
    "versions_head",
    "landings_change",
    "trunk_landings_change",
    "trunk_landings_step",
    "trunk_landings_rev_step",
    "events_change_kind",
    "events_non_main",
    "events_change_non_main",
    "conflicts_b",
    "queue_active",
    "queue_change",
    "queue_candidate",
    "queue_reverts",
    "queue_rollback",
    "verdicts_commit",
    "merges_time",
    "diffs_time",
];

/// Read-only check whether all tables, columns, and indexes required by
/// `SCHEMA` are already present (so opening a center touched by an older
/// format-2 binary does not start a write transaction or rewrite `user_version`).
pub(super) fn schema_is_current(db: &Connection) -> Result<bool> {
    let tables: std::collections::HashSet<String> = super::db::column(
        db,
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
    )?
    .into_iter()
    .collect();
    if !REQUIRED_TABLES.iter().all(|t| tables.contains(*t)) {
        return Ok(false);
    }
    let indexes: std::collections::HashSet<String> = super::db::column(
        db,
        "SELECT name FROM sqlite_master WHERE type='index' AND name NOT LIKE 'sqlite_%'",
        [],
    )?
    .into_iter()
    .collect();
    if !REQUIRED_INDEXES.iter().all(|idx| indexes.contains(*idx)) {
        return Ok(false);
    }
    let tl_cols: std::collections::HashSet<String> = super::db::column(
        db,
        "SELECT name FROM pragma_table_info('trunk_landings')",
        [],
    )?
    .into_iter()
    .collect();
    if !tl_cols.contains("reverted_ord")
        || !tl_cols.contains("reverted_intent")
        || tl_cols.contains("spell_live")
    {
        return Ok(false);
    }
    let q_has_intent: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue') WHERE name='intent')",
        [],
        |r| r.get(0),
    )?;
    Ok(q_has_intent)
}

/// Create any missing tables, columns, and indexes (`IF NOT EXISTS`) in one
/// atomic transaction. Writes `PRAGMA user_version` only when `write_mark` is
/// true (`Store::init`) so read-only opens never rewrite `user_version` (R-45).
///
/// Cache tables like `trunk_landings` are populated solely by the single main
/// reconciliation path (`store/reconcile.rs`), never seeded from legacy tables.
pub(super) fn ensure_schema(db: &Connection, write_format: bool) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    upgrade_format2_preview_schema(&tx)?;
    tx.execute_batch(SCHEMA)?;
    if write_format {
        if let Some(existing) = meta_get(&tx, "format")? {
            check_format(Some(&existing))?;
        } else {
            meta_new(&tx, "format", FORMAT)?;
        }
        tx.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
    }
    tx.commit()?;
    Ok(())
}

/// Transitional migration for earlier format-2 layouts (`trunk_landings` with
/// `spell_live` or without `reverted_intent`, and `queue` without `intent`):
/// drop obsolete `trunk_landings` cache + watermarks so `reconcile` rebuilds it
/// from git history, and add `queue.intent`.
/// Deletion condition: remove once format bumps to 3 (or no earlier format-2
/// databases remain).
fn upgrade_format2_preview_schema(tx: &Connection) -> Result<()> {
    let has_tl: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='trunk_landings')",
        [],
        |r| r.get(0),
    )?;
    if has_tl {
        let has_intent: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('trunk_landings') WHERE name='reverted_intent')",
            [],
            |r| r.get(0),
        )?;
        let has_spell: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('trunk_landings') WHERE name='spell_live')",
            [],
            |r| r.get(0),
        )?;
        if !has_intent || has_spell {
            tx.execute_batch(
                "DROP TABLE trunk_landings;
                 DELETE FROM meta WHERE key IN ('trunk_main', 'trunk_step', 'trunk_guard');",
            )?;
        }
    }
    let has_queue: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='queue')",
        [],
        |r| r.get(0),
    )?;
    if has_queue {
        let has_q_intent: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue') WHERE name='intent')",
            [],
            |r| r.get(0),
        )?;
        if !has_q_intent {
            tx.execute("ALTER TABLE queue ADD COLUMN intent TEXT", [])?;
        }
    }
    Ok(())
}

/// How long SQLite's log may grow before it is folded into the database.
/// A command writes a few pages; a fold waits on the disk twice.
const LOG_PAGES: u32 = 64;

/// Open `state.db` without changing its journal mode or writing anything.
pub(super) fn open_raw(dir: &Path) -> Result<Connection> {
    let db = Connection::open(dir.join("state.db"))?;
    db.busy_timeout(Duration::from_secs(60))?;
    // A command asks the same few questions many times over.
    db.set_prepared_statement_cache_capacity(64);
    Ok(db)
}

/// Configure WAL mode and checkpoint policy on an already-opened connection.
pub(super) fn configure_wal(db: &Connection) -> Result<()> {
    let _: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    // Every command is a process of its own. The last one out would fold
    // the log into the database and remove it (three waits on the disk), and
    // the next one in would make the log again (two more). The log stays,
    // and is folded in once it holds `LOG_PAGES` pages. Kept short: the
    // first one in reads all of it to know what is in it.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.execute_batch(&format!("PRAGMA wal_autocheckpoint={LOG_PAGES};"))?;
    Ok(())
}

pub(super) fn connect(dir: &Path) -> Result<Connection> {
    let db = open_raw(dir)?;
    configure_wal(&db)?;
    Ok(db)
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
