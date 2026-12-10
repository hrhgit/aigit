//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
mod db;
mod origins;
mod reconcile;
mod schema;
pub(crate) mod upgrade;

pub(crate) use crate::git::MAIN;
pub(crate) use crate::platform::{failpoint, now, test_pause, usable_dir};
pub(crate) use db::{
    column, event, fnv, live_landing, mark_stale, max_event_seq, meta_get, meta_new, meta_set, one,
    parsed, row, rows,
};
pub(crate) use origins::origin_json;
pub(crate) use reconcile::landed_candidate;
#[cfg(test)]
pub(crate) use schema::SCHEMA;
pub(crate) use schema::schema_mark;
use schema::{
    check_existing_db_format, check_format, configure_wal, connect, ensure_schema, open_raw,
};

use crate::error::{Error, Result, err};
use crate::git::Git;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

const EVENTS_DURABLE: &str = "events_durable";

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub(crate) db: Connection,
    refresh_errors: RefCell<Vec<Error>>,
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
    /// clean conflict refresh). Cleared when main moves or `done()` is called.
    reconciled_main: RefCell<Option<String>>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror/` there).
    pub(crate) main_branch: String,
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
            check_existing_db_format(&dir)?;
        }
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
            hand_out_pending: Cell::default(),
            hand_out_flush: Cell::default(),
            rules_checked: RefCell::default(),
            machine_id: OnceCell::new(),
            reconciled_main: RefCell::default(),
            main_branch,
        }
    }

    /// Mark the end of one request on a long-lived `Store` handle (only
    /// `aigit request --stream` between lines), clearing per-request reconcile
    /// state. One-shot commands do not need to call this.
    pub fn done(&self) {
        self.reconciled_main.borrow_mut().take();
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
        let db = open_raw(&dir)?;
        let format = meta_get(&db, "format")?;
        check_format(format.as_deref())?;
        configure_wal(&db)?;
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

    pub(crate) fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Record a `dir_connected` event (`change` is `null`) and flush it to disk
    /// before returning its sequence number (`op: "connect"`).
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
        self.write(|db| {
            let seq = event(db, "dir_connected", None, data)?;
            self.hand_out(db)?;
            Ok(seq)
        })
    }

    /// Single-query summary for `op: "main"`: `(last_event, wanted, events_durable, machine_id)`.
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

    /// Whether `commit` is an active (unreverted) landing on main.
    pub(crate) fn is_live_landing(&self, commit: &str) -> Result<bool> {
        db::is_live_landing(&self.db, commit)
    }

    /// Make sure the events up to `seq` survive a power cut. Commits are not
    /// each waited onto the disk (`synchronous=NORMAL`: as with git, the last
    /// moments before a power cut may be lost). Sequence numbers that leave
    /// the center must not be, or they would be given again to other events
    /// and whoever kept count would pass those by. One wait covers many.
    /// Only ever raised: looked at again inside the write, so two that race
    /// cannot put it back below what the other made durable (wdreview M11).
    pub(crate) fn durable_to(&self, seq: i64) -> Result<()> {
        if seq <= 0 || self.durable_events()? >= seq {
            return Ok(());
        }
        self.flush_durable_to(seq)
    }

    /// Raise `events_durable` to `seq` when caller already observed `durable < seq`.
    pub(crate) fn flush_durable_to(&self, seq: i64) -> Result<()> {
        if seq <= 0 {
            return Ok(());
        }
        test_pause("durable_checked");
        // Written only this way, so what it says is on the disk, and so is
        // everything written before it. Checked again inside the write lock,
        // and only ever raised (M11). A number past the newest event is ignored.
        self.write_full(|db| {
            db.prepare_cached(
                "INSERT INTO meta(key, value)
                 SELECT ?1, CAST(?2 AS TEXT)
                 WHERE COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key=?1), 0) < ?2
                   AND ?2 <= COALESCE((SELECT MAX(seq) FROM events), 0)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )?
            .execute(rusqlite::params![EVENTS_DURABLE, seq])?;
            Ok(())
        })
    }

    /// The events up to this sequence number are on the disk.
    pub(crate) fn durable_events(&self) -> Result<i64> {
        Self::durable_in(&self.db)
    }

    fn durable_in(db: &Connection) -> Result<i64> {
        Ok(meta_get(db, EVENTS_DURABLE)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// Run one write transaction with `PRAGMA synchronous=FULL`, restoring
    /// `NORMAL` afterward so everything written up to commit is on disk.
    fn write_full(&self, f: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
        // The level of waiting is the connection's, taken at commit: an
        // outer write would commit without it.
        debug_assert!(self.db.is_autocommit(), "write_full inside a write");
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.write(f);
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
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
        let newest = max_event_seq(db)?;
        if self.db.is_autocommit() {
            if newest > 0 && self.durable_events()? < newest {
                return self.durable_to(newest);
            }
            return self.flush_wal();
        }
        self.hand_out_pending
            .set(self.hand_out_pending.get().max(newest));
        self.hand_out_flush.set(true);
        Ok(())
    }

    /// Ensure every event written so far is durable on disk; no-op when
    /// `events_durable` already covers `MAX(seq)`.
    pub(crate) fn ensure_events_durable(&self) -> Result<()> {
        let newest = max_event_seq(&self.db)?;
        if newest > 0 && self.durable_events()? < newest {
            self.durable_to(newest)?;
        }
        Ok(())
    }

    /// Force a `PRAGMA synchronous=FULL` WAL flush when a handed-out state
    /// change did not add a new event row above `events_durable`.
    fn flush_wal(&self) -> Result<()> {
        self.write_full(|db| {
            let top = max_event_seq(db)?;
            let cur = Self::durable_in(db)?;
            meta_set(db, EVENTS_DURABLE, &cur.max(top).to_string())
        })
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
            if pending > 0 && self.durable_events()? < pending {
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
        self.refresh_errors.take()
    }
}
