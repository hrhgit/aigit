//! Work-directory commands: `sync`, `new`, `close`, and `abandon`.
use super::adopt::Adopt;
use super::done::reached_main;
use super::finalize::FinalizeOutcome;
use super::report::{ReportMode, report_with};
use super::reverted::merge_with_reverts;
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
    wd.flush_pending_closes(center)?;
    wd.save_if_dirty()?;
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
        let finalized = wd.finalize(center, &tree, Who::User)?;
        let base = wd.base_against(center, &main)?;
        if finalized == FinalizeOutcome::Done {
            wd.reconcile_detached(center, &base)?;
            wd.flush_pending_closes(center)?;
            wd.save_if_dirty()?;
        }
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
        let (m, fallback_why) = merge_with_reverts(center, wd, &tree, &base, &main)?;
        main = text(&m["main"]);
        if let Some(why) = fallback_why {
            wd.state.catch_up_error.set_sticky(why, main.clone());
            wd.save()?;
            out.keep_catch_up_error = true;
        }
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

/// `aigit new`: what is done here from now on is another change.
pub fn new_change(center: &Center, wd: &mut WorkDir, title: Option<&str>) -> Result<Value> {
    wd.flush_pending_closes(center)?;
    let old = wd.state.change.clone();
    if let Some(change) = &old
        && let Err(e) = close_change(center, change, "replaced")
        && e.code != "not_found"
    {
        return Err(e);
    }
    wd.forget();
    wd.state.last_landed = None;
    wd.state.next_title = title.map(clean).filter(|t| !t.is_empty());
    wd.save()?;
    Ok(json!({"closed": old, "title": wd.state.next_title}))
}

/// `aigit close`: close this directory's change, or any change by id. Files stay as they are.
pub fn close(center: &Center, mut wd: Option<&mut WorkDir>, id: Option<&str>) -> Result<Value> {
    if let Some(w) = wd.as_deref_mut() {
        w.flush_pending_closes(center)?;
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

/// `aigit abandon`: verify worktree state, ask the center to close the change
/// under `aigit-work.lock`, save a backup commit, and reset files, index, and
/// HEAD to main.
pub fn abandon(center: &Center, wd: &mut WorkDir) -> Result<Value> {
    let plan = prepare_abandon(center, wd)?;
    wd.flush_pending_closes(center)?;
    let change = wd.state.change.clone();
    if let Some(id) = &change
        && let Err(e) = close_change(center, id, "abandoned")
        && e.code != "not_found"
    {
        return Err(e);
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
