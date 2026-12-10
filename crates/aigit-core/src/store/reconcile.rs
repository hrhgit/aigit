//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
//!
//! `meta["trunk_main"]` and `meta["trunk_step"]` record which trunk commit and
//! first-parent step `trunk_landings` reflects. Whenever they disagree with
//! `refs/aigit/main` or `meta["last_main"]`, reconciliation updates or rebuilds
//! `trunk_landings` and its transitional legacy projections (`landings`, `reverted`).
use super::db::{event, mark_stale, meta_get, meta_set, one};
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
        before_from_legacy: bool,
    },
}

struct Seen {
    main: String,
    last: Option<String>,
    trunk_main: Option<String>,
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

    /// Fast initialization for a brand-new center that had no `refs/aigit/main`:
    /// creates `refs/aigit/main` from `main_branch` and seeds `last_main`,
    /// `trunk_main`, and `trunk_step=0` without scanning prior git history.
    pub(crate) fn init_empty_main(&self) -> Result<String> {
        let has_state = one::<i64>(
            &self.db,
            "SELECT 1 WHERE EXISTS(SELECT 1 FROM meta WHERE key IN ('last_main', 'trunk_main'))
                         OR EXISTS(SELECT 1 FROM versions)
                         OR EXISTS(SELECT 1 FROM queue)",
            [],
        )?
        .is_some();
        if has_state {
            return self.reconcile();
        }
        let main = match self.git.ref_commit(MAIN)? {
            Some(m) => m,
            None => start_main(&self.git, &self.main_branch)?,
        };
        self.write(|db| {
            if meta_get(db, "last_main")?.is_none() {
                meta_set(db, "last_main", &main)?;
                meta_set(db, TRUNK_MAIN, &main)?;
                meta_set(db, TRUNK_STEP, "0")?;
            }
            Ok(())
        })?;
        *self.reconciled_main.borrow_mut() = Some(main.clone());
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
    /// Returns `(main, main_moved)`.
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
            if let Some(settled) = self.write(|db| self.record(db, &seen))? {
                for id in settled {
                    queue::delete_cand_ref(self, id);
                }
                self.reconciled_main.borrow_mut().take();
                if main_moved {
                    failpoint("after_main");
                }
                return Ok((seen.main, main_moved));
            }
        }
        let (main, main_moved, settled) = self.write(|db| {
            let seen = self.look()?;
            if matches!(seen.plan, ReconcilePlan::UpToDate) {
                return Ok((seen.main, false, Vec::new()));
            }
            let main_moved = seen.last.as_deref() != Some(seen.main.as_str());
            let settled = self.record(db, &seen)?.unwrap_or_default();
            Ok((seen.main, main_moved, settled))
        })?;
        for id in settled {
            queue::delete_cand_ref(self, id);
        }
        if main_moved {
            self.reconciled_main.borrow_mut().take();
            failpoint("after_main");
        }
        Ok((main, main_moved))
    }

    fn look(&self) -> Result<Seen> {
        let last = self.meta("last_main")?;
        let trunk_main = self.meta(TRUNK_MAIN)?;
        let trunk_step = self.meta(TRUNK_STEP)?.and_then(|s| s.parse::<i64>().ok());
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            None => start_main(&self.git, &self.main_branch)?,
        };
        if last.as_deref() == Some(main.as_str())
            && trunk_main.as_deref() == Some(main.as_str())
            && trunk_step.is_some()
        {
            return Ok(Seen {
                main,
                last,
                trunk_main,
                plan: ReconcilePlan::UpToDate,
            });
        }
        let plan = self.build_plan(&main, last.as_deref(), trunk_main.as_deref(), trunk_step)?;
        Ok(Seen {
            main,
            last,
            trunk_main,
            plan,
        })
    }

    fn build_plan(
        &self,
        main: &str,
        last: Option<&str>,
        trunk_main: Option<&str>,
        trunk_step: Option<i64>,
    ) -> Result<ReconcilePlan> {
        let Some(old) = last else {
            return Ok(ReconcilePlan::FullRebuild {
                batches: self.git.step_batches(None, main)?,
                rewritten: true,
                new_commit_ids: None,
                before_from_legacy: false,
            });
        };
        if old == main {
            // Cache watermark missing or stale relative to `last_main` (old format-2 DB
            // or legacy binary wrote `landings` + `last_main` without updating `trunk_landings`).
            return Ok(ReconcilePlan::FullRebuild {
                batches: self.git.step_batches(None, main)?,
                rewritten: false,
                new_commit_ids: None,
                before_from_legacy: true,
            });
        }
        let diff = self.git.main_diff(old, main)?;
        if trunk_main == Some(old)
            && let Some(ts) = trunk_step
        {
            if !diff.full_replay
                && let Some(back) = i64::try_from(diff.fork_steps_back).ok()
                && let Some(fork_step) = ts.checked_sub(back)
            {
                return Ok(ReconcilePlan::Incremental {
                    undo: diff.fork_steps_back > 0,
                    fork_step,
                    diff,
                });
            }
            let batches = if diff.full_replay {
                diff.batches
            } else {
                self.git.step_batches(None, main)?
            };
            return Ok(ReconcilePlan::FullRebuild {
                batches,
                rewritten: diff.rewritten,
                new_commit_ids: diff.new_commit_ids,
                before_from_legacy: false,
            });
        }
        // `last_main` moved away from `trunk_main` (e.g. legacy binary or power-cut
        // simulation rewound `last_main`): rebuild cleanly while counting only `old..main`.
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
            before_from_legacy: true,
        })
    }

    /// Inside a write transaction: record what `look` saw. Returns `None` if
    /// another writer advanced `last_main`/`trunk_main` first.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<Option<Vec<i64>>> {
        if meta_get(db, "last_main")? != seen.last || meta_get(db, TRUNK_MAIN)? != seen.trunk_main {
            return Ok(None);
        }
        let main_moved = seen.last.is_some() && seen.last.as_deref() != Some(seen.main.as_str());
        let (outcome, rewritten) = match &seen.plan {
            ReconcilePlan::UpToDate => return Ok(Some(Vec::new())),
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
                before_from_legacy,
            } => {
                let outcome = apply_reconcile(
                    db,
                    batches,
                    ReconcileMode::FullRebuild {
                        before_from_legacy: *before_from_legacy,
                        emit_events: seen.last.is_some(),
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
        if seen.last.as_deref() != Some(seen.main.as_str()) {
            mark_stale(db, "")?;
        }
        Ok(Some(outcome.settled_ids))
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
