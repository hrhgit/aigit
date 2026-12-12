//! Post-commit hook for the branch named by `aigit.main` (`docs/core/main-branch.md`).
//!
//! When a commit is made with plain git on `aigit.main` while `refs/aigit/main`
//! has moved ahead of its parent, this replays the commit on top of main (three-way
//! merge, preserving author, committer, timestamps and message), updates the index
//! and working tree while keeping uncommitted edits intact, and atomically moves
//! the branch from the original commit to the new one.
use super::journal;
use super::{enabled, find_aigit, find_orig, skip};
use crate::center::Center;
use crate::mirror::branch::{self, Advance, AdvanceOutcome, Checkout, Who};
use crate::workdir::{
    self, TreeMove, TryOpen, WorkDir,
    apply::IndexMove,
    follow_steps::{FollowSteps, Target},
    recover_files::{Action, MAIN_JOURNAL, WriteStep},
};
use aigit_core::error::{Result, err};
use aigit_core::git::MAIN;
use aigit_core::{Git, git};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::path::Path;

pub(super) const HOOK_NAME: &str = "post-commit";
pub(super) const ORIG_NAME: &str = "post-commit.aigit-orig";
pub(super) const MARKER: &str = "# aigit-main-hook";
const MAX_CHAIN: usize = 32;

pub(super) fn build_script(exe: Option<&str>, orig: Option<&str>) -> String {
    let mut lines = vec![MARKER.to_string(), "rc=0".to_string()];
    if let Some(orig_name) = orig {
        lines.extend(find_orig(orig_name));
        lines.extend([
            "if [ -x \"$orig\" ]; then".to_string(),
            "  \"$orig\" \"$@\"".to_string(),
            "  rc=$?".to_string(),
            "fi".to_string(),
        ]);
    }
    lines.push(format!("[ -n \"${{{}:-}}\" ] && exit \"$rc\"", git::NESTED));
    lines.extend(find_aigit(exe));
    lines.extend([
        "if [ -n \"$aigit\" ]; then".to_string(),
        "  \"$aigit\" main-hook || true".to_string(),
        "fi".to_string(),
        "exit \"$rc\"".to_string(),
    ]);
    lines.join("\n") + "\n"
}

/// A commit as git keeps it, to be made again on another parent.
struct RawCommit {
    tree: String,
    parents: Vec<String>,
    /// `GIT_AUTHOR_*` and `GIT_COMMITTER_*`: name, email and date.
    who: Vec<(String, String)>,
    encoding: Option<String>,
    signed: bool,
    /// Raw commit message bytes (preserved verbatim for non-UTF-8 `encoding`).
    message: Vec<u8>,
}

/// `Name <email> date`, as the three variables git reads it back from.
fn parse_actor(role: &str, value: &str) -> Option<[(String, String); 3]> {
    let (name, email, date) = git::parse_actor(value)?;
    if date.is_empty() {
        return None;
    }
    let var = |part: &str, value: &str| (format!("GIT_{role}_{part}"), value.to_string());
    Some([var("NAME", name), var("EMAIL", email), var("DATE", date)])
}

fn read_commit(git: &Git, sha: &str) -> Result<Option<RawCommit>> {
    let (_, raw_bytes) = git.commit_raw(sha)?;
    let (header_bytes, message) = match raw_bytes.windows(2).position(|w| w == b"\n\n") {
        Some(pos) => (&raw_bytes[..pos], raw_bytes[pos + 2..].to_vec()),
        None => (raw_bytes.as_slice(), vec![]),
    };
    let Ok(header) = std::str::from_utf8(header_bytes) else {
        return Ok(None);
    };
    let (mut author, mut committer) = (None, None);
    let mut raw = RawCommit {
        tree: String::new(),
        parents: vec![],
        who: vec![],
        encoding: None,
        signed: false,
        message,
    };
    for line in header.lines() {
        if let Some(v) = line.strip_prefix("tree ") {
            raw.tree = v.to_string();
        } else if let Some(v) = line.strip_prefix("parent ") {
            raw.parents.push(v.to_string());
        } else if let Some(v) = line.strip_prefix("author ") {
            author = parse_actor("AUTHOR", v);
        } else if let Some(v) = line.strip_prefix("committer ") {
            committer = parse_actor("COMMITTER", v);
        } else if let Some(v) = line.strip_prefix("encoding ") {
            raw.encoding = Some(v.trim().to_string());
        } else if line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 ") {
            raw.signed = true;
        }
    }
    let (Some(author), Some(committer)) = (author, committer) else {
        return Ok(None);
    };
    if raw.tree.is_empty() {
        return Ok(None);
    }
    raw.who = author.into_iter().chain(committer).collect();
    Ok(Some(raw))
}

fn create_commit(git: &Git, tree: &str, parent: &str, raw: &RawCommit) -> Result<String> {
    let encoding = format!(
        "i18n.commitEncoding={}",
        raw.encoding.as_deref().unwrap_or("UTF-8")
    );
    let args = ["-c", encoding.as_str(), "commit-tree", tree, "-p", parent];
    let envs: Vec<(&str, &str)> = raw
        .who
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let out = git.exec_input(&args, &envs, Some(&raw.message))?;
    if out.code != 0 {
        return err(
            "git",
            format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
        );
    }
    Ok(out.stdout.trim_end_matches(['\n', '\r']).to_string())
}

/// Find the base commit (`fork`) on `main` from which a linear chain of
/// single-parent local commits `fork..head` should be replayed onto `main`,
/// or `None` when nothing should be rebased.
fn rebase_fork(
    center: &Center,
    parent: &str,
    head: &str,
    main: &str,
    seen: Option<&str>,
) -> Result<Option<String>> {
    if main == parent || main == head {
        return Ok(None);
    }
    // Main has not moved since the last alignment: leave the commit as is
    // for mirror::align.
    if seen == Some(main) {
        return Ok(None);
    }
    // A concurrent `mirror::intake` may have already merged `head` into `main`
    // before `post-commit` took `branch.lock`: never replay an already-ingested
    // commit on top of its own merge.
    if center.git.is_ancestor(head, main)? {
        return Ok(None);
    }
    let Some(fork) = center.git.merge_base(parent, main)? else {
        return Ok(None);
    };
    if fork == main {
        return Ok(None);
    }
    // `fork` lies strictly before the last aligned commit: an amend or reset
    // past `seen`, not fresh commits sitting behind new landings.
    if let Some(seen) = seen
        && fork != seen
        && center.git.is_ancestor(&fork, seen)?
    {
        return Ok(None);
    }
    Ok(Some(fork))
}

/// Walk linear single-parent commits from `head` back to `fork`, oldest first.
/// Returns `None` if any commit in the chain is a merge commit, signed,
/// unreadable, or the chain exceeds `MAX_CHAIN`.
fn linear_chain(git: &Git, fork: &str, head: &str) -> Result<Option<Vec<(String, RawCommit)>>> {
    let mut chain = vec![];
    let mut cur = head.to_string();
    while cur != fork {
        if chain.len() >= MAX_CHAIN {
            return Ok(None);
        }
        let Some(raw) = read_commit(git, &cur)? else {
            return Ok(None);
        };
        if raw.parents.len() != 1 || raw.signed {
            return Ok(None);
        }
        let parent = raw.parents[0].clone();
        chain.push((parent.clone(), raw));
        cur = parent;
    }
    chain.reverse();
    Ok(Some(chain))
}

fn report_conflict(conflicts: Vec<String>) -> Value {
    let list = conflicts.join("、");
    eprintln!("aigit: 这次提交和主干有冲突，没有接到主干后面：{list}");
    eprintln!("请运行 git merge aigit/main 解决冲突后提交。");
    json!({"action": "conflict", "paths": conflicts})
}

fn replay_chain(
    center: &Center,
    wd: &WorkDir,
    chain: &[(String, RawCommit)],
    to: &Target,
) -> Result<std::result::Result<String, Vec<String>>> {
    let mut onto = to.commit.clone();
    let mut onto_tree = center.git.tree_of(&to.commit)?;
    for (idx, (parent, raw)) in chain.iter().enumerate() {
        let next_tree = if idx == 0 {
            let m = to.merge(center, wd, &raw.tree, parent)?;
            let parent_tree = center.git.tree_of(parent)?;
            let eff_base = m["base_tree"].as_str().unwrap_or(&parent_tree);
            let scoped_base = workdir::resolution::scoped_effective_base(
                center,
                &parent_tree,
                &raw.tree,
                eff_base,
            )?;
            if scoped_base == eff_base {
                let conflicts = workdir::strings(&m["conflicts"]);
                if !conflicts.is_empty() {
                    return Ok(Err(conflicts));
                }
                m["tree"].as_str().unwrap_or(&onto_tree).to_string()
            } else {
                let merged = center.merge_trees(&scoped_base, &raw.tree, &onto_tree)?;
                if !merged.clean() {
                    return Ok(Err(merged.conflicts));
                }
                merged.tree
            }
        } else {
            let merged = center.merge_trees(parent, &raw.tree, &onto_tree)?;
            if !merged.clean() {
                return Ok(Err(merged.conflicts));
            }
            merged.tree
        };
        onto = create_commit(&wd.git, &next_tree, &onto, raw)?;
        onto_tree = next_tree;
    }
    Ok(Ok(onto))
}

/// Paths with staged index modifications that conflict with `from -> to`
/// (i.e. `index[p] != from[p]`, `index[p] != to[p]`, and `from[p] != to[p]`),
/// matching `git read-tree -m -u`'s refusal on staged edits (W24).
fn staged_conflicts(center: &Center, wd: &WorkDir, from: &str, to: &str) -> Result<Vec<String>> {
    let from_tree = center.git.tree_of(from)?;
    let to_tree = center.git.tree_of(to)?;
    let incoming = center.git.changed_paths(&from_tree, &to_tree)?;
    if incoming.is_empty() {
        return Ok(Vec::new());
    }
    let diff_from = wd
        .git
        .run(&["diff-index", "--cached", "--name-only", "-z", from])?;
    let staged_from: std::collections::BTreeSet<&str> =
        diff_from.split('\0').filter(|p| !p.is_empty()).collect();
    if staged_from.is_empty() {
        return Ok(Vec::new());
    }
    let diff_to = wd
        .git
        .run(&["diff-index", "--cached", "--name-only", "-z", to])?;
    let staged_to: std::collections::BTreeSet<&str> =
        diff_to.split('\0').filter(|p| !p.is_empty()).collect();
    Ok(incoming
        .into_iter()
        .filter(|p| staged_from.contains(p.as_str()) && staged_to.contains(p.as_str()))
        .collect())
}

fn advance_worktree_step(
    center: &Center,
    wd: &mut WorkDir,
    wanted_branch: &str,
    head: &str,
    onto: &str,
    main: &str,
) -> Result<Value> {
    let checkout = Checkout::Worktree {
        wd,
        record_dirty_note: false,
    };
    match branch::advance(
        center,
        Advance {
            branch: wanted_branch,
            from: head,
            to: onto,
            checkout: Some(checkout),
            who: Who::User,
            message: "aigit: main-hook",
            sync_seen: false,
            lock_held: true,
        },
    )? {
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => {
            Ok(json!({"action": "rebased", "from": head, "to": onto, "main": main}))
        }
        AdvanceOutcome::Blocked { why, .. } => {
            eprintln!("aigit: {why}");
            Ok(json!({"action": "blocked", "detail": why}))
        }
        AdvanceOutcome::Moved { .. } => {
            let name = &center.main_branch;
            eprintln!("aigit: 分支 {name} 在中途被别的程序移动了，这次提交没有接到主干后面。");
            Ok(skip("branch_moved"))
        }
        AdvanceOutcome::Busy { detail } => {
            let name = &center.main_branch;
            err("git", format!("移动分支 {name} 失败：{detail}"))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replay_step_files(
    center: &Center,
    wd: &mut WorkDir,
    wanted_branch: &str,
    cur_head: &str,
    onto: &str,
    cur_disk: &str,
    disk_to: &str,
) -> Result<Option<Value>> {
    let step = WriteStep {
        git_dir: Some(wd.git_dir_rel(center)),
        branch: Some(wanted_branch.to_string()),
        from: cur_head.to_string(),
        to: onto.to_string(),
        files: TreeMove {
            from: cur_disk.to_string(),
            to: disk_to.to_string(),
        },
        action: Action::Replay,
        index: None,
    };
    let journal_path = center.dir.join(MAIN_JOURNAL);
    step.save(&journal_path)?;
    if let Err(e) = wd.apply(cur_disk, disk_to) {
        WriteStep::clear(&journal_path)?;
        if e.code == "changed" {
            eprintln!("aigit: {}", e.message);
            return Ok(Some(json!({"action": "blocked", "detail": e.message})));
        }
        return Err(e);
    }
    if cur_disk != disk_to {
        aigit_core::platform::failpoint("merge_files");
    }
    let adv = branch::advance(
        center,
        Advance {
            branch: wanted_branch,
            from: cur_head,
            to: onto,
            checkout: Some(Checkout::IndexOnly {
                wd,
                mode: IndexMove::Follow,
                journal: Some(&journal_path),
            }),
            who: Who::User,
            message: "aigit: main-hook",
            sync_seen: false,
            lock_held: true,
        },
    )?;
    match adv {
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => {
            WriteStep::clear(&journal_path)?;
            Ok(None)
        }
        AdvanceOutcome::Blocked { why, .. } => {
            WriteStep::rollback_at(center, wd, &journal_path)?;
            eprintln!("aigit: {why}");
            Ok(Some(json!({"action": "blocked", "detail": why})))
        }
        AdvanceOutcome::Moved { .. } => {
            WriteStep::rollback_at(center, wd, &journal_path)?;
            let name = &center.main_branch;
            eprintln!("aigit: 分支 {name} 在中途被别的程序移动了，这次提交没有接到主干后面。");
            Ok(Some(skip("branch_moved")))
        }
        AdvanceOutcome::Busy { detail } => {
            let name = &center.main_branch;
            err("git", format!("移动分支 {name} 失败：{detail}"))
        }
    }
}

fn replay(
    center: &Center,
    wd: &mut WorkDir,
    wanted_branch: &str,
    head: &str,
    fork: &str,
    main: &str,
) -> Result<Value> {
    let Some(mut chain) = linear_chain(&center.git, fork, head)? else {
        return Ok(skip("unreplayable_chain"));
    };
    let steps = FollowSteps::for_dir(center, wd, fork, main)?;
    if steps.missed().is_none() {
        let mut outcome = Ok(skip("up_to_date"));
        steps.walk(fork, |_from, to| {
            let onto = match replay_chain(center, wd, &chain, to)? {
                Ok(onto) => onto,
                Err(conflicts) => {
                    outcome = Ok(report_conflict(conflicts));
                    return Ok(ControlFlow::Break(()));
                }
            };
            outcome = advance_worktree_step(center, wd, wanted_branch, head, &onto, main);
            Ok(ControlFlow::Continue(()))
        })?;
        return outcome;
    }
    let mut cur_head = head.to_string();
    let mut cur_disk = wd.snapshot(center)?;
    let mut stopped: Option<Value> = None;
    steps.walk(fork, |from, to| {
        let onto = match replay_chain(center, wd, &chain, to)? {
            Ok(onto) => onto,
            Err(conflicts) => {
                stopped = Some(report_conflict(conflicts));
                return Ok(ControlFlow::Break(()));
            }
        };
        let staged = staged_conflicts(center, wd, &cur_head, &onto)?;
        if !staged.is_empty() {
            let list = staged.join("、");
            let why = format!("暂存区里有改动挡着，没有把提交接到主干后面：{list}");
            eprintln!("aigit: {why}");
            stopped = Some(json!({"action": "blocked", "detail": why}));
            return Ok(ControlFlow::Break(()));
        }
        let merged = to.merge(center, wd, &cur_disk, from)?;
        let conflicts = workdir::strings(&merged["conflicts"]);
        if !conflicts.is_empty() {
            stopped = Some(report_conflict(conflicts));
            return Ok(ControlFlow::Break(()));
        }
        let disk_to = merged["tree"].as_str().unwrap_or(&cur_disk).to_string();
        if let Some(early) = replay_step_files(
            center,
            wd,
            wanted_branch,
            &cur_head,
            &onto,
            &cur_disk,
            &disk_to,
        )? {
            stopped = Some(early);
            return Ok(ControlFlow::Break(()));
        }
        cur_head = onto;
        cur_disk = disk_to;
        wd.clear_position();
        let Some(next_chain) = linear_chain(&center.git, &to.commit, &cur_head)? else {
            stopped = Some(skip("unreplayable_chain"));
            return Ok(ControlFlow::Break(()));
        };
        chain = next_chain;
        Ok(ControlFlow::Continue(()))
    })?;
    Ok(stopped.unwrap_or_else(
        || json!({"action": "rebased", "from": head, "to": cur_head, "main": main}),
    ))
}

fn try_run(dir: &Path) -> Result<Value> {
    let center = Center::discover(dir)?;
    workdir::close_gone(&center);
    let res = replay_if_needed(&center, dir)?;
    workdir::close_gone(&center);
    Ok(res)
}

fn replay_if_needed(center: &Center, dir: &Path) -> Result<Value> {
    let (root, gitdir) = WorkDir::find(center, dir)?;
    if !matches!(
        workdir::worktree::locate_at(&center.git, &root, &gitdir),
        workdir::worktree::Location::Live { .. }
    ) {
        return Ok(skip("worktree_missing"));
    }
    let git = center.git.for_worktree(&root, &gitdir);
    if !enabled(&git) {
        return Ok(skip("disabled"));
    }
    if git.config_bool("commit.gpgsign", false) {
        return Ok(skip("gpgsign"));
    }
    if let Some(what) = workdir::git_busy(&gitdir) {
        return Ok(skip(what));
    }
    let wanted_branch = branch::branch_ref(center);
    if let Ok((_, on)) = git.head_position(&gitdir)
        && on.as_deref() != Some(wanted_branch.as_str())
    {
        return Ok(skip("other_branch"));
    }
    // Global lock order: `aigit-work.lock` FIRST, then `branch.lock`.
    // Foreground `aigit hold` only blocks automatic main catch-up, not post-commit (M-05).
    let TryOpen::Free(mut wd) = WorkDir::try_open_at(center, root, gitdir)? else {
        return Ok(skip("workdir_busy"));
    };
    let Some(branch_turn) = branch::branch_lock(center, false)? else {
        return Ok(skip("locked"));
    };
    journal::recover(center, Some(&mut wd))?;
    if wd.midway(true).is_some() {
        return Ok(skip("busy"));
    }
    if wd.branch()?.as_deref() != Some(wanted_branch.as_str()) {
        return Ok(skip("other_branch"));
    }
    let head = wd.head()?;
    let branch_tip = match center.git.ref_commit(&wanted_branch) {
        Ok(Some(tip)) => tip,
        Ok(None) => return Ok(skip("no_branch")),
        Err(e) if e.code == "bad_ref" => return Ok(skip("bad_ref")),
        Err(e) => return Err(e),
    };
    if branch_tip != head {
        return Ok(skip("moved"));
    }
    let seen = center.cli.get(&branch::seen_key(center))?;
    let Some(main) = center.git.ref_commit(MAIN)? else {
        return Ok(skip("no_main"));
    };
    let info = center.git.commit_info(&head)?;
    if info.parents.len() != 1 {
        return Ok(skip("not_single_parent"));
    }
    let parent = &info.parents[0];
    let Some(fork) = rebase_fork(center, parent, &head, &main, seen.as_deref())? else {
        return Ok(skip("up_to_date"));
    };
    let out = replay(center, &mut wd, &wanted_branch, &head, &fork, &main)?;
    drop(branch_turn);
    if out["action"] == "rebased" {
        let _ = workdir::reached_main(center, &mut wd, None, &main, true);
    }
    Ok(out)
}

/// Entry point for `aigit main-hook`. Never fails loudly: the git commit is
/// already done, so any unexpected error is reported as a single line on stderr.
pub(super) fn run(dir: &Path) -> Value {
    match try_run(dir) {
        Ok(val) => val,
        Err(e) if matches!(e.code, "not_a_repo" | "not_initialized" | "not_a_workdir") => {
            skip(e.code)
        }
        Err(e) => {
            eprintln!(
                "aigit: 主检出钩子（post-commit）没有把提交接到主干后面：{}",
                e.message
            );
            json!({"action": "error", "error": e.message})
        }
    }
}
