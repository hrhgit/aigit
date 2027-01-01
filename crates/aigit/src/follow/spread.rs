//! Distribute per-directory tickets over bounded workers. No worker holds a
//! scheduler transaction while opening a worktree, calling Git or a plugin.
use super::db::{Cursor, Target, Ticket};
use super::progress::BusyLock;
use super::scheduler;
use crate::center::Center;
use crate::mirror::{
    self,
    branch::{branch_ref, seen_key},
};
use crate::workdir::{
    self, DirIdentity, LOCK as WORK_LOCK, TryOpenChecked, WorkDir,
    catch_up::{CatchUpOutcome, catch_up_outcome},
    worktree::{self, Worktree},
    write::WORK_JOURNAL,
};
use aigit_core::error::{Error, Result};
use aigit_core::git::{CheckoutBatch, MAIN};
use aigit_core::platform::{self, LockContext, test_pause};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Default)]
pub(super) struct SpreadOutcome {
    pub brought: Vec<String>,
    pub start_main: Option<String>,
}
#[derive(Default)]
struct DirResult {
    reason: Option<&'static str>,
    brought: Option<String>,
    busy: Option<BusyLock>,
}

impl DirResult {
    fn busy(lock: BusyLock) -> Self {
        Self {
            brought: None,
            reason: Some("busy"),
            busy: Some(lock),
        }
    }
}

/// A directory already at (or ahead of) `main` with nothing half done,
/// failed or blocked has nothing to follow: a recheck would only open it.
/// Closing its landed change is left to `close_done_at_main` after the walk.
fn settled_at(center: &Center, gitdir: &Path, main: &str) -> bool {
    if gitdir.join(WORK_JOURNAL).exists() {
        return false;
    }
    let Some(st) = WorkDir::glance_gitdir(gitdir) else {
        return false;
    };
    let pending = st.merging.is_some() || st.following.is_some();
    if st.change.is_some()
        || pending
        || st.catch_up_error.message().is_some()
        || st.catch_up_blocked != Default::default()
    {
        return false;
    }
    let Ok((head, _)) = center.git.head_position(gitdir) else {
        return false;
    };
    head == main || center.git.is_ancestor(main, &head).unwrap_or(false)
}

fn record_catch_up_error(wd: &mut WorkDir, start_main: &str, message: String) {
    wd.state.catch_up_error.set(message, start_main.to_string());
    let _ = wd.save();
}

/// Route an enlisted worktree checked out on `aigit.main` through the single
/// unified [`mirror::follow_main_checkout`] path so `spread` and `mirror::align`
/// preserve staged edits and record `branch_note` identically. Returns `Some`
/// when the worktree is on `main_ref` (handled), `None` otherwise.
fn spread_main_checkout(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    start_main: &str,
) -> Result<Option<DirResult>> {
    let (head, cur_branch) = wd.position()?;
    if cur_branch.as_deref() != Some(main_ref) {
        return Ok(None);
    }
    if center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(Some(DirResult {
            reason: Some("blocked"),
            ..Default::default()
        }));
    }
    let Some(main_now) = center.git.ref_commit(MAIN)? else {
        return Ok(Some(DirResult {
            reason: Some("blocked"),
            ..Default::default()
        }));
    };
    let has_in_progress = wd.state.following.is_some() || wd.state.merging.is_some();
    if head == main_now && !has_in_progress {
        wd.clear_catch_up_notes();
        let _ = workdir::close_if_done_at_main(center, wd, &main_now);
        wd.save_if_dirty()?;
        return Ok(Some(DirResult::default()));
    }
    if !center.git.is_ancestor(&head, &main_now)? {
        return Ok(Some(DirResult {
            reason: Some("blocked"),
            ..Default::default()
        }));
    }
    let res = match mirror::follow_main_checkout(center, wd, main_ref, &main_now, &head) {
        Ok(res) => res,
        Err(e) => {
            record_catch_up_error(wd, start_main, e.message);
            return Ok(Some(DirResult {
                reason: Some("error"),
                ..Default::default()
            }));
        }
    };
    Ok(Some(DirResult {
        reason: res.failed.is_some().then_some("blocked"),
        brought: res.caught_up.map(|r| r.to_string_lossy().into_owned()),
        busy: res.busy,
    }))
}

struct Job {
    wt: Worktree,
    row: Ticket,
    checkout_batch: CheckoutBatch,
}

fn attempt(center: &Center, job: &Job, target: &Target) -> Result<DirResult> {
    let wt = &job.wt;
    let identity = DirIdentity(job.row.id.clone());
    let mut wd = match WorkDir::open_if_free_matching(
        center,
        wt.root.clone(),
        wt.gitdir.clone(),
        &identity,
    )? {
        TryOpenChecked::Free(wd) => wd,
        TryOpenChecked::CommandBusy => {
            return Ok(DirResult::busy(BusyLock::Flock(wt.gitdir.join(WORK_LOCK))));
        }
        TryOpenChecked::Occupied => {
            return Ok(DirResult {
                reason: Some("held"),
                ..Default::default()
            });
        }
        TryOpenChecked::IdentityMismatch => {
            return Ok(DirResult {
                reason: Some("identity"),
                ..Default::default()
            });
        }
    };
    wd.git.share_checkout_batch(&job.checkout_batch);
    center.git.rest();
    if !center.cli.current(target, &job.row)?
        || center.git.ref_commit(MAIN)?.as_ref() != Some(&target.main)
        || !mirror::state::follows(center)
        || center.main_branch != target.config
        || !center.main_branch_current()?
    {
        return Ok(DirResult {
            reason: Some("changed"),
            ..Default::default()
        });
    }
    if let Some(result) = spread_main_checkout(center, &mut wd, &branch_ref(center), &target.main)?
    {
        return Ok(result);
    }
    let (brought, err, mut reason) = match catch_up_outcome(center, &mut wd) {
        Ok(walk) => {
            let reason = match walk.outcome {
                CatchUpOutcome::Busy => Some("busy"),
                CatchUpOutcome::Blocked { .. } => Some("blocked"),
                CatchUpOutcome::Deferred if wd.state.catch_up_error.matches_main(&target.main) => {
                    Some("error")
                }
                CatchUpOutcome::Deferred
                    if wd.head()?.as_str() != target.main
                        && !center.git.is_ancestor(&target.main, &wd.head()?)? =>
                {
                    Some("deferred")
                }
                _ => None,
            };
            (
                walk.progressed
                    .then(|| wd.root.to_string_lossy().into_owned()),
                walk.error,
                reason,
            )
        }
        Err(e) => (None, Some(e), None),
    };
    if let Some(e) = err {
        if e.code == "busy" {
            reason = Some("busy");
        } else {
            record_catch_up_error(&mut wd, &target.main, e.message);
            reason = Some("error");
        }
    }
    let busy = (reason == Some("busy"))
        .then(|| BusyLock::detect(center, &wt.gitdir, wd.branch().ok().flatten().as_deref()));
    Ok(DirResult {
        brought,
        busy,
        reason,
    })
}

fn consume(center: &Center, job: Job, target: &Target) -> Result<DirResult> {
    // Drop the writer before registering any dependency or acknowledging work.
    let res = match attempt(center, &job, target) {
        Ok(out) => out,
        Err(e) => {
            complain!(
                "aigit: {} 没能跟上主干：{}",
                job.wt.root.display(),
                e.message
            );
            DirResult {
                reason: Some("error"),
                ..Default::default()
            }
        }
    };
    if res.reason != Some("changed") {
        let dependency = res.busy.as_ref().map(BusyLock::encode).transpose()?;
        let reason = if res.busy.is_some() {
            Some("busy")
        } else {
            res.reason
        };
        center
            .cli
            .settle(target, &job.row, reason, dependency.as_deref())?;
    }
    Ok(res)
}

const PAGE: usize = 32;

struct Pages {
    cursor: Cursor,
    rows: std::vec::IntoIter<Ticket>,
    last: bool,
}

impl Pages {
    fn load(center: &Center, goal: &Target, mut cursor: Cursor) -> Result<Self> {
        let rows = center.cli.next_page(goal, PAGE, &mut cursor)?;
        Ok(Self {
            cursor,
            last: rows.len() < PAGE,
            rows: rows.into_iter(),
        })
    }

    fn next(&mut self, center: &Center, goal: &Target) -> Result<Option<Ticket>> {
        if !self.last && self.rows.len() == 0 {
            *self = Self::load(center, goal, std::mem::take(&mut self.cursor))?;
        }
        Ok(self.rows.next())
    }
}

struct Batch<'a> {
    goal: &'a Target,
    skip: &'a [PathBuf],
    live: Option<HashMap<String, Worktree>>,
    pages: Mutex<Pages>,
    checkout_batch: CheckoutBatch,
}

impl Batch<'_> {
    fn resolve_worktree(&self, center: &Center, row: &Ticket) -> Result<Option<Worktree>> {
        if let Some(live) = &self.live {
            if let Some(wt) = live.get(&row.id) {
                return Ok(Some(wt.clone()));
            }
        } else if let Some(os) = platform::os_str_from_bytes(&row.gitdir)
            && let Some(wt) = worktree::locate_ticket(center, Path::new(&os), &row.id)
        {
            return Ok(Some(wt));
        }
        if !row.requested() {
            return Ok(None);
        }
        // A connection or move may have become visible after the scan.
        Ok(worktree::unique_tracked(center)?
            .into_iter()
            .find(|(_, id)| id.0 == row.id)
            .map(|(wt, _)| wt))
    }

    fn work(&self, center: &Center) -> Result<Vec<String>> {
        let mut brought = Vec::new();
        loop {
            // Serialize access to the short-lived cursor only. Never wait for
            // another worker's callback to finish before moving to a new page.
            let next = self
                .pages
                .lock()
                .expect("ticket cursor")
                .next(center, self.goal)?;
            let Some(row) = next else { break };
            let Some(wt) = self.resolve_worktree(center, &row)? else {
                center
                    .cli
                    .settle(self.goal, &row, Some("unavailable"), None)?;
                continue;
            };
            if row.gitdir != platform::path_bytes(wt.gitdir.as_os_str())?
                || self.skip.contains(&wt.root)
            {
                center.cli.settle(self.goal, &row, Some("blocked"), None)?;
                continue;
            }
            let job = Job {
                wt,
                row,
                checkout_batch: self.checkout_batch.clone(),
            };
            if let Some(dir) = consume(center, job, self.goal)?.brought {
                brought.push(dir);
            }
        }
        Ok(brought)
    }

    fn run(self, center: &Center, workers: usize) -> Result<Vec<String>> {
        if workers <= 1
            || [
                "AIGIT_TEST_PAUSE",
                "AIGIT_FAILPOINT",
                "AIGIT_TEST_ERRORPOINT",
            ]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
        {
            return self.work(center);
        }
        let snap = center.attached_snap_for(&self.goal.main);
        let common = center.git.common.as_path();
        let context = LockContext::capture();
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    s.spawn(|| {
                        let _frame = context.enter();
                        let c = Center::open(common)?;
                        if let Some((m, changes)) = &snap {
                            c.seed_attached_snap(m.clone(), changes.clone());
                        }
                        self.work(&c)
                    })
                })
                .collect();
            let mut brought = Vec::new();
            for worker in handles {
                brought.extend(
                    worker
                        .join()
                        .map_err(|_| Error::new("workdir", "跟随工作线程异常退出"))??,
                );
            }
            Ok(brought)
        })
    }
}

fn collect_gone_dirs(
    center: &Center,
    live: &HashMap<String, Worktree>,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mut prune = Vec::new();
    for (id, gitdir_bytes) in center.cli.all_follow_dirs()? {
        if live.contains_key(&id) {
            continue;
        }
        if let Some(os) = platform::os_str_from_bytes(&gitdir_bytes)
            && worktree::is_gitdir_gone(Path::new(&os), &id)
        {
            prune.push((id, gitdir_bytes));
        }
    }
    Ok(prune)
}

fn run_inventory(
    center: &Center,
    target: &Target,
    recheck: bool,
) -> Result<Option<HashMap<String, Worktree>>> {
    let (tracked, has_issues) = worktree::unique_tracked_status(center)?;
    let mut live = HashMap::with_capacity(tracked.len());
    let mut paths = Vec::with_capacity(tracked.len());
    for (wt, id) in tracked {
        let check = recheck
            && target.inventory_round == target.round
            && !settled_at(center, &wt.gitdir, &target.main);
        paths.push((
            id.0.clone(),
            platform::path_bytes(wt.gitdir.as_os_str())?,
            check,
        ));
        live.insert(id.0, wt);
    }
    let prune = collect_gone_dirs(center, &live)?;
    if !center
        .cli
        .inventory_with(target, &paths, &prune, has_issues)?
    {
        return Ok(None);
    }
    Ok(Some(live))
}

/// Cover the inventory once per target (and on explicit recalibration when
/// previous inventory saw duplicate/unreadable identities or `identity`/
/// `unavailable` rows). Otherwise avoid enumerating all worktrees: inspect
/// only deferred rows on calibration and resolve tickets directly by `gitdir`.
pub(super) fn run_pass(center: &Center, skip: &[PathBuf], recheck: bool) -> Result<SpreadOutcome> {
    let Some(target) = scheduler::observe(center)? else {
        return Ok(SpreadOutcome::default());
    };
    let mut outcome = SpreadOutcome {
        start_main: Some(target.main.clone()),
        ..Default::default()
    };
    let mut force_rescan =
        target.inventory_round != target.round || (recheck && target.inventory_issues);
    let due = center.cli.due(&target)?;
    // A background run can be due solely for record checks. Revisiting
    // deferred directories then would reissue waits for locks still held.
    // The normal end-of-pass check still wakes any lock that became free.
    if !due && !force_rescan && (!recheck || crate::background::on()) {
        return Ok(outcome);
    }
    if !force_rescan && recheck {
        for (_, gitdir_bytes, reason) in center.cli.deferred_dirs(&target)? {
            if matches!(reason.as_str(), "identity" | "unavailable")
                || platform::os_str_from_bytes(&gitdir_bytes)
                    .is_some_and(|os| !settled_at(center, Path::new(&os), &target.main))
            {
                force_rescan = true;
                break;
            }
        }
    }
    if !due && !force_rescan {
        return Ok(outcome);
    }
    if due {
        test_pause("spread");
    }
    let live = if force_rescan {
        let Some(live) = run_inventory(center, &target, recheck)? else {
            return Ok(outcome);
        };
        Some(live)
    } else {
        None
    };
    let pages = Pages::load(center, &target, Cursor::default())?;
    let workers = pages.rows.len().min(super::WORKERS);
    if workers > 0 {
        if center.attached_snap_for(&target.main).is_none() {
            let _ = center.fetch_attached();
        }
        test_pause("spread_before_open");
        let batch = Batch {
            goal: &target,
            skip,
            live,
            pages: Mutex::new(pages),
            checkout_batch: CheckoutBatch::default(),
        };
        outcome.brought = batch.run(center, workers)?;
        outcome.brought.sort();
    }
    if due {
        test_pause("spread_before_seen");
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::spread_main_checkout;
    use crate::center::Center;
    use crate::mirror::branch::{branch_ref, seen_key};
    use crate::workdir::WorkDir;
    use std::fs;
    use std::process::Command;

    #[test]
    fn spread_main_checkout_at_main_clears_both_error_and_blocked_notes() {
        let root =
            std::env::temp_dir().join(format!("aigit-test-spread-notes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("repo");
        fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("HOME", &root)
                .env("XDG_CONFIG_HOME", root.join(".config"))
                .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.name", "tester"]);
        run_git(&["config", "user.email", "tester@example.invalid"]);
        run_git(&["commit", "--allow-empty", "-q", "-m", "init"]);

        let common = Center::common_dir(&dir).unwrap();
        let center = Center::init(&common, &dir, Some("main")).unwrap();
        let main = center.main_info(true).unwrap().main;
        center.cli.set(&seen_key(&center), &main).unwrap();

        let mut wd = WorkDir::open(&center, &dir).unwrap();
        wd.enlist().unwrap();
        wd.state.catch_up_error.set("err", main.clone());
        wd.state
            .catch_up_blocked
            .set(vec!["f.txt".into()], main.clone(), false, true);
        wd.save().unwrap();

        let main_ref = branch_ref(&center);
        let handled = spread_main_checkout(&center, &mut wd, &main_ref, &main).unwrap();
        assert!(handled.is_some());
        assert_eq!(wd.state.catch_up_error.message(), None);
        assert_eq!(wd.state.catch_up_blocked, Default::default());

        let reloaded = WorkDir::glance_gitdir(&wd.gitdir).unwrap();
        assert_eq!(reloaded.catch_up_error.message(), None);
        assert_eq!(reloaded.catch_up_blocked, Default::default());
        let _ = fs::remove_dir_all(&root);
    }
}
