//! Single-directory automatic catch-up decision (`catch_up_outcome`),
//! shared by `spread` and `mirror::align`.
use super::done::reached_main;
use super::follow::FollowOutcome;
use super::follow_steps::{FollowSteps, Target};
use super::state::Following;
use super::write::{FinalizeOutcome, FollowSample, IndexMove, StagedPlan};
use super::{WorkDir, git_busy, strings, text};
use crate::center::Center;
use crate::mirror::Who;
use crate::mirror::branch::{branch_ref, seen_key};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use serde_json::json;
use std::collections::BTreeSet;
use std::ops::ControlFlow;

/// Deferred peer-only catch-up returned by `before_publish` and run by
/// `publish_only` after recording the local version, under the same `aigit-work.lock`.
pub(super) struct PeerCatchUp {
    main: String,
    base: String,
    steps: FollowSteps,
}

impl PeerCatchUp {
    pub(super) fn main(&self) -> &str {
        &self.main
    }
}

/// Detailed result of `catch_up_outcome` so `mirror::align` can distinguish
/// transient busy/deferral from a genuine block (normal dirty vs failure).
pub(crate) enum CatchUpOutcome {
    /// Main was brought in and HEAD advanced.
    CaughtUp,
    /// Nothing to do right now, or deferred (in-flight queue entry, HEAD moved).
    Deferred,
    /// Worktree or branch lock busy right now: never write `catch_up_error`, retry later.
    Busy,
    /// Blocked by local edits on changed files (`dirty: true, failed: false`) or by
    /// ignored files / failed `followCommand` (`failed: true`).
    Blocked {
        why: Option<String>,
        dirty: bool,
        failed: bool,
        files: Vec<String>,
    },
}

/// Result of walking one or more automatic catch-up steps, keeping `progressed`
/// even when a later step is blocked, busy, deferred, or fails (X21).
pub(crate) struct CatchUpWalk {
    pub progressed: bool,
    pub outcome: CatchUpOutcome,
    pub error: Option<aigit_core::error::Error>,
}

/// Finish any in-progress `following` (from a killed `followCommand`) or
/// resolved `merging` record, running `reached_main` on completion (W05 #2).
pub(crate) fn settle_in_progress(center: &Center, wd: &mut WorkDir) -> Result<bool> {
    Ok(settle_in_progress_detail(center, wd)?.0)
}

fn settle_in_progress_detail(center: &Center, wd: &mut WorkDir) -> Result<(bool, bool)> {
    let had_following = wd.state.following.is_some();
    let follow = wd.settle_follow(center, Who::Follow)?;
    let mut progressed = matches!(follow, FollowOutcome::CaughtUp);
    let mut busy = had_following && matches!(follow, FollowOutcome::Deferred);
    if !busy
        && let Some(m) = wd.state.merging.clone()
        && wd.state.unresolved.is_empty()
        && git_busy(&wd.gitdir).is_none()
    {
        let tree = wd.peek_tree(center)?;
        match wd.finalize(center, &tree, Who::Follow)? {
            FinalizeOutcome::Done => {
                reached_main(center, wd, Some(&tree), &m.main, true)?;
                wd.clear_write_step()?;
                progressed = true;
            }
            FinalizeOutcome::Busy => busy = true,
            FinalizeOutcome::Moved => {}
        }
    }
    Ok((progressed, busy))
}

/// Whether this directory's bound change has an actively queued entry
/// (`queued`, excluding `waiting` per acceptance #84).
pub(crate) fn change_worked_on(center: &Center, wd: &WorkDir) -> Result<bool> {
    let Some(change) = wd.state.change.as_deref() else {
        return Ok(false);
    };
    let resp = center.ask(json!({"op": "changes", "ids": [change], "on_disk": true}))?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(false);
    };
    if item["ok"] != true {
        if item["error"] == "not_found" {
            return Ok(false);
        }
        return Err(super::view::item_err(item));
    }
    Ok(item["last_entry_state"].as_str() == Some("queued"))
}

/// Unified catch-up used by `spread` (always runs outside `branch.lock`;
/// moving `refs/heads/<main>` goes through `mirror::advance`).
pub(crate) fn catch_up_outcome(center: &Center, wd: &mut WorkDir) -> Result<CatchUpWalk> {
    let main_ref = branch_ref(center);
    let (head, cur_branch) = wd.position()?;
    let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
    if on_main && center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(CatchUpWalk {
            progressed: false,
            outcome: CatchUpOutcome::Deferred,
            error: None,
        });
    }
    let (progressed, busy) = settle_in_progress_detail(center, wd)?;
    if busy {
        return Ok(CatchUpWalk {
            progressed,
            outcome: CatchUpOutcome::Busy,
            error: None,
        });
    }
    wd.refresh_merging(center)?;
    wd.save_if_dirty()?;
    let Some(main) = center.git.ref_commit(MAIN)? else {
        return Ok(CatchUpWalk {
            progressed,
            outcome: CatchUpOutcome::Deferred,
            error: None,
        });
    };
    let base = wd.base_against(center, &main)?;
    if base == main {
        if wd.state.catch_up_blocked.clear() {
            wd.state_dirty.set(true);
            let _ = wd.save_if_dirty();
        }
        let _ = super::done::close_if_done_at_main(center, wd, &main)?;
        return Ok(CatchUpWalk {
            progressed,
            outcome: if progressed {
                CatchUpOutcome::CaughtUp
            } else {
                CatchUpOutcome::Deferred
            },
            error: None,
        });
    }
    let steps = FollowSteps::for_dir(center, wd, &base, &main)?;
    run_steps(center, wd, &main_ref, on_main, &base, &steps, progressed)
}

fn run_steps(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    on_main: bool,
    base: &str,
    steps: &FollowSteps,
    mut progressed: bool,
) -> Result<CatchUpWalk> {
    let mut error = None;
    let stop = steps.walk(base, |from, to| {
        match catch_up_step(center, wd, main_ref, on_main, from, to) {
            Ok(CatchUpOutcome::CaughtUp) => {
                progressed = true;
                Ok(ControlFlow::Continue(()))
            }
            Ok(other) => Ok(ControlFlow::Break(other)),
            Err(e) => {
                error = Some(e);
                Ok(ControlFlow::Break(CatchUpOutcome::Deferred))
            }
        }
    })?;
    let outcome = stop.unwrap_or(if progressed {
        CatchUpOutcome::CaughtUp
    } else {
        CatchUpOutcome::Deferred
    });
    Ok(CatchUpWalk {
        progressed,
        outcome,
        error,
    })
}

pub(crate) fn catch_up_step(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    on_main: bool,
    base: &str,
    target: &Target,
) -> Result<CatchUpOutcome> {
    if let Some(why) = wd.midway(true) {
        return Ok(CatchUpOutcome::Blocked {
            why: Some(format!("检出它的目录 {} 里{why}", wd.root.display())),
            dirty: false,
            failed: true,
            files: Vec::new(),
        });
    }
    let Some(main_now) = center.git.ref_commit(MAIN)? else {
        return Ok(CatchUpOutcome::Deferred);
    };
    if wd.base_against(center, &main_now)? != base {
        return Ok(CatchUpOutcome::Deferred);
    }
    if wd.state.catch_up_error.matches_main(&main_now) {
        return Ok(CatchUpOutcome::Deferred);
    }
    let (head, cur_branch) = wd.position()?;
    if on_main
        && (cur_branch.as_deref() != Some(main_ref)
            || center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str())
            || !center.git.is_ancestor(&head, &main_now)?)
    {
        return Ok(CatchUpOutcome::Deferred);
    }
    if change_worked_on(center, wd)? {
        return Ok(CatchUpOutcome::Deferred);
    }
    apply_catch_up(center, wd, base, &head, on_main, target, &main_now)
}

/// Paths this step must not write: conflicts, own edits it would change, and
/// staged-only content it would overwrite (`write::staged_check`, checked only when
/// nothing else blocks, since it reads the real index). The flag says the
/// paths are staged-only: uncommitted although the files equal HEAD.
#[allow(clippy::too_many_arguments)]
fn blocked_paths(
    center: &Center,
    wd: &WorkDir,
    head: &str,
    base: &str,
    main: &str,
    conflicts: &[String],
    written: &[String],
    own: &BTreeSet<String>,
    sample: Option<FollowSample>,
) -> Result<(BTreeSet<String>, bool)> {
    let mut blocked: BTreeSet<String> = conflicts.iter().cloned().collect();
    blocked.extend(written.iter().filter(|p| own.contains(*p)).cloned());
    if !blocked.is_empty() {
        return Ok((blocked, false));
    }
    let trees = [head, base, main].map(|c| center.git.tree_of(c));
    let [head_tree, base_tree, main_tree] = trees;
    match wd.staged_check_on(
        center,
        &head_tree?,
        &base_tree?,
        &main_tree?,
        IndexMove::Follow,
        sample,
    )? {
        StagedPlan::Blocked(paths) => Ok((paths.into_iter().collect(), true)),
        _ => Ok((blocked, false)),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_local_block(
    center: &Center,
    wd: &mut WorkDir,
    tree: &str,
    head: &str,
    error_main: &str,
    blocked: BTreeSet<String>,
    is_conflict: bool,
    staged: bool,
) -> Result<Option<CatchUpOutcome>> {
    if blocked.is_empty() {
        return Ok(None);
    }
    let files: Vec<String> = blocked.into_iter().collect();
    let uncommitted = staged || center.git.tree_of(head).ok().as_deref() != Some(tree);
    if wd.state.catch_up_blocked.set(
        files.clone(),
        error_main.to_string(),
        is_conflict,
        uncommitted,
    ) {
        wd.state_dirty.set(true);
    }
    wd.save_if_dirty()?;
    Ok(Some(CatchUpOutcome::Blocked {
        why: is_conflict.then(|| "主干和工作目录有冲突，请运行 aigit merge".into()),
        dirty: true,
        failed: false,
        files,
    }))
}

fn apply_catch_up(
    center: &Center,
    wd: &mut WorkDir,
    base: &str,
    head: &str,
    on_main: bool,
    target: &Target,
    error_main: &str,
) -> Result<CatchUpOutcome> {
    let (staged, sample) = wd.stage_follow_snapshot(center, head)?;
    let tree = staged.tree().to_string();
    let m = target.merge(center, wd, &tree, base)?;
    let commit_base = target.commit_base(center, head, base)?;
    let main = target.commit.clone();
    let merged = text(&m["tree"]);
    let written = center.git.changed_paths(&tree, &merged)?;
    let own: BTreeSet<_> = center
        .git
        .changed_paths(&text(&m["base_tree"]), &tree)?
        .into_iter()
        .collect();
    let conflicts = strings(&m["conflicts"]);
    let (blocked, staged_only) = blocked_paths(
        center, wd, head, base, &main, &conflicts, &written, &own, sample,
    )?;
    let is_conflict = !conflicts.is_empty();
    if let Some(blocked) = record_local_block(
        center,
        wd,
        &tree,
        head,
        error_main,
        blocked,
        is_conflict,
        staged_only,
    )? {
        return Ok(blocked);
    }
    if wd.state.catch_up_blocked.clear() {
        wd.state_dirty.set(true);
    }
    if on_main {
        let (now_head, now_branch) = wd.position()?;
        if now_branch.as_deref() != Some(branch_ref(center).as_str())
            || now_head != head
            || center.cli.get(&seen_key(center))?.as_deref() != Some(head)
            || !center.git.is_ancestor(head, &main)?
        {
            wd.save_if_dirty()?;
            return Ok(CatchUpOutcome::Deferred);
        }
    }
    staged.commit(wd)?;
    if let Some(line) = wd.follow_command()? {
        let run = Following {
            main,
            base: base.to_string(),
            head: head.to_string(),
            branch: wd.branch()?,
            from: tree,
            to: merged,
            commit_base,
            paths: Vec::new(),
            failed: false,
        };
        return match wd.follow_by(center, &line, run, &written, own, error_main)? {
            FollowOutcome::CaughtUp => Ok(CatchUpOutcome::CaughtUp),
            FollowOutcome::Blocked => Ok(CatchUpOutcome::Blocked {
                why: wd.state.catch_up_error.message().map(str::to_string),
                dirty: false,
                failed: true,
                files: Vec::new(),
            }),
            FollowOutcome::Deferred => Ok(CatchUpOutcome::Busy),
            FollowOutcome::Aborted => Ok(CatchUpOutcome::Deferred),
        };
    }
    match wd.apply_merge(
        center,
        main.clone(),
        Some(base),
        commit_base,
        super::state::TreeMove {
            from: tree.clone(),
            to: merged.clone(),
        },
        Vec::new(),
    ) {
        Err(e) if e.code == "changed" && e.data["ignored"].is_array() => {
            return Ok(CatchUpOutcome::Blocked {
                why: Some(e.message),
                dirty: false,
                failed: true,
                files: Vec::new(),
            });
        }
        Err(e) if e.code == "changed" => return Ok(CatchUpOutcome::Deferred),
        other => other?,
    }
    match wd.taken_in(center, &merged, &main)? {
        FinalizeOutcome::Done => Ok(CatchUpOutcome::CaughtUp),
        FinalizeOutcome::Busy => Ok(CatchUpOutcome::Busy),
        FinalizeOutcome::Moved => Ok(CatchUpOutcome::Deferred),
    }
}

/// A turn boundary shares spread's file, hold and conflict checks while holding
/// the same worktree lock as `publish_only`.
///
/// Two consequences from the same `FollowSteps`:
/// - Missed own landings must be followed before publishing so reverted or
///   already-landed changes are never published backwards (existing strict
///   semantics for `aigit.follow=false`, holds, and blocking errors).
/// - Peer-only trunk advances return `Some(PeerCatchUp)` so `publish_only`
///   records the local version first and then attempts a safe catch-up without
///   letting a block or failure cancel the completed publish.
pub(super) fn before_publish(center: &Center, wd: &mut WorkDir) -> Result<Option<PeerCatchUp>> {
    let main = center.main_info(true)?.main;
    let initial_base = wd.base_against(center, &main)?;
    if initial_base == main && wd.state.following.is_none() && wd.state.merging.is_none() {
        return Ok(None);
    }
    let initial_steps = FollowSteps::for_dir(center, wd, &initial_base, &main)?;
    if initial_steps.missed().is_none() {
        let peer = (initial_base != main
            && !super::hold::held(&wd.gitdir)
            && crate::mirror::branch::follows(center))
        .then_some(PeerCatchUp {
            main,
            base: initial_base,
            steps: initial_steps,
        });
        return Ok(peer);
    }
    follow_missed_before_publish(center, wd, &main)
}

fn follow_missed_before_publish(
    center: &Center,
    wd: &mut WorkDir,
    main: &str,
) -> Result<Option<PeerCatchUp>> {
    if !crate::mirror::branch::follows(center) {
        return aigit_core::error::err(
            "blocked",
            "自动跟随已关闭，请运行 aigit sync 并入错过的落地",
        );
    }
    if super::hold::held(&wd.gitdir) {
        return aigit_core::error::err("busy", "目录仍被占用，稍后再跟主干");
    }
    let main_ref = branch_ref(center);
    let (head, branch) = wd.position()?;
    let on_main = branch.as_deref() == Some(main_ref.as_str());
    if on_main && center.cli.get(&seen_key(center))?.as_deref() != Some(&head) {
        return aigit_core::error::err("busy", "主检出的位置已变化，请稍后再试");
    }
    let progressed = settle_in_progress(center, wd)?;
    wd.refresh_merging(center)?;
    wd.save_if_dirty()?;
    let base = wd.base_against(center, main)?;
    let steps = FollowSteps::for_dir(center, wd, &base, main)?;
    if steps.missed().is_none() {
        return Ok((base != main).then(|| PeerCatchUp {
            main: main.to_string(),
            base,
            steps,
        }));
    }
    let walk = run_steps(center, wd, &main_ref, on_main, &base, &steps, progressed)?;
    if let Some(e) = walk.error {
        return Err(e);
    }
    let now_base = wd.base_against(center, main)?;
    if wd.state.merging.is_none()
        && wd.state.following.is_none()
        && wd.state.unresolved.is_empty()
        && steps.all_own_followed(center, &now_base)?
    {
        return Ok(None);
    }
    let why = match walk.outcome {
        CatchUpOutcome::Blocked {
            why: Some(reason), ..
        } => reason,
        CatchUpOutcome::Busy => "工作目录或引用正忙，稍后再试".to_string(),
        _ => wd
            .state
            .catch_up_error
            .message()
            .unwrap_or("目录还没跟上主干，请运行 aigit sync")
            .to_string(),
    };
    aigit_core::error::err("blocked", why)
}

/// Safe peer-only catch-up after `publish_only` has recorded any local version,
/// still under `aigit-work.lock`. Follows only the starting trunk (`pending.main`),
/// always re-snapshots inside `catch_up_step` so concurrent local edits are never
/// overwritten from an earlier snapshot, and never reports a completed publish as
/// failed (recording non-transient reasons in `catch_up_error`).
pub(super) fn after_publish(center: &Center, wd: &mut WorkDir, pending: PeerCatchUp) -> bool {
    if super::hold::held(&wd.gitdir) || !crate::mirror::branch::follows(center) {
        return false;
    }
    match try_after_publish(center, wd, &pending) {
        Ok(progressed) => progressed,
        Err(e) if e.code == "busy" => false,
        Err(e) => {
            record_after_publish_error(center, wd, &pending.main, e.message);
            false
        }
    }
}

fn record_after_publish_error(center: &Center, wd: &mut WorkDir, fallback_main: &str, msg: String) {
    let err_main = center
        .git
        .ref_commit(MAIN)
        .ok()
        .flatten()
        .unwrap_or_else(|| fallback_main.to_string());
    if !wd.state.catch_up_error.matches_main(&err_main) {
        wd.state.catch_up_error.set(msg, err_main);
        let _ = wd.save();
    }
}

fn try_after_publish(center: &Center, wd: &mut WorkDir, pending: &PeerCatchUp) -> Result<bool> {
    let base = wd.base_against(center, &pending.main)?;
    if base == pending.main {
        return Ok(false);
    }
    let fresh;
    let steps = if base == pending.base {
        &pending.steps
    } else {
        fresh = FollowSteps::for_dir(center, wd, &base, &pending.main)?;
        if fresh.missed().is_some() {
            return Ok(false);
        }
        &fresh
    };
    let main_ref = branch_ref(center);
    let (head, cur_branch) = wd.position()?;
    let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
    if on_main && center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(false);
    }
    let walk = run_steps(center, wd, &main_ref, on_main, &base, steps, false)?;
    if let Some(e) = walk.error {
        return Err(e);
    }
    if let CatchUpOutcome::Blocked {
        why: Some(reason),
        failed: true,
        ..
    } = walk.outcome
    {
        record_after_publish_error(center, wd, &pending.main, reason);
    }
    Ok(walk.progressed)
}
