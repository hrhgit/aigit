//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
use super::db::{event, mark_stale, meta_get, meta_set, rows};
use super::history::{ReplayContext, apply_batches, undo_commits};
use super::history_batch::expected_main_tables;
use super::{MAIN, Store, failpoint, test_pause};
use crate::error::{Error, Result, err};
use crate::git::{Git, MainDiff};
use crate::queue;
use rusqlite::Connection;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

/// Main as it is, next to what was recorded of it.
struct Seen {
    main: String,
    /// The main that was recorded last.
    last: Option<String>,
    /// Reachable step-batch diff from `last` to `main`.
    diff: MainDiff,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            main: String::new(),
            last: None,
            diff: MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
                full_replay: false,
                batches: Vec::new(),
            },
        }
    }
}

/// Main was found missing: it starts where `branch` is. Git is asked to make
/// the ref only if there is none: of two programs that both find none, one
/// starts it and the other finds it started. (Made without that check, the
/// second could put main back from where a landing had just taken it.)
fn start_main(git: &Git, branch: &str) -> Result<String> {
    test_pause("start_main");
    let Some(tip) = git.ref_commit(&format!("refs/heads/{branch}"))? else {
        // Started by someone else meanwhile, and the branch gone since.
        if let Some(main) = git.ref_commit(MAIN)? {
            return Ok(main);
        }
        let text = format!("主干 {MAIN} 不存在，也没有分支 {branch} 可以让它从那里开始");
        return err("no_main", text);
    };
    match git.update_ref(MAIN, &tip, Some(""), None)? {
        crate::git::RefUpdate::Moved | crate::git::RefUpdate::AlreadyThere => Ok(tip),
        crate::git::RefUpdate::Raced { now: Some(main) } => Ok(main),
        crate::git::RefUpdate::Raced { now: None } => {
            err("no_main", format!("没能建立主干 {MAIN}"))
        }
        crate::git::RefUpdate::LockBusy { detail } => match git.ref_commit(MAIN)? {
            Some(main) => Ok(main),
            None => {
                let e = Error::new("no_main", format!("没能建立主干 {MAIN}"));
                Err(e.with(json!({"detail": detail})))
            }
        },
    }
}

/// Single opening-pass entry point (called under `queue.lock` with `"pass_before_at"`).
fn opening_pass_locked(store: &Store, main: &str) -> Result<(String, bool)> {
    queue::pass_locked(store, main, "pass_before_at")
}

impl Store {
    /// Reconcile main (used by `Store::init` and unit tests).
    pub(crate) fn reconcile(&self) -> Result<String> {
        let (main, _) = self.opening_reconcile_unlocked(false)?;
        Ok(main)
    }

    /// Opening reconcile for requests that do not hold `queue.lock` across their
    /// body (`main`, `changes`, `events`, `queue`, `merge`, `publish`, `connect`).
    ///
    /// Reconciles `refs/aigit/main` at most once per request. Runs the opening
    /// queue `pass` when main moved, or always when `force_pass` (`op: "queue"`)
    /// while skipping cleanly if `queue.lock` is busy or the queue is empty.
    /// Returns `(main, queue_known_empty)`.
    pub(crate) fn opening_reconcile_unlocked(&self, force_pass: bool) -> Result<(String, bool)> {
        let rules_changed = self.sync_merge_rules()?;
        if rules_changed {
            self.reconciled_main.take();
        } else {
            let cached = self.reconciled_main.borrow().clone();
            if let Some(cached) = cached {
                if self.git.ref_commit(MAIN)?.as_deref() == Some(cached.as_str()) {
                    if !force_pass {
                        return Ok((cached, false));
                    }
                    if !queue::has_active(&self.db)? {
                        return Ok((cached, true));
                    }
                    if let Some(_lock) = self.try_take_lock("queue.lock")? {
                        let cur = self.meta("last_main")?.unwrap_or(cached);
                        let (fm, moved) = opening_pass_locked(self, &cur)?;
                        drop(_lock);
                        if moved {
                            return Ok((self.recorded(fm)?, false));
                        }
                        return Ok((fm, false));
                    }
                    return Ok((cached, false));
                }
                self.reconciled_main.take();
            }
        }
        let (mut main, mut main_moved) = self.record_main()?;
        let mut queue_empty = false;
        if main_moved || force_pass {
            if !queue::has_active(&self.db)? {
                queue_empty = true;
            } else if force_pass {
                if let Some(_lock) = self.try_take_lock("queue.lock")? {
                    let cur = self.meta("last_main")?.unwrap_or(main);
                    let (fm, moved) = opening_pass_locked(self, &cur)?;
                    main = fm;
                    main_moved |= moved;
                }
            } else {
                let _lock = crate::platform::LockGuard::take(&self.dir.join("queue.lock"))?;
                let cur = self.meta("last_main")?.unwrap_or(main);
                let (fm, moved) = opening_pass_locked(self, &cur)?;
                main = fm;
                main_moved |= moved;
            }
        }
        let main = self.finish_conflicts(main, main_moved)?;
        Ok((main, queue_empty))
    }

    /// Opening reconcile + opening `pass` while the caller already holds `queue.lock`
    /// (`enqueue`, `cancel`, `verdict`, `close`, `advance`).
    pub(crate) fn opening_reconcile_locked(&self) -> Result<(String, bool)> {
        if self.sync_merge_rules()? {
            self.reconciled_main.take();
        }
        let (mut main, mut main_moved) = self.record_main()?;
        if main_moved && queue::has_active(&self.db)? {
            let (fm, p_moved) = opening_pass_locked(self, &main)?;
            main = fm;
            main_moved |= p_moved;
        }
        Ok((main, main_moved))
    }

    /// Single place to refresh or catch up conflicts once `queue.lock` is not held.
    pub(crate) fn finish_conflicts(&self, main: String, main_moved: bool) -> Result<String> {
        if main_moved && !main.is_empty() {
            return self.recorded(main);
        }
        crate::conflict::catch_up(self);
        if !main.is_empty() && self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }

    /// Reconcile `refs/aigit/main` into SQLite without computing conflicts:
    /// when main is newer, conflicts are left owed (`stale` mark written in the
    /// same transaction) for `finish_conflicts` to compute after releasing
    /// `queue.lock`. Returns `(main, main_moved)`.
    pub(crate) fn record_main(&self) -> Result<(String, bool)> {
        // Main is read before the database is taken, so that nobody waits
        // for git. If someone else records a newer main in between, look
        // again. If that keeps happening, read with the database held:
        // slower for the others, but nobody gets in between, so it ends.
        let tries = if std::env::var_os("AIGIT_TEST_HELD").is_some() {
            0 // test hook: read with the database held straight away
        } else {
            4
        };
        for _ in 0..tries {
            let seen = self.look()?;
            if seen.last.as_deref() == Some(seen.main.as_str()) {
                return Ok((seen.main, false));
            }
            if self.write(|db| self.record(db, &seen))? {
                self.reconciled_main.borrow_mut().take();
                failpoint("after_main");
                return Ok((seen.main, true));
            }
        }
        let (main, news) = self.write(|db| {
            let seen = self.look()?;
            let news = seen.last.as_deref() != Some(seen.main.as_str());
            if news {
                self.record(db, &seen)?;
            }
            Ok((seen.main, news))
        })?;
        if news {
            self.reconciled_main.borrow_mut().take();
            failpoint("after_main");
        }
        Ok((main, news))
    }

    fn look(&self) -> Result<Seen> {
        // What was recorded is read first and main last. The other way
        // round, a main recorded by someone else in between would be newer
        // than the main read: main would seem to have been put back, and what
        // has landed since would be read again as landing anew.
        let last = self.meta("last_main")?;
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            // Start `refs/aigit/main` from `main_branch` (on `init` or manual
            // deletion recovery, `not-doing.md`).
            None => start_main(&self.git, &self.main_branch)?,
        };
        let mut seen = Seen {
            main,
            last,
            ..Seen::default()
        };
        let Some(last) = seen.last.clone() else {
            // Missing `meta["last_main"]` (fresh center OR lost key): read full
            // reachable history so pre-existing landings on main are cached in
            // `trunk_landings` and promoted when their versions arrive.
            let batches = self.git.step_batches(None, &seen.main)?;
            seen.diff = MainDiff {
                rewritten: true,
                undone_commits: Vec::new(),
                full_replay: true,
                batches,
            };
            return Ok(seen);
        };
        if last == seen.main {
            return Ok(seen);
        }
        // Main advances whenever `last` is any ancestor of `seen.main` (not
        // only on its first-parent line). `main_diff` returns either incremental
        // first-parent steps, an undo+replay across a side-branch merge, or a
        // full rewrite replay when `last` is not an ancestor of `seen.main`.
        seen.diff = self.git.main_diff(&last, &seen.main)?;
        Ok(seen)
    }

    /// Inside a write transaction: record what `look` saw. `false`: someone
    /// else has recorded something since, and nothing is written.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<bool> {
        if meta_get(db, "last_main")? != seen.last {
            return Ok(false);
        }
        let ctx = ReplayContext::capture(db, seen.diff.full_replay, &seen.diff.undone_commits)?;
        if seen.diff.full_replay {
            db.execute("DELETE FROM landings", [])?;
            db.execute("DELETE FROM reverted", [])?;
            db.execute("DELETE FROM trunk_landings", [])?;
        } else if !seen.diff.undone_commits.is_empty() {
            undo_commits(db, &seen.diff.undone_commits)?;
        }
        let external = apply_batches(db, &seen.diff.batches, &ctx)?;
        if seen.last.is_some() {
            // Not counted when main was read anew after a rewrite.
            let external = (!seen.diff.rewritten).then_some(external);
            let data = json!({
                "from": seen.last,
                "to": seen.main,
                "external": external,
                "rewritten": seen.diff.rewritten,
            });
            event(db, "main_advanced", None, data)?;
        }
        meta_set(db, "last_main", &seen.main)?;
        mark_stale(db, "")?;
        Ok(true)
    }

    /// Record an advisory conflict-refresh failure so the caller can report it
    /// without rolling back the committed main/version update.
    pub(crate) fn note_refresh_error(&self, error: Error) {
        self.refresh_errors.borrow_mut().push(error);
    }

    /// A newer main was recorded: the conflicts have to be worked out again.
    /// A failure is noted for the caller to report (`take_refresh_errors`).
    pub(crate) fn recorded(&self, main: String) -> Result<String> {
        if let Err(error) = crate::conflict::refresh(self, None) {
            // The transaction that recorded main already left an all-changes
            // stale note. The refresh only clears it when its results commit.
            self.note_refresh_error(error);
        } else if self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }
}

/// Summary returned when `landings`, `reverted`, and `meta.last_main` agree
/// with `refs/aigit/main`'s first-parent git history.
pub(super) struct MainCheck {
    pub(super) main: String,
    pub(super) commits: usize,
    pub(super) landings: usize,
    pub(super) reverted: usize,
}

/// Verify inside a transaction (or read-only inspection) that `meta.last_main`,
/// `landings`, and `reverted` match `refs/aigit/main`'s reachable trunk history
/// under the exact same first-parent step-batch rules as `record`, without
/// writing anything or emitting events.
pub(super) fn verify_main_history(git: &Git, db: &Connection) -> Result<MainCheck> {
    let Some(main) = git.ref_commit(MAIN)? else {
        return err("reconcile", format!("主干引用 {MAIN} 不存在，无法核对主干"));
    };
    let last_main = meta_get(db, "last_main")?;
    if last_main.as_deref() != Some(main.as_str()) {
        let recorded = last_main.as_deref().unwrap_or("无");
        return err(
            "reconcile",
            format!(
                "核对主干未通过：库里记的 last_main（{recorded}）和当前主干 {MAIN}（{main}）不一致"
            ),
        );
    }
    let versions: HashSet<(String, String)> =
        rows(db, "SELECT commit_sha, change_id FROM versions", [])?
            .into_iter()
            .collect();
    let batches = git.step_batches(None, &main)?;
    let (exp_landings, exp_reverted) = expected_main_tables(&batches, &versions);
    let db_landings: BTreeMap<String, (String, String)> = rows::<(String, String, String)>(
        db,
        "SELECT main_commit, change_id, version FROM landings",
        [],
    )?
    .into_iter()
    .map(|(m, c, v)| (m, (c, v)))
    .collect();
    let db_reverted: BTreeMap<String, String> =
        rows::<(String, String)>(db, "SELECT landing, main_commit FROM reverted", [])?
            .into_iter()
            .collect();
    if let Some(msg) = diff_main_tables(&exp_landings, &db_landings, &exp_reverted, &db_reverted) {
        return err("reconcile", msg);
    }
    Ok(MainCheck {
        main,
        commits: batches.len(),
        landings: db_landings.len(),
        reverted: db_reverted.len(),
    })
}

fn diff_main_tables(
    exp_l: &BTreeMap<String, (String, String)>,
    db_l: &BTreeMap<String, (String, String)>,
    exp_r: &BTreeMap<String, String>,
    db_r: &BTreeMap<String, String>,
) -> Option<String> {
    let mut parts = Vec::new();
    let missing_l: Vec<&str> = exp_l
        .keys()
        .filter(|k| !db_l.contains_key(*k))
        .map(String::as_str)
        .collect();
    let extra_l: Vec<&str> = db_l
        .keys()
        .filter(|k| !exp_l.contains_key(*k))
        .map(String::as_str)
        .collect();
    let bad_l: Vec<&str> = exp_l
        .iter()
        .filter(|(k, v)| db_l.get(*k).is_some_and(|dv| dv != *v))
        .map(|(k, _)| k.as_str())
        .collect();
    if !missing_l.is_empty() {
        parts.push(format!(
            "landings 缺少 {} 条（如 {}）",
            missing_l.len(),
            missing_l[0]
        ));
    }
    if !extra_l.is_empty() {
        parts.push(format!(
            "landings 多出 {} 条（如 {}）",
            extra_l.len(),
            extra_l[0]
        ));
    }
    if !bad_l.is_empty() {
        parts.push(format!(
            "landings 记录与主干提交不符 {} 条（如 {}）",
            bad_l.len(),
            bad_l[0]
        ));
    }
    let missing_r: Vec<&str> = exp_r
        .keys()
        .filter(|k| !db_r.contains_key(*k))
        .map(String::as_str)
        .collect();
    let extra_r: Vec<&str> = db_r
        .keys()
        .filter(|k| !exp_r.contains_key(*k))
        .map(String::as_str)
        .collect();
    let bad_r: Vec<&str> = exp_r
        .iter()
        .filter(|(k, v)| db_r.get(*k).is_some_and(|dv| dv != *v))
        .map(|(k, _)| k.as_str())
        .collect();
    if !missing_r.is_empty() {
        parts.push(format!(
            "reverted 缺少 {} 条（如 {}）",
            missing_r.len(),
            missing_r[0]
        ));
    }
    if !extra_r.is_empty() {
        parts.push(format!(
            "reverted 多出 {} 条（如 {}）",
            extra_r.len(),
            extra_r[0]
        ));
    }
    if !bad_r.is_empty() {
        parts.push(format!(
            "reverted 记录与主干提交不符 {} 条（如 {}）",
            bad_r.len(),
            bad_r[0]
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("核对主干未通过：{}", parts.join("；")))
    }
}
