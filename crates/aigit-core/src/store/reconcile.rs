//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
use super::db::{
    column, event, failpoint, mark_stale, max_event_seq, meta_get, meta_set, now, one, row, rows,
    test_pause,
};
use super::{MAIN, Store};
use crate::error::{Error, Result, err};
use crate::git::{Git, Logged, trailers};
use crate::message::trailers as key;
use crate::queue;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Main as it is, next to what was recorded of it.
#[derive(Default)]
struct Seen {
    main: String,
    /// The main that was recorded last.
    last: Option<String>,
    /// Main does not continue from `last`: it was reset or rewritten.
    rewritten: bool,
    /// The commits to read: the new ones, or after a rewrite all of them.
    commits: Vec<Logged>,
    /// After a rewrite: the landings main no longer has, and the open
    /// changes that have taken them in.
    lost: Vec<crate::dropped::Lost>,
    carriers: Vec<Value>,
    /// Previously dropped landings now resolved (back in main or GC'd).
    resolved_dropped: Vec<String>,
    /// Whether `dropped::resolved` was evaluated during `look`.
    checked_resolved: bool,
}

/// The entries whose candidate `commit` is have landed, whatever their state
/// says: one may have been canceled a moment too late. Returns their entry ids.
pub(crate) fn landed_candidate(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    let made = column(
        db,
        "SELECT id FROM queue WHERE candidate=?1 ORDER BY id",
        [commit],
    )?;
    queue::shift_all(db, &made, queue::NOT_LANDED, queue::To::Landed)?;
    Ok(made)
}

/// Settle local rollback entries matching `(target, upto)` (plus any entry
/// whose candidate is `commit`). Every still-in-line rollback asking for the
/// same `(target, upto)` means the same rollback and becomes `landed`.
fn settle_rollback(db: &Connection, commit: &str, target: &str, upto: &str) -> Result<Option<i64>> {
    let made = landed_candidate(db, commit)?;
    let asked = column(
        db,
        "SELECT entry FROM rollbacks WHERE target=?1 AND upto=?2 ORDER BY entry",
        [target, upto],
    )?;
    let shifted = queue::shift_all(db, &asked, queue::IN_LINE, queue::To::Landed)?;
    Ok(made.last().or_else(|| shifted.last()).copied())
}

/// Record `commit` as reverting `landing` in `reverted`, optionally dropping a
/// pending `claims` row, and settle matching candidate/revert queue entries.
/// Returns `Ok(None)` if `landing` was already recorded in `reverted`.
fn record_reverted(
    db: &Connection,
    commit: &str,
    landing: &str,
    drop_claim: bool,
) -> Result<Option<Option<i64>>> {
    let made = landed_candidate(db, commit)?;
    let added = db.execute(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
        params![landing, commit, now()],
    )?;
    if drop_claim {
        db.execute("DELETE FROM claims WHERE main_commit=?1", [landing])?;
    }
    if added == 0 {
        return Ok(None);
    }
    // Requests to take it back that are still to be carried out are done.
    let asked = column(
        db,
        "SELECT entry FROM reverts WHERE landing=?1 ORDER BY entry",
        [landing],
    )?;
    let shifted = queue::shift_all(db, &asked, queue::IN_LINE, queue::To::Landed)?;
    Ok(Some(made.last().or_else(|| shifted.last()).copied()))
}

/// Inside `record`: `commit` on main takes `landing` back out. `false`: what
/// it names is not a landing here, or one taken back already, and it counts
/// as a commit from outside.
///
/// The change was done because that landing was in main; it is not any more,
/// so the change is open again. One closed for another reason stays closed.
fn taken_back(
    db: &Connection,
    commit: &str,
    landing: &str,
    undone: &HashSet<String>,
    rollback_entry: Option<i64>,
) -> Result<bool> {
    let sql = "SELECT change_id, version FROM landings WHERE main_commit=?1";
    let Some((change, version)) = row::<(String, String)>(db, sql, [landing])? else {
        if one::<i64>(db, "SELECT 1 FROM claims WHERE main_commit=?1", [landing])?.is_none() {
            return Ok(false);
        }
        return Ok(record_reverted(db, commit, landing, true)?.is_some());
    };
    let Some(entry) = record_reverted(db, commit, landing, false)? else {
        return Ok(false);
    };
    if undone.contains(landing) {
        return Ok(true);
    }
    let reopened = db.execute(
        "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
         WHERE id=?1 AND state='closed' AND close_reason='landed'",
        [&change],
    )? > 0;
    let who = match crate::names::landing_who(db, landing)? {
        Some(w) => Some(w),
        None => crate::names::change_who(db, &change)?,
    };
    let data = json!({
        "entry": entry.or(rollback_entry), "landing": landing, "version": version, "main": commit,
        "reopened": reopened, "who": who.map(|w| w.to_json()),
    });
    event(db, "reverted", Some(&change), data)?;
    Ok(true)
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

/// Record one first-parent commit on main. Returns `true` if it counted as an
/// external (non-aigit) commit.
fn record_commit(
    db: &Connection,
    c: &Logged,
    known: &HashSet<(String, String)>,
    undone: &HashSet<String>,
    taken: &HashSet<String>,
) -> Result<bool> {
    // Main put back to an earlier commit (`queue/rollback.rs`): one commit
    // takes back every landing it names.
    let rollback_targets = trailers(&c.message, key::ROLLBACK);
    let rollback = !rollback_targets.is_empty();
    let rollback_entry = if rollback {
        let target = rollback_targets
            .last()
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let upto = trailers(&c.message, key::ROLLBACK_UPTO)
            .pop()
            .filter(|s| !s.is_empty());
        if let (Some(target), Some(upto)) = (target, upto.as_deref()) {
            settle_rollback(db, &c.id, target, upto)?
        } else {
            super::compat::settle_legacy_rollback(db, &c.id)?
                .last()
                .copied()
        }
    } else {
        None
    };
    let reverts = trailers(&c.message, key::REVERT);
    if rollback || !reverts.is_empty() {
        let mut any = false;
        for landing in &reverts {
            any |= taken_back(db, &c.id, landing, undone, rollback_entry)?;
        }
        return Ok(!any && !rollback);
    }
    let change = trailers(&c.message, key::CHANGE).pop();
    let version = trailers(&c.message, key::VERSION).pop();
    let (Some(change), Some(version)) = (change, version) else {
        return Ok(true);
    };
    let who = crate::names::from_commit(&c.author, &c.message);
    let announce =
        |change: &str, version: &str| !known.contains(&(change.to_string(), version.to_string()));
    Ok(!crate::landing::record(
        db, &c.id, &change, &version, &who, &announce, taken,
    )?)
}

impl Store {
    /// Bring the database in line with main. This is the only recovery path:
    /// a landing commit names the version it came from, so whatever was
    /// interrupted, reading main tells us what has landed. Returns main.
    ///
    /// Main normally only grows, and only the new commits are read. If it does
    /// not continue from what was seen last (someone reset or rewrote it), all
    /// of its history is read again: a landing that is no longer in main is no
    /// longer a landing.
    pub fn reconcile(&self) -> Result<String> {
        if self.sync_merge_rules()? {
            self.reconciled_main.take();
        } else {
            let cached = self.reconciled_main.borrow().clone();
            if let Some(cached) = cached {
                if self.git.ref_commit(MAIN)?.as_deref() == Some(cached.as_str()) {
                    return Ok(cached);
                }
                self.reconciled_main.take();
            }
        }
        let (main, news) = self.record_main()?;
        if news {
            return self.recorded(main);
        }
        crate::conflict::catch_up(self); // a refresh that was cut short
        if self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }

    /// Reconcile main for a write path, also completing any deferred `dropped`
    /// pruning outside SQLite's write lock. Read-only paths call `reconcile()`
    /// so they never trigger deferred writes.
    pub fn reconcile_for_write(&self) -> Result<String> {
        let main = self.reconcile()?;
        self.prune_deferred_dropped(&main)?;
        Ok(main)
    }

    /// Finish `dropped::resolved` pruning deferred by the contended write-lock
    /// fallback in `record_main` (#18), running git merges outside any write lock.
    pub(crate) fn prune_deferred_dropped(&self, main: &str) -> Result<()> {
        if self.meta("dropped_check")?.is_none() {
            return Ok(());
        }
        // One at a time, and the next one waits for it: whoever had the lock
        // may have done it already. Going on without waiting would let this
        // command read `dropped` before it is pruned.
        let _lock = self.take_lock("dropped.lock")?;
        let Some(pending) = self.meta("dropped_check")? else {
            return Ok(());
        };
        let done = crate::dropped::resolved(self, main)?;
        self.write(|db| {
            if meta_get(db, "last_main")?.as_deref() != Some(main)
                || meta_get(db, "dropped_check")?.as_deref() != Some(pending.as_str())
            {
                return Ok(());
            }
            for landing in &done {
                db.execute("DELETE FROM dropped WHERE landing=?1", [landing])?;
            }
            db.execute("DELETE FROM meta WHERE key='dropped_check'", [])?;
            Ok(())
        })
    }

    /// `reconcile` without working out the conflicts: main is recorded, and
    /// when it is newer the conflicts are left owed (the `stale` note the
    /// same write leaves), for whoever comes next. For the queue's runner,
    /// which lands one after another holding its lock and works them out
    /// once the batch is done (`queue::run`). Returns main, and whether it
    /// was newer than what was recorded.
    pub(crate) fn record_main(&self) -> Result<(String, bool)> {
        let (main, news, _) = self.record_main_with_why(None)?;
        Ok((main, news))
    }

    /// Same as `record_main`, optionally attaching `why` to the `main_advanced`
    /// and `landings_dropped` events and returning any dropped landings recorded.
    pub(crate) fn record_main_with_why(
        &self,
        why: Option<&str>,
    ) -> Result<(String, bool, Vec<Value>)> {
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
            let seen = self.look(true)?;
            if seen.last.as_deref() == Some(seen.main.as_str()) {
                return Ok((seen.main, false, vec![]));
            }
            if let Some(dropped) = self.write(|db| self.record(db, &seen, why))? {
                self.reconciled_main.borrow_mut().take();
                failpoint("after_main");
                return Ok((seen.main, true, dropped));
            }
        }
        let (main, news, dropped) = self.write(|db| {
            // Skip external `dropped::resolved` merges while holding the global
            // SQLite write lock; `dropped::carried` still checks `main_tree` and
            // the next non-contended `reconcile` prunes resolved rows.
            let seen = self.look(false)?;
            let news = seen.last.as_deref() != Some(seen.main.as_str());
            let dropped = if news {
                self.record(db, &seen, why)?.unwrap_or_default()
            } else {
                vec![]
            };
            Ok((seen.main, news, dropped))
        })?;
        if news {
            self.reconciled_main.borrow_mut().take();
            failpoint("after_main");
        }
        Ok((main, news, dropped))
    }

    fn look(&self, check_resolved: bool) -> Result<Seen> {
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
        let Some(last) = seen.last.clone().filter(|l| *l != seen.main) else {
            return Ok(seen);
        };
        // Main continues from what was seen last when that commit is on main's
        // first-parent line (not reachable only as a merge's second parent):
        // landings are the commits on the first-parent line, in that order.
        // One pass walks until `last` (incremental) or root (full rewrite).
        let (continues, commits) = self.git.log_first_parent_or_all(&last, &seen.main)?;
        seen.commits = commits;
        if !continues {
            seen.rewritten = true;
            seen.lost = crate::dropped::find(self, &seen.commits, &seen.main)?;
            seen.carriers = crate::dropped::carriers(self, &seen.lost, &seen.main)?;
        }
        if check_resolved {
            seen.resolved_dropped = crate::dropped::resolved(self, &seen.main)?;
            seen.checked_resolved = true;
        }
        Ok(seen)
    }

    /// Inside a write transaction: record what `look` saw. `None`: someone
    /// else has recorded something since, and nothing is written.
    fn record(
        &self,
        db: &Connection,
        seen: &Seen,
        why: Option<&str>,
    ) -> Result<Option<Vec<Value>>> {
        if meta_get(db, "last_main")? != seen.last {
            return Ok(None);
        }
        let mut known: HashSet<(String, String)> = HashSet::new();
        let mut undone = HashSet::new();
        if seen.rewritten {
            known = rows(db, "SELECT change_id, version FROM landings", [])?
                .into_iter()
                .collect();
            undone = column(db, "SELECT landing FROM reverted", [])?
                .into_iter()
                .collect();
            db.execute("DELETE FROM landings", [])?;
            db.execute("DELETE FROM reverted", [])?;
            db.execute("DELETE FROM claims", [])?;
        }
        // Landings taken back by a commit read here. One of them read again
        // (main read anew after a rewrite) is not what was asked for since by
        // a request for the same version: that is not in main.
        let taken: HashSet<String> = seen
            .commits
            .iter()
            .flat_map(|c| trailers(&c.message, key::REVERT))
            .collect();
        let mut external = 0;
        for c in &seen.commits {
            if record_commit(db, c, &known, &undone, &taken)? {
                external += 1;
            }
        }
        if seen.last.is_some() {
            // Not counted when main was read anew.
            let external = (!seen.rewritten).then_some(external);
            let mut data = json!({
                "from": seen.last,
                "to": seen.main,
                "external": external,
                "rewritten": seen.rewritten,
            });
            if let Some(why) = why {
                data["why"] = json!(why);
            }
            event(db, "main_advanced", None, data)?;
        }
        let dropped = self.cleanup_after_record(db, seen, why)?;
        meta_set(db, "last_main", &seen.main)?;
        mark_stale(db, "")?;
        Ok(Some(dropped))
    }

    fn cleanup_after_record(
        &self,
        db: &Connection,
        seen: &Seen,
        why: Option<&str>,
    ) -> Result<Vec<Value>> {
        for landing in &seen.resolved_dropped {
            db.execute("DELETE FROM dropped WHERE landing=?1", [landing])?;
        }
        db.execute(
            "DELETE FROM dropped WHERE created < ?1",
            [now() - 30 * 86400],
        )?;
        if seen.checked_resolved {
            if meta_get(db, "dropped_check")?.is_some() {
                db.execute("DELETE FROM meta WHERE key='dropped_check'", [])?;
            }
        } else if one::<i64>(db, "SELECT 1 FROM dropped LIMIT 1", [])?.is_some() {
            // Main and the event that recorded it: main back at a commit it
            // was at before is still another check (#18).
            let seq = max_event_seq(db)?;
            meta_set(db, "dropped_check", &format!("{} {seq}", seen.main))?;
        }
        let mut dropped = vec![];
        if let Some(said) = crate::dropped::record(
            db,
            &seen.lost,
            &seen.carriers,
            seen.last.as_deref(),
            &seen.main,
            why,
        )? {
            if let Some(items) = said["landings"].as_array() {
                dropped = items.clone();
            }
            self.dropped.borrow_mut().push(said);
        }
        Ok(dropped)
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
