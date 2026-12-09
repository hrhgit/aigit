//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
mod db;
mod origins;
mod reconcile;

pub use db::{failpoint, lock_at, now, test_pause, try_take, usable_dir};
pub use origins::{LegacyOrigin, LocalOrigin};

pub(crate) use db::{
    column, event, fnv, fnv_more, mark_stale, meta_get, meta_new, meta_set, one, parsed, row, rows,
};
pub(crate) use reconcile::landed_candidate;

use crate::error::{Error, Result, err};
use crate::git::Git;
use crate::queue;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::Value;
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub(crate) db: Connection,
    refresh_errors: RefCell<Vec<Error>>,
    /// What this process found main was put back from (`dropped.rs`), for
    /// the command to tell whoever runs it.
    dropped: RefCell<Vec<Value>>,
    /// The events up to this sequence number are to be made durable once
    /// the write under way has committed: its answer leaves the center
    /// (`hand_out`).
    hand_out_pending: Cell<i64>,
    /// The merge-rules fingerprint last verified against `meta.merge_rules`
    /// (`merges.rs`). Compared against the active fingerprint so `git.rest()`
    /// automatically re-checks if rules changed during a long wait.
    pub(crate) rules_checked: RefCell<Option<String>>,
    /// Immutable center machine UUID (`meta.machine`), cached for this process.
    machine_id: OnceCell<String>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror.rs` there).
    pub main_branch: String,
}

/// Main. A ref of the center's own and not a branch: git cannot check it
/// out as one, so it never moves under anybody's files. In git commands it
/// can be written `aigit/main`.
pub const MAIN: &str = "refs/aigit/main";

/// Raised only for a change an older program must not read; then the
/// steps in `migrate.rs` go.
const FORMAT: &str = "1";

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
CREATE TABLE IF NOT EXISTS dropped(
  landing TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  paths TEXT NOT NULL, main TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, time INTEGER NOT NULL, kind TEXT NOT NULL,
  change_id TEXT, data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS events_change_kind ON events(change_id, seq, kind);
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
CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, digest TEXT NOT NULL, response TEXT NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS asked(
  request_id TEXT PRIMARY KEY, entry INTEGER NOT NULL, version TEXT NOT NULL, digest TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS merges(
  rules TEXT NOT NULL, base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
  tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
  PRIMARY KEY(rules, base, ours, theirs));
CREATE TABLE IF NOT EXISTS origins(
  change_id TEXT PRIMARY KEY, dir TEXT NOT NULL, time INTEGER NOT NULL,
  machine TEXT, dir_id TEXT, git_dir TEXT, attached INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS stale(id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS diffs(
  a TEXT NOT NULL, b TEXT NOT NULL, paths TEXT NOT NULL, links TEXT NOT NULL,
  kinds TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS merges_time ON merges(time);
CREATE INDEX IF NOT EXISTS diffs_time ON diffs(time);
CREATE INDEX IF NOT EXISTS requests_time ON requests(time);
";

/// Indexes over columns an older center gains only in `migrate.rs`: made
/// after the migration steps, so that an older center has those columns.
pub(crate) const LATE_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS origins_attached ON origins(machine, dir_id) WHERE attached=1;
";

/// What `SCHEMA` and the migration steps (`migrate.rs`) together are, in the
/// 31 bits SQLite keeps for it (`user_version`).
pub(crate) fn schema_mark() -> i64 {
    let h = fnv_more(fnv(SCHEMA.as_bytes()), b"\0");
    let h = crate::migrate::hash_steps(h);
    let h = fnv_more(fnv_more(h, LATE_INDEXES.as_bytes()), b"\0");
    (h & 0x7fff_ffff) as i64
}

impl Store {
    /// The shared git directory of the repository that contains `start`.
    pub fn common_dir(start: &Path) -> Result<PathBuf> {
        Store::common_of(&Git::around(start), start)
    }

    fn common_of(git: &Git, start: &Path) -> Result<PathBuf> {
        let Some(found) = git.discover_repo()? else {
            return err("not_a_repo", format!("{} 不在 git 仓库里", start.display()));
        };
        usable_dir(&found.common)
    }

    /// Create the data directory, and say which branch main starts from:
    /// `main`, or what was set before, or the branch the directory `from`
    /// is on. Safe to run again: a center that exists is not changed.
    pub fn init(common: &Path, from: &Path, main: Option<&str>) -> Result<Store> {
        let git = Git::new(common);
        let dir = common.join("aigit");
        let set = git.config("aigit.main")?;
        let branch = if git.ref_commit(MAIN)?.is_some() {
            let branch = set.unwrap_or_else(|| "main".to_string());
            if main.is_some_and(|asked| asked != branch) {
                let text = format!(
                    "这个仓库的中心已经建好，主干是从分支 {branch} 开始的；--main 只在建中心时用"
                );
                return err("exists", text);
            }
            branch
        } else {
            // The whole name, not the short one: with a tag of the same
            // name about, git shortens `refs/heads/main` to `heads/main`.
            let head = git
                .at(from)
                .exec(&["symbolic-ref", "--quiet", "HEAD"], &[], None)?;
            let on = head.stdout.trim().strip_prefix("refs/heads/");
            let on = on.filter(|_| head.code == 0).map(str::to_string);
            let Some(branch) = main.map(str::to_string).or(set).or(on.clone()) else {
                let text = "这个目录的 HEAD 不在分支上：用 --main <分支> 说主干从哪个分支开始";
                return err("no_branch", text);
            };
            if git.ref_commit("refs/heads/aigit/main")?.is_some() {
                let text = "已经有一个叫 aigit/main 的分支，它和主干 aigit/main 在 git 里重名。先给它改个名字";
                return err("name", text);
            }
            let branch_ref = format!("refs/heads/{branch}");
            if git.ref_commit(&branch_ref)?.is_none() {
                if on.as_deref() != Some(branch.as_str()) {
                    return err("no_branch", format!("没有分支 {branch}"));
                }
                // HEAD is on it and it has no commit: a new repository. The
                // branch starts from an empty commit, made only if there is
                // still none: a first commit made at this moment stays.
                let tree = git.empty_tree()?;
                let first = git.commit_tree(&tree, &[], "init\n", &git.ident(), now())?;
                git.create_ref_if_missing(&branch_ref, &first)?;
            }
            git.config_set("aigit.main", &branch)?;
            branch
        };
        std::fs::create_dir_all(dir.join("hooks"))?;
        let db = connect(&dir)?;
        ensure_schema(&db, true)?;
        let store = Store::with(git, dir, db, branch);
        store.machine_id()?;
        store.reconcile()?; // main starts here, where the branch is
        Ok(store)
    }

    fn with(git: Git, dir: PathBuf, db: Connection, main_branch: String) -> Store {
        Store {
            git,
            dir,
            db,
            refresh_errors: RefCell::default(),
            dropped: RefCell::default(),
            hand_out_pending: Cell::default(),
            rules_checked: RefCell::default(),
            machine_id: OnceCell::new(),
            main_branch,
        }
    }

    pub fn open(common: &Path) -> Result<Store> {
        Store::open_with(Git::new(common))
    }

    fn open_with(git: Git) -> Result<Store> {
        let dir = git.common.join("aigit");
        if !dir.join("state.db").is_file() {
            return err(
                "not_initialized",
                "这个仓库还没有 aigit 中心，先运行 aigit init",
            );
        }
        let db = connect(&dir)?;
        let format = meta_get(&db, "format")?;
        if format.as_deref() != Some(FORMAT) {
            let text = format!("数据目录的格式是 {format:?}，这个程序只认 {FORMAT}");
            return err("format", text);
        }
        // A table that only remembers answers may be newer than this center.
        // Looked at only when the center was last brought up to another
        // `SCHEMA` than this one: reading all of it is most of an open.
        let mark: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if mark != schema_mark() {
            ensure_schema(&db, false)?;
        }
        let main_branch = git.config("aigit.main")?.unwrap_or_else(|| "main".into());
        Ok(Store::with(git, dir, db, main_branch))
    }

    /// Open the center of the repository that contains `start`.
    /// What was found and opened on the way is kept for the work tree's
    /// questions (`Git::found_at`).
    pub fn discover(start: &Path) -> Result<Store> {
        let around = Git::around(start);
        let common = Store::common_of(&around, start)?;
        Store::open_with(around.found_at(&common))
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Write one metadata key in a write transaction.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.write(|db| meta_set(db, key, value))
    }

    /// Write several metadata keys atomically in one write transaction.
    pub fn set_metas(&self, pairs: &[(&str, &str)]) -> Result<()> {
        self.write(|db| {
            for (k, v) in pairs {
                meta_set(db, k, v)?;
            }
            Ok(())
        })
    }

    /// Delete metadata keys atomically in one write transaction.
    pub fn delete_metas(&self, keys: &[&str]) -> Result<()> {
        self.write(|db| {
            let mut stmt = db.prepare_cached("DELETE FROM meta WHERE key=?1")?;
            for key in keys {
                stmt.execute([key])?;
            }
            Ok(())
        })
    }

    /// Compare-and-swap one metadata key atomically. Returns whether the write happened.
    pub fn cas_meta(&self, key: &str, expected: Option<&str>, value: &str) -> Result<bool> {
        self.write(|db| {
            if meta_get(db, key)?.as_deref() != expected {
                return Ok(false);
            }
            meta_set(db, key, value)?;
            Ok(true)
        })
    }

    /// Like `cas_meta`, waiting for the commit to reach disk (`synchronous=FULL`).
    /// Used when recording `branch_seen:<main>` after moving `refs/heads/<main>`,
    /// so a power cut after a command returns cannot lose it and mistake a later
    /// `git reset` for an un-followed branch.
    pub fn cas_meta_durable(&self, key: &str, expected: Option<&str>, value: &str) -> Result<bool> {
        debug_assert!(self.db.is_autocommit(), "durable inside a write");
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.cas_meta(key, expected, value);
        let reset = self.db.execute_batch("PRAGMA synchronous=NORMAL");
        let written = written?;
        reset?;
        Ok(written)
    }

    /// Atomically initialize `key` to the current newest event sequence if absent.
    pub fn init_meta_to_last_event(&self, key: &str) -> Result<bool> {
        self.write(|db| {
            let last: i64 =
                db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
            meta_new(db, key, &last.to_string())
        })
    }

    /// Atomically record `branch_note` and, when `emit` is `Some`, emit one `branch_apart` event.
    pub fn record_branch_apart(
        &self,
        note_key: &str,
        note_value: &str,
        emit: Option<Value>,
    ) -> Result<()> {
        self.write(|db| {
            if let Some(data) = emit {
                event(db, "branch_apart", None, data)?;
            }
            meta_set(db, note_key, note_value)
        })
    }

    /// Record a `dir_connected` event (`change` is `null`) after a work directory
    /// is connected to this center.
    pub fn record_dir_connected(&self, dir: &str, branch: Option<&str>) -> Result<i64> {
        let machine = self.machine_id()?;
        let data = serde_json::json!({
            "dir": dir,
            "branch": branch,
            "machine": machine,
        });
        self.write(|db| event(db, "dir_connected", None, data))
    }

    /// Whether the queue has an active (`queued`/`asking`/`landing`) entry.
    pub fn has_queue_work(&self) -> Result<bool> {
        queue::has_work(&self.db)
    }

    /// Atomically advance a monotonic spread-owed generation token.
    pub fn bump_spread_owed(&self, gen_key: &str, owed_key: &str) -> Result<()> {
        self.write(|db| {
            let prev_gen = meta_get(db, gen_key)?
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let prev_owed = meta_get(db, owed_key)?
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let next = (prev_gen.max(prev_owed) + 1).to_string();
            meta_set(db, gen_key, &next)?;
            meta_set(db, owed_key, &next)
        })
    }

    /// Clear `owed_key` atomically only if its token matches `token`, no queue
    /// work remains, and (when provided) `seen_check`'s key matches expected main.
    pub fn clear_spread_owed(
        &self,
        owed_key: &str,
        token: &str,
        seen_check: Option<(&str, &str)>,
    ) -> Result<()> {
        self.write(|db| {
            if meta_get(db, owed_key)?.as_deref() != Some(token) {
                return Ok(());
            }
            if queue::has_work(db)? {
                return Ok(());
            }
            if let Some((seen_key, main)) = seen_check
                && meta_get(db, seen_key)?.as_deref() != Some(main)
            {
                return Ok(());
            }
            meta_set(db, owed_key, "")
        })
    }

    /// Whether `commit` is an active (unreverted) landing on main.
    pub fn is_live_landing(&self, commit: &str) -> Result<bool> {
        db::is_live_landing(&self.db, commit)
    }

    /// Make sure the events up to `seq` survive a power cut. Commits are not
    /// each waited onto the disk (`synchronous=NORMAL`: as with git, the last
    /// moments before a power cut may be lost). Sequence numbers that leave
    /// the center must not be, or they would be given again to other events
    /// and whoever kept count would pass those by. One wait covers many.
    pub fn durable_to(&self, seq: i64) -> Result<()> {
        self.durable("events_durable", seq)
    }

    /// The events up to this sequence number are on the disk.
    pub fn durable_events(&self) -> Result<i64> {
        self.durable_at("events_durable")
    }

    fn durable_at(&self, key: &str) -> Result<i64> {
        Ok(meta_get(&self.db, key)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// The answer of the write under way leaves the center, and must not be
    /// lost to a power cut: a queue number handed out would be given again
    /// to the next request, a request said to be canceled could land, a
    /// version said to be put in place of another could come back as the
    /// old one. Every such write says it with an event, so this is the same
    /// line as for events (`events_durable`): everything up to the newest
    /// event, made durable once the outermost write has committed. One wait
    /// covers many, and the events read next need no wait of their own.
    pub(crate) fn hand_out(&self, db: &Connection) -> Result<()> {
        let newest: i64 =
            db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
        if self.db.is_autocommit() {
            return self.durable_to(newest);
        }
        self.hand_out_pending
            .set(self.hand_out_pending.get().max(newest));
        Ok(())
    }

    /// Everything written up to now is on the disk, and `key` says up to `seq`.
    /// Only ever raised: looked at again inside the write, so two that race
    /// cannot put it back below what the other made durable (wdreview M11).
    fn durable(&self, key: &str, seq: i64) -> Result<()> {
        if seq <= 0 || self.durable_at(key)? >= seq {
            return Ok(());
        }
        test_pause("durable_checked");
        // The level of waiting is the connection's, taken at commit: an
        // outer write would commit without it.
        debug_assert!(self.db.is_autocommit(), "durable inside a write");
        // Written only this way, so what it says is on the disk, and so is
        // everything written before it.
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        // Read again under the lock, and only ever raised (M11). A number
        // past the newest event was never handed out by us (a `since` past
        // the end comes back as its `next`): nothing to make durable.
        let written = self.write(|db| {
            let now: i64 = meta_get(db, key)?.and_then(|v| v.parse().ok()).unwrap_or(0);
            let top: i64 =
                db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
            if now < seq && seq <= top {
                meta_set(db, key, &seq.to_string())?;
            }
            Ok(())
        });
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
    }

    /// Run `f` as one write transaction. Nested writes use savepoints.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.db.is_autocommit() {
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            let value = f(&tx).and_then(|value| {
                tx.commit()?;
                Ok(value)
            });
            // Numbers of a write that did not commit were never handed out.
            let pending = self.hand_out_pending.replace(0);
            let value = value?;
            self.durable_to(pending)?;
            return Ok(value);
        }
        // SQLite resolves a repeated savepoint name to the innermost one.
        self.db.execute_batch("SAVEPOINT aigit_write")?;
        let result = f(&self.db).and_then(|value| {
            self.db.execute_batch("RELEASE aigit_write")?;
            Ok(value)
        });
        if result.is_err() {
            let _ = self
                .db
                .execute_batch("ROLLBACK TO aigit_write; RELEASE aigit_write");
        }
        result
    }

    /// Open a lock file in the data directory without locking it yet (`try_take` / `lock`).
    pub(crate) fn open_lock(&self, name: &str) -> Result<std::fs::File> {
        Ok(lock_at(&self.dir.join(name))?)
    }

    /// Alias kept for `queue/runner.rs` (outside this split scope).
    pub(crate) fn lock_file(&self, name: &str) -> Result<std::fs::File> {
        self.open_lock(name)
    }

    pub fn new_id(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?)
    }

    /// This machine's random id (`meta` key `"machine"`), created on first use
    /// and cached in-process (immutable once created).
    /// Shared by `Aigit-Machine` trailers and `publish`'s `dir.machine`.
    pub fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.get() {
            return Ok(id.clone());
        }
        let id = match self.meta(crate::names::MACHINE_META)? {
            Some(id) => id,
            None => {
                let id = self.new_id()?;
                self.write(|db| meta_new(db, crate::names::MACHINE_META, &id).map(|_| ()))?;
                self.meta(crate::names::MACHINE_META)?.unwrap_or(id)
            }
        };
        let _ = self.machine_id.set(id.clone());
        Ok(id)
    }

    pub fn config_secs(&self, key: &str, default: u64) -> Duration {
        self.git.config_secs(key, default)
    }

    /// Advisory failures after main was recorded, for the caller to report.
    pub fn take_refresh_errors(&self) -> Vec<Error> {
        self.refresh_errors.take()
    }

    /// The `landings_dropped` events this process recorded: main was found
    /// put back with git from landings that others may bring back.
    pub fn take_dropped(&self) -> Vec<Value> {
        self.dropped.take()
    }
}

/// Create/upgrade schema tables, run column migrations and backfills, and
/// update `PRAGMA user_version` in one atomic transaction. If a power cut
/// loses this transaction before it reaches disk, `user_version` stays at the
/// old mark and the next open runs the migration again cleanly.
fn ensure_schema(db: &Connection, write_format: bool) -> Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    crate::migrate::apply(&tx)?;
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

fn connect(dir: &Path) -> Result<Connection> {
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
