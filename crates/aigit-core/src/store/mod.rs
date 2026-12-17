//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
#[cfg(not(feature = "native-store"))]
mod db;
#[cfg(not(feature = "native-store"))]
mod history;
mod history_diff;
#[cfg(feature = "native-store")]
mod history_native;
pub(crate) mod landings;
#[cfg(feature = "native-store")]
pub(crate) mod native;
mod origins;
mod reconcile;
#[cfg(not(feature = "native-store"))]
mod schema;
mod trunk_step;

pub(crate) use crate::git::MAIN;
pub(crate) use crate::platform::{failpoint, now, test_pause, usable_dir};
#[cfg(not(feature = "native-store"))]
pub(crate) use db::{
    column, event, fnv, mark_stale, meta_get, meta_new, meta_set, one, parsed, row, rows,
};
#[cfg(feature = "native-store")]
pub(crate) use native::{
    column, event, fnv, mark_stale, meta_get, meta_new, meta_set, one, parsed, row, rows,
};
pub(crate) use origins::origin_json;
pub(crate) use reconcile::{MainTransition, TRUNK_MAIN};
#[cfg(all(test, not(feature = "native-store")))]
pub(crate) use schema::SCHEMA;
#[cfg(not(feature = "native-store"))]
use schema::{
    check_db_format, check_existing_db_format, configure_wal, connect, ensure_schema, open_raw,
    schema_is_current,
};

use crate::error::{Error, Result, err};
use crate::git::Git;
#[cfg(feature = "native-store")]
use aigit_store::Database;
#[cfg(not(feature = "native-store"))]
use rusqlite::{Transaction, TransactionBehavior};
#[cfg(feature = "native-store")]
pub(crate) type Connection = Database;
#[cfg(not(feature = "native-store"))]
pub(crate) type Connection = rusqlite::Connection;
use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(feature = "native-store")]
fn init_backend(dir: &Path) -> Result<Connection> {
    native::init(dir)
}

#[cfg(feature = "native-store")]
fn check_existing_backend(dir: &Path) -> Result<()> {
    native::check_existing_db_format(dir)
}

#[cfg(not(feature = "native-store"))]
fn check_existing_backend(dir: &Path) -> Result<()> {
    schema::check_existing_db_format(dir)
}

#[cfg(not(feature = "native-store"))]
fn init_backend(dir: &Path) -> Result<Connection> {
    let db = schema::connect(dir)?;
    schema::ensure_schema(&db, true)?;
    Ok(db)
}

#[cfg(feature = "native-store")]
fn open_backend(dir: &Path) -> Result<Connection> {
    native::open(dir)
}

#[cfg(not(feature = "native-store"))]
fn open_backend(dir: &Path) -> Result<Connection> {
    let db = schema::open_raw(dir)?;
    schema::check_db_format(&db, false)?;
    schema::configure_wal(&db)?;
    let mark: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if mark != schema::schema_mark() && !schema::schema_is_current(&db)? {
        schema::ensure_schema(&db, false)?;
    }
    Ok(db)
}

#[cfg(not(feature = "native-store"))]
const EVENTS_DURABLE: &str = "events_durable";

/// Guard that suppresses SQLite's synchronous WAL auto-checkpoint while
/// `queue.lock` is held so `tx.commit()` inside the lock never stalls on
/// `fsync(state.db)`. Restores `wal_autocheckpoint` when dropped so the
/// subsequent out-of-lock commit (`finish_conflicts` / `ensure_events_durable`)
/// checkpoints normally outside `queue.lock`.
#[cfg(not(feature = "native-store"))]
pub(crate) struct WalCheckpointDefer<'a> {
    store: &'a Store,
}

#[cfg(not(feature = "native-store"))]
impl Drop for WalCheckpointDefer<'_> {
    fn drop(&mut self) {
        let _ = self
            .store
            .db
            .execute_batch(&format!("PRAGMA wal_autocheckpoint={};", schema::LOG_PAGES));
    }
}

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub(crate) db: Connection,
    /// State that belongs to one request/stream turn. It is deliberately
    /// grouped apart from the durable database handle so the request
    /// boundary is visible in the type rather than spread across fields.
    pub(crate) request: RequestState,
    /// Immutable center machine UUID (`meta.machine`), cached for this process.
    machine_id: OnceCell<String>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror/` there).
    pub(crate) main_branch: String,
}

#[derive(Default)]
pub(crate) struct RequestState {
    pub(crate) refresh_errors: RefCell<Vec<Error>>,
    /// Merge-rules fingerprint last checked against `meta.merge_rules`.
    pub(crate) rules_checked: RefCell<Option<String>>,
    /// Main commit already reconciled with a clean conflict refresh.
    pub(crate) reconciled_main: RefCell<Option<String>>,
}

impl RequestState {
    fn clear(&self) {
        self.rules_checked.borrow_mut().take();
        self.reconciled_main.borrow_mut().take();
    }
}

impl Store {
    /// The shared git directory of the repository that contains `start`.
    #[cfg(test)]
    pub(crate) fn common_dir(start: &Path) -> Result<PathBuf> {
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
        if dir.join("state.db").is_file() {
            check_existing_backend(&dir)?;
        }
        let had_main_ref = git.ref_commit(MAIN)?.is_some();
        let set = git.config("aigit.main")?;
        let branch = if had_main_ref {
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
                git.update_ref(&branch_ref, &first, Some(""), None)?
                    .require_moved(&branch_ref)?;
            }
            git.config_set("aigit.main", &branch)?;
            branch
        };
        std::fs::create_dir_all(dir.join("hooks"))?;
        let db = init_backend(&dir)?;
        let store = Store::with(git, dir, db, branch);
        store.machine_id()?;
        store.reconcile()?;
        // Events the opening reconcile wrote leave through this command, not a request.
        #[cfg(not(feature = "native-store"))]
        store.ensure_events_durable()?;
        #[cfg(feature = "native-store")]
        store.flush_events()?;
        Ok(store)
    }

    fn with(git: Git, dir: PathBuf, db: Connection, main_branch: String) -> Store {
        Store {
            git,
            dir,
            db,
            request: RequestState::default(),
            machine_id: OnceCell::new(),
            main_branch,
        }
    }

    /// Mark the end of one request on a long-lived `Store` handle (e.g.
    /// `aigit request --stream` between lines), clearing all per-request
    /// caches: reconcile cache, checked merge-rules mark, and `Git`'s
    /// config/merge-policy cache.
    pub fn done(&self) {
        self.request.clear();
        self.git.rest();
    }

    pub fn open(common: &Path) -> Result<Store> {
        Store::open_with(Git::new(common))
    }

    /// Open a center sharing an existing [`Git`] handle (its object/config caches).
    pub fn open_with(git: Git) -> Result<Store> {
        let dir = git.common.join("aigit");
        if !dir.join("state.db").is_file() {
            return err(
                "not_initialized",
                "这个仓库还没有 aigit 中心，先运行 aigit init",
            );
        }
        // Only run DDL if required tables, columns, or indexes are actually
        // missing; never rewrite `PRAGMA user_version` on open (R-45).
        let db = open_backend(&dir)?;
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

    pub(crate) fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Record a `dir_connected` event (`change` is `null`) and return its
    /// sequence number (`op: "connect"`). Durability is handled by `request::handle`.
    pub(crate) fn record_dir_connected(
        &self,
        dir: &str,
        dir_id: Option<&str>,
        branch: Option<&str>,
    ) -> Result<i64> {
        let machine = self.machine_id()?;
        let mut data = serde_json::json!({
            "dir": dir,
            "branch": branch,
            "machine": machine,
        });
        if let Some(id) = dir_id {
            data["dir_id"] = serde_json::json!(id);
        }
        self.write(|db| event(db, "dir_connected", None, data))
    }

    /// Single-query summary for `op: "main"`: `(last_event, wanted, events_durable, machine_id)`.
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn main_summary(&self) -> Result<(i64, i64, i64, String)> {
        let sql = "SELECT COALESCE((SELECT MAX(seq) FROM events), 0),
                          (SELECT COUNT(*) FROM queue WHERE outcome IS NULL),
                          COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0),
                          (SELECT value FROM meta WHERE key='machine')";
        let (last_event, wanted, durable, machine): (i64, i64, i64, Option<String>) = self
            .db
            .prepare_cached(sql)?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let machine = match machine {
            Some(id) => {
                let _ = self.machine_id.set(id.clone());
                id
            }
            None => self.machine_id()?,
        };
        Ok((last_event, wanted, durable, machine))
    }

    /// Single-query `(MAX(events.seq), meta['events_durable'])` watermark lookup.
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn event_watermarks_in(db: &Connection) -> Result<(i64, i64)> {
        let sql = "SELECT COALESCE((SELECT MAX(seq) FROM events), 0),
                          COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)";
        Ok(db
            .prepare_cached(sql)?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// Whether `commit` is an active (unreverted) landing commit on trunk.
    pub(crate) fn is_live_landing(&self, commit: &str) -> Result<bool> {
        landings::is_commit_live(&self.db, commit)
    }

    /// Single durability gate before a reply leaves `request::handle`: if any
    /// event row in `events` is newer than `meta['events_durable']`, flush the
    /// WAL with `PRAGMA synchronous=FULL` and advance `events_durable` to
    /// `MAX(seq)`. No-op when `MAX(seq) <= events_durable`.
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn ensure_events_durable(&self) -> Result<()> {
        let (newest, durable) = Self::event_watermarks_in(&self.db)?;
        if newest <= 0 || newest <= durable {
            return Ok(());
        }
        test_pause("durable_checked");
        // Only ever raised, checked again inside the write lock (M11).
        self.write_full(|db| {
            db.prepare_cached(
                "INSERT INTO meta(key, value)
                 SELECT ?1, CAST(top AS TEXT)
                 FROM (SELECT COALESCE(MAX(seq), 0) AS top FROM events)
                 WHERE top > COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key=?1), 0)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )?
            .execute([EVENTS_DURABLE])?;
            Ok(())
        })
    }

    /// Suppress automatic WAL checkpoints on this connection until the returned
    /// guard is dropped (used while holding `queue.lock`).
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn defer_wal_checkpoint(&self) -> Result<WalCheckpointDefer<'_>> {
        self.db.execute_batch("PRAGMA wal_autocheckpoint=0;")?;
        Ok(WalCheckpointDefer { store: self })
    }

    /// Run one write transaction with `PRAGMA synchronous=FULL`, restoring
    /// `NORMAL` afterward so everything written up to commit is on disk.
    #[cfg(not(feature = "native-store"))]
    fn write_full(&self, f: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
        // The level of waiting is the connection's, taken at commit: an
        // outer write would commit without it.
        debug_assert!(self.db.is_autocommit(), "write_full inside a write");
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.write(f);
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
    }

    /// One read: all of `f` sees the database as it was at one moment (one WAL
    /// snapshot), whatever others write meanwhile. Inside a write it is that
    /// write's view already.
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn read_snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&self.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&self.db);
        let value = f(db)?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(value)
    }

    /// Run `f` as one write transaction. Nested writes use savepoints.
    #[cfg(not(feature = "native-store"))]
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.db.is_autocommit() {
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            let value = f(&tx)?;
            tx.commit()?;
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

    /// Try to exclusively lock `name` in the data directory without blocking.
    pub(crate) fn try_take_lock(&self, name: &str) -> Result<Option<crate::platform::LockGuard>> {
        crate::platform::LockGuard::try_take(&self.dir.join(name))
    }

    /// Exclusively lock `name` in the data directory, blocking up to `timeout`
    /// without polling. Returns `Ok(None)` if it stayed busy, or `Err("nested")`
    /// if held by a live ancestor in `AIGIT_LOCKS`.
    pub(crate) fn take_lock_timeout(
        &self,
        name: &str,
        timeout: Duration,
    ) -> Result<Option<crate::platform::LockGuard>> {
        crate::platform::LockGuard::take_timeout(&self.dir.join(name), timeout)
    }

    /// This machine's random id (`meta` key `"machine"`), created on first use
    /// and cached in-process (immutable once created).
    /// Shared by `Aigit-Machine` trailers and `publish`'s `dir.machine`.
    pub(crate) fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.get() {
            return Ok(id.clone());
        }
        let id = match self.meta(crate::names::MACHINE_META)? {
            Some(id) => id,
            None => {
                let id = crate::names::new_id()?;
                self.write(|db| meta_new(db, crate::names::MACHINE_META, &id).map(|_| ()))?;
                self.meta(crate::names::MACHINE_META)?.unwrap_or(id)
            }
        };
        let _ = self.machine_id.set(id.clone());
        Ok(id)
    }

    /// Advisory failures after main was recorded, drained at the end of each
    /// kernel request and attached as `warnings`.
    pub(crate) fn take_refresh_errors(&self) -> Vec<Error> {
        self.request.refresh_errors.take()
    }
}
