//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
pub(crate) mod compat;
mod db;
mod origins;
mod reconcile;
mod schema;

pub use compat::{DIR_META_MIGRATED, LegacyOrigin};
pub use db::{failpoint, lock_at, now, test_pause, try_take, usable_dir};
pub use origins::LocalOrigin;

pub(crate) use db::{
    column, event, fnv, live_landing, mark_stale, meta_get, meta_new, meta_set, one, parsed, row,
    rows,
};
pub(crate) use origins::origin_json;
pub(crate) use reconcile::landed_candidate;
pub(crate) use schema::schema_mark;
use schema::{FORMAT, connect, ensure_schema};
#[cfg(test)]
pub(crate) use schema::{LATE_INDEXES, SCHEMA};

use crate::error::{Error, Result, err};
use crate::git::Git;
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
    /// Whether the write under way handed out state (e.g. a request-id
    /// withdrawal) that must be fsynced even when no new event row was added.
    hand_out_flush: Cell<bool>,
    /// The merge-rules fingerprint last verified against `meta.merge_rules`
    /// (`merges/`). Compared against the active fingerprint so `git.rest()`
    /// automatically re-checks if rules changed during a long wait.
    pub(crate) rules_checked: RefCell<Option<String>>,
    /// Immutable center machine UUID (`meta.machine`), cached for this process.
    machine_id: OnceCell<String>,
    /// The `refs/aigit/main` commit this process has already reconciled (with
    /// clean conflict refresh and no deferred dropped check). Cleared when main
    /// moves or `clear_reconcile_cache()` is called.
    reconciled_main: RefCell<Option<String>>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror/` there).
    pub main_branch: String,
}

/// Main. A ref of the center's own and not a branch: git cannot check it
/// out as one, so it never moves under anybody's files. In git commands it
/// can be written `aigit/main`.
pub const MAIN: &str = "refs/aigit/main";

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
                git.update_ref(&branch_ref, &first, Some(""), None)?
                    .require_moved(&branch_ref)?;
            }
            git.config_set("aigit.main", &branch)?;
            branch
        };
        std::fs::create_dir_all(dir.join("hooks"))?;
        let db = connect(&dir)?;
        ensure_schema(&db, true)?;
        let store = Store::with(git, dir, db, branch);
        store.machine_id()?;
        store.reconcile_for_write()?; // main starts here, where the branch is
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
            hand_out_flush: Cell::default(),
            rules_checked: RefCell::default(),
            machine_id: OnceCell::new(),
            reconciled_main: RefCell::default(),
            main_branch,
        }
    }

    /// Forget which main commit this process already reconciled (for long-lived
    /// callers such as `aigit request --stream` between requests).
    pub fn clear_reconcile_cache(&self) {
        self.reconciled_main.borrow_mut().take();
    }

    /// Re-read config-derived fields after repository configuration changed.
    pub fn reload_config(&mut self) -> Result<()> {
        self.git.rest();
        self.rules_checked.borrow_mut().take();
        self.main_branch = self
            .git
            .config("aigit.main")?
            .unwrap_or_else(|| "main".into());
        Ok(())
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

    /// Whether the queue has work (`WORKED_ON` or a `waiting` entry due for re-ask).
    pub fn has_queue_work(&self) -> Result<bool> {
        crate::overdue::has_work_now(self)
    }

    /// Whether `commit` is recorded as a landing on main (live or already reverted).
    pub fn has_landing(&self, commit: &str) -> Result<bool> {
        db::has_landing(&self.db, commit)
    }

    /// Whether `commit` is an active (unreverted) landing on main.
    pub(crate) fn is_live_landing(&self, commit: &str) -> Result<bool> {
        db::is_live_landing(&self.db, commit)
    }

    /// Subset of `heads` that match `versions.head` of at least one live
    /// (unreverted) landing on main.
    pub fn live_landed_heads(&self, heads: &[&str]) -> Result<std::collections::HashSet<String>> {
        db::live_landed_heads(&self.db, heads)
    }

    /// Resolve a change id or unique hex prefix to its full id (`publish::resolve`).
    pub fn resolve_change(&self, prefix: &str) -> Result<String> {
        crate::publish::resolve(&self.db, prefix)
    }

    /// One change's state and versions in sequence order, or `None` if absent.
    pub fn change_versions(&self, change: &str) -> Result<Option<crate::publish::ChangeVersions>> {
        crate::publish::change_versions(self, change)
    }

    /// One change's title and latest version's `labels` JSON, or `None` if absent.
    pub fn change_meta(&self, change: &str) -> Result<Option<(String, Value)>> {
        crate::publish::change_meta(self, change)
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
            if newest > 0 && self.durable_at("events_durable")? < newest {
                return self.durable_to(newest);
            }
            return self.flush_wal();
        }
        self.hand_out_pending
            .set(self.hand_out_pending.get().max(newest));
        self.hand_out_flush.set(true);
        Ok(())
    }

    /// Force a `PRAGMA synchronous=FULL` WAL flush when a handed-out state
    /// change did not add a new event row above `events_durable`.
    fn flush_wal(&self) -> Result<()> {
        debug_assert!(self.db.is_autocommit(), "flush_wal inside a write");
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.write(|db| {
            let top: i64 =
                db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
            let cur: i64 = meta_get(db, "events_durable")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            meta_set(db, "events_durable", &cur.max(top).to_string())
        });
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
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

    /// One read: all of `f` sees the database as it was at one moment (one WAL
    /// snapshot), whatever others write meanwhile. Inside a write it is that
    /// write's view already.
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
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.db.is_autocommit() {
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            let value = f(&tx).and_then(|value| {
                tx.commit()?;
                Ok(value)
            });
            // Numbers of a write that did not commit were never handed out.
            let pending = self.hand_out_pending.replace(0);
            let flush = self.hand_out_flush.replace(false);
            let value = value?;
            if pending > 0 && self.durable_at("events_durable")? < pending {
                self.durable_to(pending)?;
            } else if flush {
                self.flush_wal()?;
            }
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

    /// Exclusively lock `name` in the data directory (blocking), failing fast
    /// with `nested` if held by a live ancestor in `AIGIT_LOCKS`.
    pub(crate) fn take_lock(&self, name: &str) -> Result<crate::locks::LockGuard> {
        crate::locks::LockGuard::take(&self.dir.join(name))
    }

    /// Try to exclusively lock `name` in the data directory without blocking.
    pub(crate) fn try_take_lock(&self, name: &str) -> Result<Option<crate::locks::LockGuard>> {
        crate::locks::LockGuard::try_take(&self.dir.join(name))
    }

    /// Exclusively lock `name` in the data directory, blocking up to `timeout`
    /// without polling. Returns `Ok(None)` if it stayed busy, or `Err("nested")`
    /// if held by a live ancestor in `AIGIT_LOCKS`.
    pub(crate) fn take_lock_timeout(
        &self,
        name: &str,
        timeout: Duration,
    ) -> Result<Option<crate::locks::LockGuard>> {
        crate::locks::LockGuard::take_timeout(&self.dir.join(name), timeout)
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
