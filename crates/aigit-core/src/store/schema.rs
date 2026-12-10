//! SQLite schema DDL, version mark, migration entry, and connection setup.
use super::db::{fnv, fnv_more, meta_new};
use crate::error::Result;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Raised only for a change an older program must not read; then the
/// transitional steps in `store/compat.rs` go.
pub(super) const FORMAT: &str = "1";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS changes(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, name TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'open', created INTEGER NOT NULL,
  closed INTEGER, close_reason TEXT);
CREATE INDEX IF NOT EXISTS changes_state ON changes(state);
CREATE TABLE IF NOT EXISTS versions(
  commit_sha TEXT PRIMARY KEY, change_id TEXT NOT NULL, seq INTEGER NOT NULL,
  tree TEXT NOT NULL, base TEXT NOT NULL, name TEXT NOT NULL, email TEXT NOT NULL,
  title TEXT NOT NULL, labels TEXT NOT NULL, created INTEGER NOT NULL,
  machine TEXT, machine_id TEXT, agent TEXT, head TEXT,
  UNIQUE(change_id, seq));
CREATE TABLE IF NOT EXISTS landings(
  main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  created INTEGER NOT NULL, name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
CREATE INDEX IF NOT EXISTS landings_change ON landings(change_id);
CREATE TABLE IF NOT EXISTS claims(
  main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
CREATE INDEX IF NOT EXISTS claims_version ON claims(version);
CREATE TABLE IF NOT EXISTS reverted(
  landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reverts(entry INTEGER PRIMARY KEY, landing TEXT NOT NULL, who TEXT);
CREATE INDEX IF NOT EXISTS reverts_landing ON reverts(landing);
CREATE TABLE IF NOT EXISTS rollbacks(entry INTEGER PRIMARY KEY, target TEXT NOT NULL, upto TEXT NOT NULL, who TEXT);
CREATE INDEX IF NOT EXISTS rollbacks_target_upto ON rollbacks(target, upto);
CREATE TABLE IF NOT EXISTS dropped(
  landing TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  paths TEXT NOT NULL, main TEXT NOT NULL, created INTEGER NOT NULL);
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
  id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
  message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
  attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
  files INTEGER, alarmed INTEGER, request_id TEXT,
  kind TEXT NOT NULL DEFAULT 'land');
CREATE INDEX IF NOT EXISTS queue_state ON queue(state, id);
CREATE INDEX IF NOT EXISTS queue_change ON queue(change_id, id);
CREATE INDEX IF NOT EXISTS queue_candidate ON queue(candidate) WHERE candidate IS NOT NULL;
CREATE TABLE IF NOT EXISTS queue_holders(
  entry INTEGER NOT NULL, by TEXT NOT NULL, since INTEGER NOT NULL,
  PRIMARY KEY(entry, by));
CREATE TABLE IF NOT EXISTS queue_hook_answers(
  id INTEGER PRIMARY KEY AUTOINCREMENT, entry INTEGER NOT NULL, by TEXT NOT NULL,
  infra_kind TEXT, message TEXT NOT NULL DEFAULT '', time INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS queue_hook_answers_by_id ON queue_hook_answers(by, id);
CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, digest TEXT NOT NULL, response TEXT NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS asked(
  request_id TEXT PRIMARY KEY, entry INTEGER NOT NULL, version TEXT NOT NULL,
  digest TEXT NOT NULL, withdrawn INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS asked_entry ON asked(entry);
CREATE TABLE IF NOT EXISTS withdrawn_requests(
  request_id TEXT PRIMARY KEY, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS merges(
  rules TEXT NOT NULL, base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
  tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
  PRIMARY KEY(rules, base, ours, theirs));
CREATE TABLE IF NOT EXISTS origins(
  change_id TEXT PRIMARY KEY, dir TEXT NOT NULL DEFAULT '', time INTEGER NOT NULL,
  machine TEXT, path TEXT, dir_id TEXT, git_dir TEXT, attached INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS stale(id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS diffs(
  a TEXT NOT NULL, b TEXT NOT NULL, paths TEXT NOT NULL, links TEXT NOT NULL,
  kinds TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS merges_time ON merges(time);
CREATE INDEX IF NOT EXISTS diffs_time ON diffs(time);
CREATE INDEX IF NOT EXISTS requests_time ON requests(time);
";

/// Indexes over columns an older center gains only in `store/compat.rs`: made
/// after the migration steps, so that an older center has those columns.
pub(crate) const LATE_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS origins_attached ON origins(machine, dir_id) WHERE attached=1;
";

/// What `SCHEMA` and the migration steps (`store/compat.rs`) together are, in
/// the 31 bits SQLite keeps for it (`user_version`).
pub(crate) fn schema_mark() -> i64 {
    let h = fnv_more(fnv(SCHEMA.as_bytes()), b"\0");
    let h = super::compat::hash_steps(h);
    let h = fnv_more(fnv_more(h, LATE_INDEXES.as_bytes()), b"\0");
    (h & 0x7fff_ffff) as i64
}

/// Create/upgrade schema tables, run column migrations and backfills, and
/// update `PRAGMA user_version` in one atomic transaction. If a power cut
/// loses this transaction before it reaches disk, `user_version` stays at the
/// old mark and the next open runs the migration again cleanly.
pub(super) fn ensure_schema(db: &Connection, write_format: bool) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    super::compat::apply(&tx)?;
    super::compat::mark_dir_meta_migrated_if_clean(&tx)?;
    tx.execute_batch(LATE_INDEXES)?;
    tx.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
    if write_format {
        meta_new(&tx, "format", FORMAT)?;
    }
    tx.commit()?;
    Ok(())
}

/// How long SQLite's log may grow before it is folded into the database.
/// A command writes a few pages; a fold waits on the disk twice.
const LOG_PAGES: u32 = 64;

pub(super) fn connect(dir: &Path) -> Result<Connection> {
    let db = Connection::open(dir.join("state.db"))?;
    db.busy_timeout(Duration::from_secs(60))?;
    // A command asks the same few questions many times over.
    db.set_prepared_statement_cache_capacity(64);
    let _: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    // Every command is a process of its own. The last one out would fold
    // the log into the database and remove it (three waits on the disk), and
    // the next one in would make the log again (two more). The log stays,
    // and is folded in once it holds `LOG_PAGES` pages. Kept short: the
    // first one in reads all of it to know what is in it.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.execute_batch(&format!("PRAGMA wal_autocheckpoint={LOG_PAGES};"))?;
    Ok(db)
}
