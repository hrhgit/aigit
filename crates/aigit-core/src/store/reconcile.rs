//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
//!
//! `meta["trunk_main"]`, `meta["trunk_step"]`, and `meta["trunk_guard"]` record
//! which trunk commit, first-parent step, and legacy/pending table counts
//! `trunk_landings` reflects. Whenever the cache is untrusted (missing mark,
//! non-ancestor move, non-positive fork step, or write by an older binary),
//! reconciliation takes the single full-rebuild path from git history.
use super::db::{event, mark_stale, meta_get, meta_set};
use super::history::{ReconcileMode, apply_reconcile};
pub(super) use super::reconcile_verify::{
    MainCheck, rebuild_trunk_in_tx, verify_format1_main_history,
};
use super::{MAIN, Store, failpoint, test_pause};
use crate::error::{Error, Result, err};
use crate::git::{Git, MainDiff, StepBatch};
use crate::queue;
use rusqlite::Connection;
use serde_json::json;

pub(crate) const TRUNK_MAIN: &str = "trunk_main";
pub(crate) const TRUNK_STEP: &str = "trunk_step";
pub(crate) const TRUNK_GUARD: &str = "trunk_guard";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuardState {
    tl_cnt: i64,
    l_cnt: i64,
    l_max: i64,
    r_cnt: i64,
    r_max: i64,
    v_cnt: i64,
    v_max: i64,
}

fn read_guard_state(db: &Connection) -> Result<GuardState> {
    let sql = "SELECT (SELECT COUNT(*) FROM trunk_landings),
                      (SELECT COUNT(*) FROM landings),
                      COALESCE((SELECT MAX(rowid) FROM landings), 0),
                      (SELECT COUNT(*) FROM reverted),
                      COALESCE((SELECT MAX(rowid) FROM reverted), 0),
                      (SELECT COUNT(*) FROM versions),
                      COALESCE((SELECT MAX(rowid) FROM versions), 0)";
    let (tl_cnt, l_cnt, l_max, r_cnt, r_max, v_cnt, v_max) =
        db.prepare_cached(sql)?.query_row([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?;
    Ok(GuardState {
        tl_cnt,
        l_cnt,
        l_max,
        r_cnt,
        r_max,
        v_cnt,
        v_max,
    })
}

fn format_guard(main: &str, step: i64, g: GuardState) -> String {
    format!(
        "{main}|{step}|{}|{}|{}|{}|{}|{}|{}",
        g.tl_cnt, g.l_cnt, g.l_max, g.r_cnt, g.r_max, g.v_cnt, g.v_max
    )
}

fn guard_matches(saved: Option<&str>, main: &str, step: i64, g: GuardState) -> bool {
    let Some(saved) = saved else {
        return false;
    };
    let mut parts = saved.split('|');
    let Some(s_main) = parts.next() else {
        return false;
    };
    let nums: Option<[i64; 8]> = (|| {
        let mut arr = [0i64; 8];
        for slot in &mut arr {
            *slot = parts.next()?.parse().ok()?;
        }
        parts.next().is_none().then_some(arr)
    })();
    let Some([s_step, s_tl, s_l, s_lm, s_r, s_rm, s_v, s_vm]) = nums else {
        return false;
    };
    if s_main != main
        || s_step != step
        || s_tl != g.tl_cnt
        || s_l != g.l_cnt
        || s_lm != g.l_max
        || s_r != g.r_cnt
        || s_rm != g.r_max
    {
        return false;
    }
    // When pending landings exist (`tl_cnt != l_cnt`), any version insertion
    // from an older binary invalidates the cache (R-16).
    if g.tl_cnt != g.l_cnt && (s_v != g.v_cnt || s_vm != g.v_max) {
        return false;
    }
    true
}

/// Write `meta["trunk_guard"]` for `(main, step)` inside a write transaction.
pub(super) fn write_trunk_guard(db: &Connection, main: &str, step: i64) -> Result<()> {
    let state = read_guard_state(db)?;
    meta_set(db, TRUNK_GUARD, &format_guard(main, step, state))
}

/// Refresh `meta["trunk_guard"]` after `publish` if pending landings were
/// promoted or existed before this publish, so normal publishes with 0 pending
/// landings write zero extra `meta` pages (R-16, R-30).
pub(crate) fn refresh_trunk_guard(db: &Connection, promoted: bool) -> Result<()> {
    let (Some(main), Some(step_s)) = (meta_get(db, TRUNK_MAIN)?, meta_get(db, TRUNK_STEP)?) else {
        return Ok(());
    };
    let Ok(step) = step_s.parse::<i64>() else {
        return Ok(());
    };
    if !promoted {
        let state = read_guard_state(db)?;
        if state.tl_cnt == state.l_cnt {
            return Ok(());
        }
        return meta_set(db, TRUNK_GUARD, &format_guard(&main, step, state));
    }
    write_trunk_guard(db, &main, step)
}

enum ReconcilePlan {
    UpToDate,
    Incremental {
        diff: MainDiff,
        fork_step: i64,
        undo: bool,
    },
    FullRebuild {
        batches: Vec<StepBatch>,
        rewritten: bool,
        new_commit_ids: Option<Vec<String>>,
    },
}

struct Seen {
    main: String,
    last: Option<String>,
    trunk_main: Option<String>,
    trunk_guard: Option<String>,
    plan: ReconcilePlan,
}

/// Main was found missing: it starts where `branch` is. Git is asked to make
/// the ref only if there is none: of two programs that both find none, one
/// starts it and the other finds it started.
fn start_main(git: &Git, branch: &str) -> Result<String> {
    test_pause("start_main");
    let Some(tip) = git.ref_commit(&format!("refs/heads/{branch}"))? else {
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
    pub(crate) fn opening_reconcile_unlocked(&self, force_pass: bool) -> Result<(String, bool)> {
        let rules_changed = self.sync_merge_rules()?;
        if rules_changed {
            self.reconciled_main.take();
        } else {
            let cached = self.reconciled_main.borrow().clone();
            if let Some(cached) = cached {
                if self.git.ref_commit(MAIN)?.as_deref() == Some(cached.as_str()) {
                    return self.finish_cached_reconcile(cached, force_pass);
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

    fn finish_cached_reconcile(&self, cached: String, force_pass: bool) -> Result<(String, bool)> {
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
        Ok((cached, false))
    }

    /// Opening reconcile + opening `pass` while the caller already holds `queue.lock`.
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

    /// Reconcile `refs/aigit/main` into SQLite without computing conflicts.
    /// Returns `(main, needs_refresh)`.
    pub(crate) fn record_main(&self) -> Result<(String, bool)> {
        let tries = if std::env::var_os("AIGIT_TEST_HELD").is_some() {
            0
        } else {
            4
        };
        for _ in 0..tries {
            let seen = self.look()?;
            if matches!(seen.plan, ReconcilePlan::UpToDate) {
                return Ok((seen.main, false));
            }
            let main_moved = seen.last.as_deref() != Some(seen.main.as_str());
            if let Some((settled, changed)) = self.write(|db| self.record(db, &seen))? {
                for id in settled {
                    queue::delete_cand_ref(self, id);
                }
                self.reconciled_main.borrow_mut().take();
                if main_moved {
                    failpoint("after_main");
                }
                return Ok((seen.main, main_moved || changed));
            }
        }
        let (main, main_moved, changed, settled) = self.write(|db| {
            let seen = self.look()?;
            if matches!(seen.plan, ReconcilePlan::UpToDate) {
                return Ok((seen.main, false, false, Vec::new()));
            }
            let main_moved = seen.last.as_deref() != Some(seen.main.as_str());
            let (settled, changed) = self.record(db, &seen)?.unwrap_or((Vec::new(), false));
            Ok((seen.main, main_moved, changed, settled))
        })?;
        for id in settled {
            queue::delete_cand_ref(self, id);
        }
        if main_moved || changed {
            self.reconciled_main.borrow_mut().take();
        }
        if main_moved {
            failpoint("after_main");
        }
        Ok((main, main_moved || changed))
    }

    fn look(&self) -> Result<Seen> {
        let last = self.meta("last_main")?;
        let trunk_main = self.meta(TRUNK_MAIN)?;
        let trunk_step = self.meta(TRUNK_STEP)?.and_then(|s| s.parse::<i64>().ok());
        let trunk_guard = self.meta(TRUNK_GUARD)?;
        let guard_state = read_guard_state(&self.db)?;
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            None => start_main(&self.git, &self.main_branch)?,
        };
        let cache_trusted = trunk_main.as_deref().is_some()
            && trunk_main == last
            && trunk_step.is_some_and(|ts| {
                ts >= 1
                    && guard_matches(
                        trunk_guard.as_deref(),
                        trunk_main.as_deref().unwrap_or(""),
                        ts,
                        guard_state,
                    )
            });
        if cache_trusted && last.as_deref() == Some(main.as_str()) {
            return Ok(Seen {
                main,
                last,
                trunk_main,
                trunk_guard,
                plan: ReconcilePlan::UpToDate,
            });
        }
        let plan = self.build_plan(&main, last.as_deref(), trunk_step, cache_trusted)?;
        Ok(Seen {
            main,
            last,
            trunk_main,
            trunk_guard,
            plan,
        })
    }

    fn build_plan(
        &self,
        main: &str,
        last: Option<&str>,
        trunk_step: Option<i64>,
        cache_trusted: bool,
    ) -> Result<ReconcilePlan> {
        let Some(old) = last else {
            return Ok(ReconcilePlan::FullRebuild {
                batches: self.git.step_batches(None, main)?,
                rewritten: true,
                new_commit_ids: None,
            });
        };
        if old == main {
            // Cache untrusted at same tip (e.g. old binary wrote DB, R-16/R-17):
            // single full-rebuild path from git history.
            return Ok(ReconcilePlan::FullRebuild {
                batches: self.git.step_batches(None, main)?,
                rewritten: false,
                new_commit_ids: None,
            });
        }
        let diff = self.git.main_diff(old, main)?;
        if cache_trusted
            && let Some(ts) = trunk_step
            && !diff.full_replay
            && let Some(back) = i64::try_from(diff.fork_steps_back).ok()
            && let Some(fork_step) = ts.checked_sub(back).filter(|&fs| fs >= 1)
        {
            return Ok(ReconcilePlan::Incremental {
                undo: diff.fork_steps_back > 0,
                fork_step,
                diff,
            });
        }
        let new_commit_ids = if diff.rewritten {
            None
        } else if diff.new_commit_ids.is_some() {
            diff.new_commit_ids
        } else {
            Some(self.git.range_commit_ids(old, main)?)
        };
        let batches = if diff.full_replay {
            diff.batches
        } else {
            self.git.step_batches(None, main)?
        };
        Ok(ReconcilePlan::FullRebuild {
            batches,
            rewritten: diff.rewritten,
            new_commit_ids,
        })
    }

    /// Inside a write transaction: record what `look` saw. Returns `None` if
    /// another writer advanced `last_main`/`trunk_main`/`trunk_guard` first.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<Option<(Vec<i64>, bool)>> {
        if meta_get(db, "last_main")? != seen.last
            || meta_get(db, TRUNK_MAIN)? != seen.trunk_main
            || meta_get(db, TRUNK_GUARD)? != seen.trunk_guard
        {
            return Ok(None);
        }
        let main_moved = seen.last.is_some() && seen.last.as_deref() != Some(seen.main.as_str());
        let (outcome, rewritten) = match &seen.plan {
            ReconcilePlan::UpToDate => return Ok(Some((Vec::new(), false))),
            ReconcilePlan::Incremental {
                diff,
                fork_step,
                undo,
            } => {
                let outcome = apply_reconcile(
                    db,
                    &diff.batches,
                    ReconcileMode::Incremental {
                        fork_step: *fork_step,
                        undo: *undo,
                    },
                    diff.new_commit_ids.as_deref(),
                    &seen.main,
                )?;
                (outcome, diff.rewritten)
            }
            ReconcilePlan::FullRebuild {
                batches,
                rewritten,
                new_commit_ids,
            } => {
                let outcome = apply_reconcile(
                    db,
                    batches,
                    ReconcileMode::FullRebuild {
                        preserve_created: false,
                    },
                    new_commit_ids.as_deref(),
                    &seen.main,
                )?;
                (outcome, *rewritten)
            }
        };
        if main_moved {
            let external = (!rewritten).then_some(outcome.external);
            let data = json!({
                "from": seen.last,
                "to": seen.main,
                "external": external,
                "rewritten": rewritten,
            });
            event(db, "main_advanced", None, data)?;
        }
        meta_set(db, "last_main", &seen.main)?;
        meta_set(db, TRUNK_MAIN, &seen.main)?;
        meta_set(db, TRUNK_STEP, &outcome.final_step.to_string())?;
        write_trunk_guard(db, &seen.main, outcome.final_step)?;
        // Mark conflicts stale whenever main moved OR cache rebuild changed state (R-08).
        if seen.last.as_deref() != Some(seen.main.as_str()) || outcome.state_changed {
            mark_stale(db, "")?;
        }
        Ok(Some((outcome.settled_ids, outcome.state_changed)))
    }

    pub(crate) fn note_refresh_error(&self, error: Error) {
        self.refresh_errors.borrow_mut().push(error);
    }

    pub(crate) fn recorded(&self, main: String) -> Result<String> {
        if let Err(error) = crate::conflict::refresh(self, None) {
            self.note_refresh_error(error);
        } else if self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }
}
