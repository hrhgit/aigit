//! Work-directory commands: `sync`, `new`, `close`, and `abandon`.
use super::adopt::Adopt;
use super::done::reached_main;
use super::report::{ReportMode, report_with};
use super::snapshot::INDEX;
use super::{Describe, Outcome, WorkDir, ask, clean, strings, text};
use crate::center::Center;
use crate::mirror::{Who, align::ensure_intake_synced, branch::branch_ref};
use aigit_core::error::{Result, err};
use aigit_core::platform::{now, test_pause};
use serde_json::{Value, json};

/// `aigit sync`: record the current version, bring main into the files,
/// report. With `markers`, conflicts are written into the files to be resolved
/// (`aigit merge`); without, a conflict changes nothing.
pub fn sync(
    center: &Center,
    wd: &mut WorkDir,
    markers: bool,
    describe: &Describe,
) -> Result<Value> {
    wd.check_idle()?;
    if wd.branch()?.as_deref() == Some(branch_ref(center).as_str()) {
        ensure_intake_synced(center)?;
    }
    wd.settle_follow(center, Who::User)?;
    wd.check_resolved()?;
    wd.enlist()?;
    let mut out = Outcome::default();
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
        if base == main {
            break base;
        }
        test_pause("merge");
        let merge_req = |change: Option<&str>| {
            ask(
                center,
                json!({"op": "merge", "change": change, "tree": tree, "base": base}),
            )
        };
        let m = match merge_req(wd.state.change.as_deref()) {
            Ok(m) => m,
            Err(e) if e.code == "not_found" && wd.state.change.is_some() => merge_req(None)?,
            Err(e) => return Err(e),
        };
        main = text(&m["main"]);
        if base == main {
            break base;
        }
        let conflicts = strings(&m["conflicts"]);
        if !conflicts.is_empty() && !markers {
            out.conflicts = conflicts;
            break base;
        }
        let merged = text(&m["tree"]);
        wd.apply(&tree, &merged)?;
        out.merged |= merged != tree;
        tree = merged;
        wd.merging_in(main.clone(), false)?;
        wd.state.unresolved = conflicts;
        wd.save()?;
        if !wd.state.unresolved.is_empty() {
            break base;
        }
        // Next round: move HEAD, and publish the version on its new base.
    };
    if base == main
        && out.conflicts.is_empty()
        && let Some(ended) = reached_main(center, wd, Some(&tree), &main, false)?
    {
        out.closed = Some((ended.change, ended.reason));
    }
    report_with(center, wd, out, ReportMode::Sync)
}

/// Ask the center to close `change`, saying why.
fn close_change(center: &Center, change: &str, reason: &str) -> Result<Value> {
    ask(
        center,
        json!({"op": "close", "change": change, "reason": reason}),
    )
}

/// Release `aigit-work.lock`, ask the center to close `change` (ignoring
/// `not_found`), and re-acquire the lock.
fn close_with_pause(center: &Center, wd: &mut WorkDir, change: &str, reason: &str) -> Result<()> {
    wd.pause("cancel")?;
    if let Err(e) = close_change(center, change, reason)
        && e.code != "not_found"
    {
        wd.clear_pause();
        return Err(e);
    }
    wd.resume(center)
}

/// `aigit new`: what is done here from now on is another change.
pub fn new_change(center: &Center, wd: &mut WorkDir, title: Option<&str>) -> Result<Value> {
    let old = wd.state.change.clone();
    if let Some(change) = &old {
        close_with_pause(center, wd, change, "replaced")?;
    }
    if wd.state.change == old {
        wd.forget();
        wd.state.last_landed = None;
    } else if wd.state.change.is_some() {
        return err(
            "busy",
            "等取消确认期间这个目录已经换成了另一个改动，请重新运行 aigit new",
        );
    }
    wd.state.next_title = title.map(clean).filter(|t| !t.is_empty());
    wd.save()?;
    Ok(json!({"closed": old, "title": wd.state.next_title}))
}

/// `aigit close`: close this directory's change, or any change by id. Files stay as they are.
pub fn close(center: &Center, wd: Option<&mut WorkDir>, id: Option<&str>) -> Result<Value> {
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
    let mut wd = wd;
    if let Some(w) = wd.as_deref_mut() {
        w.pause("cancel")?;
    }
    let closed = close_change(center, &target, "closed");
    if let Err(e) = closed {
        if let Some(w) = wd.as_deref_mut() {
            w.clear_pause();
        }
        return Err(e);
    }
    let closed = closed?;
    let resolved_id = closed["id"].as_str().unwrap_or(&target);
    if let Some(w) = wd {
        w.resume(center)?;
        if w.state.change.as_deref() == Some(resolved_id) {
            w.forget();
            w.save()?;
        }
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
    if wd.branch()?.as_deref() == Some(branch_ref(center).as_str()) {
        ensure_intake_synced(center)?;
    }
    wd.settle_follow(center, Who::User)?;
    wd.ensure_worktree()?;
    let main = center.main_info(true)?.main;
    let tree = wd.snapshot(center)?;
    let main_tree = center.git.tree_of(&main)?;
    let (head, branch) = wd.position()?;
    // Guard ignored files before closing or resetting so a blocked abandon leaves state untouched.
    let index = wd.gitdir.join(INDEX).to_string_lossy().into_owned();
    if tree != main_tree && !wd.ignored_in_the_way(&tree, &main_tree, &index)?.is_empty() {
        wd.apply(&tree, &main_tree)?;
    }
    Ok(AbandonPlan {
        main,
        main_tree,
        tree,
        head,
        branch,
    })
}

/// `aigit abandon`: release `aigit-work.lock` and ask the center to close the
/// change FIRST (including any `pre-land(stage:"cancel")` hook); only once
/// allowed, re-acquire the lock, re-verify the worktree, save a backup commit,
/// and reset files, index, and HEAD to main.
pub fn abandon(center: &Center, wd: &mut WorkDir) -> Result<Value> {
    let mut plan = prepare_abandon(center, wd)?;
    // Close BEFORE touching worktree files, index, or HEAD (`pre-land(stage:"cancel")`).
    let change = wd.state.change.clone();
    if let Some(id) = &change {
        close_with_pause(center, wd, id, "abandoned")?;
        if wd.state.change != change && wd.state.change.is_some() {
            return err(
                "busy",
                "等取消确认期间这个目录已经换成了另一个改动，请重新运行 aigit abandon",
            );
        }
        // Re-verify worktree state and snapshot after releasing the lock.
        plan = prepare_abandon(center, wd)?;
    }
    let note = "aigit: 放弃前的备份\n";
    let backup = center
        .git
        .commit_tree(&plan.tree, &[&plan.head], note, &wd.ident(), now())?;
    let kept = format!("refs/aigit/abandoned/{backup}");
    center
        .git
        .update_ref(&kept, &backup, None, None)?
        .require_moved(&kept)?;
    wd.apply(&plan.tree, &plan.main_tree)?;
    wd.reset_head_and_index(center, plan.branch.as_deref(), &plan.head, &plan.main)?;
    wd.forget();
    wd.state.last_landed = None;
    wd.state.catch_up_error.clear();
    wd.state.merging = None;
    wd.state.unresolved.clear();
    wd.save()?;
    Ok(json!({"abandoned": change, "backup": backup, "main": plan.main}))
}
