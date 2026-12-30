//! Work-directory commands: `sync`, `new`, `close`, and `abandon`.
use super::adopt::Adopt;
use super::done::reached_main;
use super::report::{ReportMode, report_with};
use super::{Describe, Outcome, WorkDir, clean, strings, text};
use crate::center::Center;
use crate::mirror::{Who, align::ensure_intake_synced, branch::branch_ref};
use aigit_core::error::{Result, err};
use aigit_core::platform::{failpoint, now, test_pause};
use serde_json::{Value, json};

use super::follow_steps::FollowSteps;
use super::state::TreeMove;
use super::write::{StagedPlan, WriteStep, staged_why};
use std::ops::ControlFlow;

/// `aigit sync`: record the current version, bring main into the files,
/// report. With `markers`, conflicts are written into the files to be resolved
/// (`aigit merge`); without, a conflict changes nothing.
pub fn sync(
    center: &Center,
    wd: &mut WorkDir,
    markers: bool,
    describe: &Describe,
) -> Result<Value> {
    sync_inner(center, wd, markers, describe).map_err(|e| wd.explain_git_locks(e))
}

fn sync_inner(
    center: &Center,
    wd: &mut WorkDir,
    markers: bool,
    describe: &Describe,
) -> Result<Value> {
    wd.check_idle()?;
    if wd.branch()?.as_deref() == Some(branch_ref(center).as_str()) {
        ensure_intake_synced(center, wd)?;
    }
    wd.settle_follow(center, Who::User)?;
    wd.check_resolved(center)?;
    if !wd.is_enlisted() {
        wd.enlist()?;
        crate::queue::record_gap::connected(center, wd)?;
    }
    wd.save_if_dirty()?;
    let mut out = Outcome::from_workdir(wd);
    let empty = Describe::default();
    let mut describe = describe;
    let mut main = center.main_info(true)?.main;
    // The files are read once. After that, what they contain changes only
    // by what this command itself puts into them, and that it knows.
    let mut tree = wd.snapshot(center)?;
    let mut round = 0;
    let base = loop {
        round += 1;
        if round > 8 {
            return err("busy", "这个改动一直有别人在发新版本，稍后再试");
        }
        wd.finalize(center, &tree, Who::User)?;
        let base = wd.base_against(center, &main)?;
        let (adopted, prefetched) = wd.adopt(center, &tree, &base, markers)?;
        match adopted {
            Adopt::No => {}
            Adopt::Conflict(paths) => {
                out.conflicts = paths;
                break base;
            }
            Adopt::Done(taken) => {
                tree = taken;
                out.merged = true;
                if !wd.state.unresolved.is_empty() {
                    break base;
                }
                continue;
            }
        }
        // Part of main written by `followCommand` is not this directory's:
        // publish once the steps below have brought that main in.
        let defer_publish = wd.follow_pending(center)?
            || (wd.state.change.is_none()
                && base != main
                && FollowSteps::for_dir(center, wd, &base, &main)?
                    .missed()
                    .is_some());
        if !defer_publish {
            // Empty-version guard and `closed` retry live in one place (`WorkDir::publish`).
            match wd.publish(center, &tree, &base, describe, None, prefetched) {
                Ok(Some((version, _))) => {
                    out.published = Some(version);
                    describe = &empty;
                }
                Ok(None) => {}
                Err(e) if e.code == "changed" => continue,
                Err(e) => return Err(e),
            }
        }
        if base == main {
            break base;
        }
        test_pause("merge");
        main = center
            .git
            .ref_commit(aigit_core::git::MAIN)?
            .unwrap_or(main);
        match walk_sync_steps(
            center,
            wd,
            &base,
            &main,
            markers,
            &mut tree,
            &mut describe,
            &empty,
            &mut out,
        )? {
            Some(StepStop::Break(base)) => break base,
            Some(StepStop::Retry) => continue,
            None => {}
        }
        // Next round: move HEAD, and publish the version on its new base.
    };
    if base == main
        && out.conflicts.is_empty()
        && let Some(ended) = reached_main(center, wd, Some(&tree), &main, false)?
    {
        out.closed = Some((ended.change, ended.reason));
    }
    if wd.state.merging.is_none() {
        wd.clear_write_step()?;
    }
    report_with(center, wd, out, ReportMode::Sync)
}

enum StepStop {
    Break(String),
    Retry,
}

#[allow(clippy::too_many_arguments)]
fn walk_sync_steps<'a>(
    center: &Center,
    wd: &mut WorkDir,
    base: &str,
    main: &str,
    markers: bool,
    tree: &mut String,
    describe: &mut &'a Describe,
    empty: &'a Describe,
    out: &mut Outcome,
) -> Result<Option<StepStop>> {
    let steps = FollowSteps::for_dir(center, wd, base, main)?;
    steps.walk(base, |from, to| {
        let m = to.merge(center, wd, tree, from)?;
        let commit_base = to.commit_base(center, &wd.head()?, from)?;
        let to_commit = to.commit.as_str();
        let conflicts = strings(&m["conflicts"]);
        if !conflicts.is_empty() && !markers {
            out.conflicts = conflicts;
            return Ok(ControlFlow::Break(StepStop::Break(from.to_owned())));
        }
        let theirs = center.git.tree_of(to_commit)?;
        let ours = center.git.tree_of(&wd.head()?)?;
        let from_tree = center.git.tree_of(from)?;
        if let StagedPlan::Blocked(paths) =
            wd.staged_check(center, &ours, &from_tree, &theirs, true)?
        {
            return err("blocked", staged_why(&paths));
        }
        let merged = text(&m["tree"]);
        let merged = if conflicts.is_empty() {
            merged
        } else {
            let branch = wd.branch()?;
            let ours_label = branch
                .as_deref()
                .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b))
                .unwrap_or("HEAD");
            let base_label = format!("base ({})", &from[..from.len().min(8)]);
            let theirs_label = format!(
                "{} ({})",
                center.main_branch,
                &to_commit[..to_commit.len().min(8)]
            );
            super::markers::relabel_conflict_markers(
                &center.git,
                &merged,
                &conflicts,
                ours_label,
                &base_label,
                &theirs_label,
            )?
        };
        wd.apply_merge(
            center,
            to_commit.to_owned(),
            None,
            commit_base,
            TreeMove {
                from: tree.clone(),
                to: merged.clone(),
            },
            conflicts,
        )?;
        out.merged |= merged != *tree;
        *tree = merged;
        if !wd.state.unresolved.is_empty() {
            return Ok(ControlFlow::Break(StepStop::Break(from.to_owned())));
        }
        wd.finalize(center, tree, Who::User)?;
        if wd.base_against(center, main)? != to_commit {
            return err("busy", "并入期间 HEAD 已移动，稍后再试");
        }
        if to_commit != main {
            wd.clear_write_step()?;
        }
        if to_commit != main
            && !wd.follow_pending(center)?
            && (wd.state.change.is_some() || steps.all_own_followed(center, to_commit)?)
        {
            match wd.publish(center, tree, to_commit, describe, None, None) {
                Ok(Some((version, _))) => {
                    out.published = Some(version);
                    *describe = empty;
                }
                Ok(None) => {}
                Err(e) if e.code == "changed" => {
                    return Ok(ControlFlow::Break(StepStop::Retry));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(ControlFlow::Continue(()))
    })
}

/// Ask the center to close `change`, saying why.
pub(super) fn close_change(center: &Center, change: &str, reason: &str) -> Result<Value> {
    center.ask(json!({"op": "close", "change": change, "reason": reason}))
}

/// `aigit new`: what is done here from now on is another change.
pub fn new_change(center: &Center, wd: &mut WorkDir, title: Option<&str>) -> Result<Value> {
    let old = wd.state.change.clone();
    if let Some(change) = &old
        && let Err(e) = close_change(center, change, "replaced")
        && e.code != "not_found"
    {
        return Err(e);
    }
    wd.forget();
    wd.clear_steps();
    wd.state.last_landed = None;
    wd.state.next_title = title.map(clean).filter(|t| !t.is_empty());
    let connect = !wd.is_enlisted();
    wd.save()?;
    if connect {
        crate::queue::record_gap::connected(center, wd)?;
    }
    Ok(json!({"closed": old, "title": wd.state.next_title}))
}

/// `aigit close`: close this directory's change, or any change by id. Files stay as they are.
pub fn close(center: &Center, mut wd: Option<&mut WorkDir>, id: Option<&str>) -> Result<Value> {
    if let Some(w) = wd.as_deref_mut() {
        w.save_if_dirty()?;
    }
    let target = match id {
        Some(id) => id.to_string(),
        None => match wd.as_ref().and_then(|w| w.state.change.clone()) {
            Some(change) => change,
            None => {
                let text = "这个目录没有进行中的改动；要关别的改动请给出改动号";
                return err("nothing", text);
            }
        },
    };
    let closed = close_change(center, &target, "closed")?;
    let resolved_id = closed["id"].as_str().unwrap_or(&target);
    if let Some(w) = wd
        && w.state.change.as_deref() == Some(resolved_id)
    {
        w.forget();
        w.save()?;
    }
    let (machine, merge_rules) = center.center_meta()?;
    Ok(super::view::cli_status(
        &closed,
        &closed["main"],
        &machine,
        &merge_rules,
    ))
}

struct AbandonPlan {
    main: String,
    main_tree: String,
    tree: String,
    head: String,
    branch: Option<String>,
}

fn prepare_abandon(center: &Center, wd: &mut WorkDir) -> Result<AbandonPlan> {
    wd.check_idle()?;
    wd.check_no_pending_write(center)?;
    wd.settle_follow(center, Who::User)?;
    wd.ensure_worktree()?;
    let main = center.main_info(true)?.main;
    let (head, branch) = wd.position()?;
    let main_ref = branch_ref(center);
    if branch.as_deref() == Some(main_ref.as_str())
        && head != main
        && !center.git.is_ancestor(&head, &main)?
    {
        let short_head = &head[..head.len().min(12)];
        let short_main = &main[..main.len().min(12)];
        let e = aigit_core::error::Error::new(
            "apart",
            format!(
                "主分支 {}（{short_head}）上有还没收进主干（{short_main}）的提交，aigit abandon 不会替你把它们收进主干，也不会直接丢掉它们。想把这些提交收进主干再放弃未提交修改，先运行 aigit sync；想连这些提交一起丢掉回到主干，先运行 git reset --hard refs/aigit/main",
                center.main_branch
            ),
        );
        return Err(e.with(json!({
            "branch": center.main_branch,
            "head": head,
            "main": main,
        })));
    }
    let tree = wd.snapshot(center)?;
    let main_tree = center.git.tree_of(&main)?;
    wd.check_abandon_index(&main_tree)?;
    // Guard ignored files before closing or resetting so a blocked abandon leaves state untouched.
    if tree != main_tree
        && let Some(lost) = wd.ignored_in_the_way(&tree, &main_tree)?
    {
        return Err(lost.into_error());
    }
    Ok(AbandonPlan {
        main,
        main_tree,
        tree,
        head,
        branch,
    })
}

/// `aigit abandon`: save a backup commit, reset files/index/HEAD to main via
/// `WriteStep`, and only then close the change as `abandoned` (W25).
pub fn abandon(center: &Center, wd: &mut WorkDir) -> Result<Value> {
    let plan = prepare_abandon(center, wd)?;
    let change = wd.state.change.clone();
    let note = "aigit: 放弃前的备份\n";
    let backup = center
        .git
        .commit_tree(&plan.tree, &[&plan.head], note, &wd.ident(), now())?;
    let kept = format!("refs/aigit/abandoned/{backup}");
    center
        .git
        .update_ref(&kept, &backup, None, None)?
        .require_moved(&kept)?;
    let step = WriteStep::abandon(
        wd.git_dir_rel(center),
        plan.branch.clone(),
        plan.head.clone(),
        plan.main.clone(),
        TreeMove {
            from: plan.tree.clone(),
            to: plan.main_tree.clone(),
        },
    );
    wd.write_step(center, &step, "abandon_before_files")?;
    wd.reset_head_and_index(center, plan.branch.as_deref(), &plan.head, &plan.main)?;
    failpoint("abandon_after_ref");
    if let Some(id) = &change
        && let Err(e) = close_change(center, id, "abandoned")
        && e.code != "not_found"
    {
        return Err(e);
    }
    wd.end_abandon(center, &plan.main_tree, Vec::new())?;
    wd.clear_write_step()?;
    Ok(json!({"abandoned": change, "backup": backup, "main": plan.main}))
}

impl WorkDir {
    pub(super) fn end_abandon(
        &mut self,
        center: &Center,
        merged_tree: &str,
        unresolved: Vec<String>,
    ) -> Result<()> {
        self.forget();
        self.clear_steps();
        self.state.last_landed = None;
        self.state.catch_up_error.clear();
        self.state.merging = None;
        self.state.following = None;
        self.set_unresolved(center, merged_tree, None, unresolved)?;
        self.save()
    }
}
