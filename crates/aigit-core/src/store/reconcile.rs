//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
//!
//! `meta["trunk_main"]` and `meta["trunk_step"]` record which trunk commit and
//! first-parent step `trunk_landings` reflects. They are written in the same
//! transaction as the facts, so a lost write loses both together. Whenever the
//! mark is missing or does not lead to the current main (non-ancestor move,
//! unknown fork step), reconciliation takes the single full-rebuild path from
//! git history.
#[cfg(not(feature = "native-store"))]
use super::history::{ReconcileMode, apply_reconcile};
#[cfg(feature = "native-store")]
use super::history_native::{ReconcileMode, apply_reconcile};
use super::{MAIN, Store, failpoint, test_pause};
use crate::error::{Error, Result, err};
use crate::git::history::build_step_batches;
use crate::git::{Git, StepBatch, StepCommit};
use crate::merges::MergeBatch;
use crate::queue;
use crate::store::Connection;
use crate::store::{event, mark_stale, meta_get, meta_set};
use serde_json::json;
use std::collections::HashSet;

pub(crate) const TRUNK_MAIN: &str = "trunk_main";
pub(crate) const TRUNK_STEP: &str = "trunk_step";

enum ReconcilePlan {
    UpToDate,
    Incremental {
        batches: Vec<StepBatch>,
        new_commit_ids: Option<Vec<String>>,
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
    plan: ReconcilePlan,
}

/// Facts that vary when the center records one new `refs/aigit/main` tip.
/// The transition itself is always the same Git-to-index projection.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MainTransition {
    pub(crate) shared: bool,
    pub(crate) dropped_cand: Option<i64>,
}

impl MainTransition {
    pub(crate) const fn normal() -> Self {
        Self {
            shared: false,
            dropped_cand: None,
        }
    }

    pub(crate) const fn shared() -> Self {
        Self {
            shared: true,
            dropped_cand: None,
        }
    }

    pub(crate) const fn after_land(entry: i64) -> Self {
        Self {
            shared: false,
            dropped_cand: Some(entry),
        }
    }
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

fn opening_pass_locked(
    store: &Store,
    main: &str,
    batch: &mut MergeBatch,
    fresh_config: bool,
) -> Result<(String, bool)> {
    queue::pass_locked(store, main, "pass_before_at", batch, fresh_config)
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
            self.request.reconciled_main.take();
        } else {
            let cached = self.request.reconciled_main.borrow().clone();
            if let Some(cached) = cached {
                if self.git.ref_commit(MAIN)?.as_deref() == Some(cached.as_str()) {
                    return self.finish_cached_reconcile(cached, force_pass);
                }
                self.request.reconciled_main.take();
            }
        }
        let (mut main, mut main_moved) = self.record_main_transition(MainTransition::normal())?;
        let mut queue_empty = false;
        let mut merge_batch = MergeBatch::default();
        if main_moved || force_pass {
            if !queue::has_active(&self.db)? {
                queue_empty = true;
            } else if force_pass {
                if let Some(_lock) = self.try_take_lock("queue.lock")? {
                    let _defer = self.defer_wal_checkpoint()?;
                    let cur = self.meta("last_main")?.unwrap_or(main);
                    let (fm, moved) = opening_pass_locked(self, &cur, &mut merge_batch, false)?;
                    main = fm;
                    main_moved |= moved;
                }
            } else {
                let _lock = crate::platform::LockGuard::take(&self.dir.join("queue.lock"))?;
                let _defer = self.defer_wal_checkpoint()?;
                let cur = self.meta("last_main")?.unwrap_or(main);
                let (fm, moved) = opening_pass_locked(self, &cur, &mut merge_batch, false)?;
                main = fm;
                main_moved |= moved;
            }
        }
        if merge_batch.has_pending() {
            let _ = self.write(|db| merge_batch.flush(db));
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
            let mut merge_batch = MergeBatch::default();
            let _defer = self.defer_wal_checkpoint()?;
            let cur = self.meta("last_main")?.unwrap_or(cached);
            let (fm, moved) = opening_pass_locked(self, &cur, &mut merge_batch, false)?;
            drop(_defer);
            drop(_lock);
            if merge_batch.has_pending() {
                let _ = self.write(|db| merge_batch.flush(db));
            }
            if moved {
                return Ok((self.recorded(fm)?, false));
            }
            return Ok((fm, false));
        }
        Ok((cached, false))
    }

    /// Opening reconcile + opening `pass` while the caller already holds `queue.lock`.
    pub(crate) fn opening_reconcile_locked(
        &self,
        batch: &mut MergeBatch,
    ) -> Result<(String, bool)> {
        // The caller may have waited for queue.lock while settings changed.
        self.git.refresh_config();
        if self.sync_merge_rules()? {
            self.request.reconciled_main.take();
        }
        let (mut main, mut main_moved) = self.record_main_transition(MainTransition::normal())?;
        if main_moved && queue::has_active(&self.db)? {
            let (fm, p_moved) = opening_pass_locked(self, &main, batch, true)?;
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
        match crate::conflict::catch_up(self) {
            Err(e) => self.note_refresh_error(e),
            Ok(false) => {
                self.request.reconciled_main.take();
            }
            Ok(true) if !main.is_empty() && self.request.refresh_errors.borrow().is_empty() => {
                *self.request.reconciled_main.borrow_mut() = Some(main.clone());
            }
            Ok(true) => {}
        }
        Ok(main)
    }

    /// Reconcile `refs/aigit/main` into SQLite without computing conflicts.
    /// Returns `(main, needs_refresh)`.
    /// Record one observed movement of `refs/aigit/main` and settle the
    /// corresponding queue entries.  All callers use this transition, whether
    /// the movement came from the queue, an external first-parent advance, or
    /// a shared-trunk advance.  Keeping the mode and candidate cleanup in one
    /// value makes it harder for a new caller to bypass the normal projection
    /// and recovery path.
    pub(crate) fn record_main_transition(
        &self,
        transition: MainTransition,
    ) -> Result<(String, bool)> {
        let shared = transition.shared;
        let dropped_cand = transition.dropped_cand;
        let tries = if std::env::var_os("AIGIT_TEST_HELD").is_some() {
            0
        } else {
            4
        };
        for _ in 0..tries {
            let seen = self.read_snapshot(|_| self.look())?;
            if matches!(seen.plan, ReconcilePlan::UpToDate) {
                return Ok((seen.main, false));
            }
            let main_moved = seen.last.as_deref() != Some(seen.main.as_str());
            if let Some((settled, changed)) = self.write(|db| self.record(db, &seen, shared))? {
                for id in settled {
                    if dropped_cand != Some(id) {
                        self.delete_candidate_ref(id);
                    }
                }
                self.request.reconciled_main.borrow_mut().take();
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
            let (settled, changed) = self
                .record(db, &seen, shared)?
                .unwrap_or((Vec::new(), false));
            Ok((seen.main, main_moved, changed, settled))
        })?;
        for id in settled {
            if dropped_cand != Some(id) {
                self.delete_candidate_ref(id);
            }
        }
        if main_moved || changed {
            self.request.reconciled_main.borrow_mut().take();
        }
        if main_moved {
            failpoint("after_main");
        }
        Ok((main, main_moved || changed))
    }

    /// Delete the queue candidate ref after its durable SQLite transition.
    /// Candidate refs are Git projections owned by the center, rather than a
    /// queue implementation detail, so cleanup stays beside the transition
    /// that returns settled entry ids.
    pub(crate) fn delete_candidate_ref(&self, id: i64) {
        let name = format!("refs/aigit/cand/{id}");
        if self.git.has_ref(&name).unwrap_or(true) {
            self.git.delete_ref(&name);
        }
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
        let cache_trusted =
            trunk_main.is_some() && trunk_main == last && trunk_step.is_some_and(|ts| ts >= 1);
        if cache_trusted && last.as_deref() == Some(main.as_str()) {
            return Ok(Seen {
                main,
                last,
                trunk_main,
                plan: ReconcilePlan::UpToDate,
            });
        }
        let plan = self.build_plan(&main, last.as_deref(), trunk_step, cache_trusted)?;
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
        trunk_step: Option<i64>,
        cache_trusted: bool,
    ) -> Result<ReconcilePlan> {
        if cache_trusted && let (Some(old), Some(step)) = (last, trunk_step) {
            return self.indexed_plan(old, main, step);
        }
        let commits = self.git.range_commits(None, main)?;
        // Commit bodies are already in parent-before-child order. Paint the old
        // tip's ancestors here rather than asking git for a second old..main walk.
        let new_commit_ids = last.filter(|old| *old != main).and_then(|old| {
            let mut seen = HashSet::from([old]);
            let mut found = false;
            let mut ids = Vec::new();
            for c in commits.iter().rev() {
                if seen.remove(c.id.as_str()) {
                    found |= c.id == old;
                    seen.extend(c.parents.iter().map(String::as_str));
                } else {
                    ids.push(c.id.clone());
                }
            }
            found.then_some(ids)
        });
        Ok(ReconcilePlan::FullRebuild {
            batches: build_step_batches(commits, None, main),
            rewritten: last != Some(main) && new_commit_ids.is_none(),
            new_commit_ids,
        })
    }

    /// Every edge out of old..main lands in the already indexed old history.
    /// The first-parent boundary of this range either is a known first parent,
    /// or calls for replay of the old reachable rows together with the new ones.
    fn indexed_plan(&self, old: &str, main: &str, step: i64) -> Result<ReconcilePlan> {
        if super::landings::trunk_position(&self.db, main)?.is_some()
            || self.git.rev(old)?.is_none()
        {
            return Ok(ReconcilePlan::FullRebuild {
                batches: self.git.step_batches(None, main)?,
                rewritten: true,
                new_commit_ids: None,
            });
        }
        let mut commits = self.git.range_commits(Some(old), main)?;
        if !commits.iter().any(|c| c.parents.iter().any(|p| p == old)) {
            // The ref was rewritten. Complete the full walk from the edges
            // crossing into the old graph, without reading the new commits again.
            let roots = excluded_parents(&commits);
            commits.extend(self.git.history_from_roots(&roots)?);
            return Ok(ReconcilePlan::FullRebuild {
                batches: build_step_batches(commits, None, main),
                rewritten: true,
                new_commit_ids: None,
            });
        }
        let mut boundary = Some(main);
        for c in commits.iter().rev() {
            if boundary == Some(&c.id) {
                boundary = c.parents.first().map(String::as_str);
            }
        }
        if boundary == Some(old) {
            let batches = build_step_batches(commits, Some(old), main);
            return Ok(ReconcilePlan::Incremental {
                batches,
                new_commit_ids: None,
                fork_step: step,
                undo: false,
            });
        }
        let new_ids = commits.iter().map(|c| c.id.clone()).collect();
        let fork = boundary
            .map(|s| super::landings::trunk_position(&self.db, s))
            .transpose()?
            .flatten();
        let fork_step = fork
            .filter(|(n, fp)| *fp && (1..=step).contains(n))
            .map(|(n, _)| n);
        let old_ids = {
            #[cfg(feature = "native-store")]
            {
                super::landings::positions_above(&self.db, fork_step.unwrap_or(0))?
            }
            #[cfg(not(feature = "native-store"))]
            {
                super::column(
                    &self.db,
                    "SELECT sha FROM trunk_positions WHERE step>?1",
                    [fork_step.unwrap_or(0)],
                )?
            }
        };
        let boundary = boundary.map(str::to_owned);
        commits.extend(self.git.commits_by_id(&old_ids)?);
        let stop = fork_step.and(boundary.as_deref());
        let batches = build_step_batches(commits, stop, main);
        Ok(match fork_step {
            Some(fork_step) => ReconcilePlan::Incremental {
                batches,
                new_commit_ids: Some(new_ids),
                fork_step,
                undo: true,
            },
            None => ReconcilePlan::FullRebuild {
                batches,
                rewritten: false,
                new_commit_ids: Some(new_ids),
            },
        })
    }

    /// Inside a write transaction: record what `look` saw. Returns `None` if
    /// another writer advanced `last_main`/`trunk_main` first.
    fn record(
        &self,
        db: &Connection,
        seen: &Seen,
        shared: bool,
    ) -> Result<Option<(Vec<i64>, bool)>> {
        if meta_get(db, "last_main")? != seen.last || meta_get(db, TRUNK_MAIN)? != seen.trunk_main {
            return Ok(None);
        }
        let main_moved = seen.last.is_some() && seen.last.as_deref() != Some(seen.main.as_str());
        let (outcome, rewritten) = match &seen.plan {
            ReconcilePlan::UpToDate => return Ok(Some((Vec::new(), false))),
            ReconcilePlan::Incremental {
                batches,
                new_commit_ids,
                fork_step,
                undo,
            } => {
                let ids = external_scope(shared, batches, new_commit_ids.as_deref());
                let outcome = apply_reconcile(
                    &self.git,
                    db,
                    batches,
                    ReconcileMode::Incremental {
                        fork_step: *fork_step,
                        undo: *undo,
                    },
                    ids.as_deref(),
                    &seen.main,
                )?;
                (outcome, false)
            }
            ReconcilePlan::FullRebuild {
                batches,
                rewritten,
                new_commit_ids,
            } => {
                let ids = external_scope(shared, batches, new_commit_ids.as_deref());
                let outcome = apply_reconcile(
                    &self.git,
                    db,
                    batches,
                    ReconcileMode::FullRebuild,
                    ids.as_deref(),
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
        // Mark conflicts stale whenever main moved OR cache rebuild changed state (R-08).
        if seen.last.as_deref() != Some(seen.main.as_str()) || outcome.state_changed {
            mark_stale(db, "")?;
        }
        Ok(Some((outcome.settled_ids, outcome.state_changed)))
    }

    pub(crate) fn note_refresh_error(&self, error: Error) {
        self.request.reconciled_main.take();
        self.request.refresh_errors.borrow_mut().push(error);
    }

    pub(crate) fn recorded(&self, main: String) -> Result<String> {
        if let Err(error) = crate::conflict::refresh(self, None) {
            self.note_refresh_error(error);
        } else if self.request.refresh_errors.borrow().is_empty() {
            *self.request.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }
}

/// Ordinary advances report first-parent steps. Shared advances expose all new
/// reachable commits. The same set filters counts during a replay.
fn external_scope(
    shared: bool,
    batches: &[StepBatch],
    new: Option<&[String]>,
) -> Option<Vec<String>> {
    if shared {
        return new.map(<[_]>::to_vec);
    }
    let new = new.map(|ids| ids.iter().collect::<std::collections::HashSet<_>>());
    Some(
        batches
            .iter()
            .map(|b| &b.tip_id)
            .filter(|id| new.as_ref().is_none_or(|s| s.contains(id)))
            .cloned()
            .collect(),
    )
}

fn excluded_parents(commits: &[StepCommit]) -> Vec<String> {
    let new: HashSet<_> = commits.iter().map(|c| &c.id).collect();
    commits
        .iter()
        .flat_map(|c| &c.parents)
        .filter(|p| !new.contains(p))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}
