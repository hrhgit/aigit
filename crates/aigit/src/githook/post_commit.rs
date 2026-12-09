//! Post-commit hook for the branch named by `aigit.main` (`docs/core/main-branch.md`).
//!
//! When a commit is made with plain git on `aigit.main` while `refs/aigit/main`
//! has moved ahead of its parent, this replays the commit on top of main (three-way
//! merge, preserving author, committer, timestamps and message), updates the index
//! and working tree while keeping uncommitted edits intact, and atomically moves
//! the branch from the original commit to the new one.
use super::journal::{self, PendingMove};
use super::{enabled, find_aigit, find_orig};
use crate::mirror::branch;
use crate::workdir::{self, TryOpen, WorkDir};
use aigit_core::error::{Result, err};
use aigit_core::store::{MAIN, Store, failpoint, test_pause};
use aigit_core::{Git, git};
use serde_json::{Value, json};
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
    store: &Store,
    parent: &str,
    head: &str,
    main: &str,
    seen: Option<&str>,
) -> Result<Option<String>> {
    if main == parent || main == head {
        return Ok(None);
    }
    // Main has not moved since the last alignment: the user amended or reset
    // the branch themselves, so leave it for mirror::align's rewrite path.
    if seen == Some(main) {
        return Ok(None);
    }
    let Some(fork) = store.git.merge_base(parent, main)? else {
        return Ok(None);
    };
    if fork == main {
        return Ok(None);
    }
    // `fork` lies strictly before the last aligned commit: an amend or reset
    // past `seen`, not fresh commits sitting behind new landings.
    if let Some(seen) = seen
        && fork != seen
        && store.git.is_ancestor(&fork, seen)?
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

fn apply_rebased_tree(
    store: &Store,
    wd: &WorkDir,
    pending: &PendingMove,
    head_tree: &str,
    onto_tree: &str,
    main: &str,
) -> Result<Value> {
    let updated_tree = head_tree != onto_tree;
    let read_tree =
        |from: &str, to: &str| wd.git.exec(&["read-tree", "-m", "-u", from, to], &[], None);
    if updated_tree {
        let out = read_tree(head_tree, onto_tree)?;
        if out.code != 0 {
            eprintln!(
                "aigit: 有未提交的修改挡着要更新的文件，这次提交暂不接到主干后面，将在下次 aigit 命令时并入主干。"
            );
            return Ok(json!({"action": "blocked", "detail": out.stderr.trim()}));
        }
        if let Err(e) = journal::save(store, pending) {
            let _ = read_tree(onto_tree, head_tree);
            return Err(e);
        }
    }
    test_pause("main_hook_move");
    failpoint("main_hook_before_ref");
    let moved = wd.git.update_ref_msg(
        &pending.branch,
        &pending.to,
        Some(&pending.from),
        Some("aigit: main-hook"),
    );
    match moved {
        Ok(true) => {}
        Ok(false) => {
            let name = &store.main_branch;
            if updated_tree {
                journal::clear(store);
                let back = read_tree(onto_tree, head_tree)?;
                if back.code != 0 {
                    return err("git", format!("撤回工作区更新失败：{}", back.stderr.trim()));
                }
            }
            eprintln!("aigit: 分支 {name} 在中途被别的程序移动了，这次提交没有接到主干后面。");
            return Ok(json!({"action": "skip", "reason": "branch_moved"}));
        }
        Err(e) => {
            let name = &store.main_branch;
            let detail = e.data["detail"].as_str().unwrap_or(e.message.as_str());
            return err("git", format!("移动分支 {name} 失败：{detail}"));
        }
    }
    if updated_tree {
        journal::clear(store);
    }
    Ok(json!({"action": "rebased", "from": pending.from, "to": pending.to, "main": main}))
}

fn replay(
    store: &Store,
    wd: &WorkDir,
    wanted_branch: &str,
    head: &str,
    fork: &str,
    main: &str,
) -> Result<Value> {
    let Some(chain) = linear_chain(&store.git, fork, head)? else {
        return Ok(json!({"action": "skip", "reason": "unreplayable_chain"}));
    };
    let mut onto = main.to_string();
    let mut onto_tree = store.git.tree_of(main)?;
    for (parent, raw) in &chain {
        let parent_tree = store.git.tree_of(parent)?;
        let merged = store.merge3(&parent_tree, &raw.tree, &onto_tree)?;
        if !merged.clean() {
            let list = merged.conflicts.join("、");
            eprintln!("aigit: 这次提交和主干有冲突，没有接到主干后面：{list}");
            eprintln!("请运行 git merge aigit/main 解决冲突后提交。");
            return Ok(json!({"action": "conflict", "paths": merged.conflicts}));
        }
        onto = create_commit(&wd.git, &merged.tree, &onto, raw)?;
        onto_tree = merged.tree;
    }
    let head_tree = store.git.tree_of(head)?;
    if head_tree != onto_tree {
        let real_index = wd.gitdir.join("index").to_string_lossy().into_owned();
        let ignored = wd.ignored_in_the_way(&head_tree, &onto_tree, &real_index)?;
        if !ignored.is_empty() {
            let list = ignored.join("、");
            eprintln!(
                "aigit: 有被 git 忽略的文件挡着主干的新文件（{list}），这次提交暂不接到主干后面。"
            );
            return Ok(json!({"action": "blocked", "ignored": ignored}));
        }
    }
    let pending = PendingMove {
        branch: wanted_branch.to_string(),
        from: head.to_string(),
        to: onto,
    };
    apply_rebased_tree(store, wd, &pending, &head_tree, &onto_tree, main)
}

fn try_run(dir: &Path) -> Result<Value> {
    let store = Store::discover(dir)?;
    let (root, gitdir) = WorkDir::find(&store, dir)?;
    let git = store.git.at(&root);
    if !enabled(&git) {
        return Ok(json!({"action": "skip", "reason": "disabled"}));
    }
    if git.config_bool("commit.gpgsign", false) {
        return Ok(json!({"action": "skip", "reason": "gpgsign"}));
    }
    if let Some(what) = workdir::git_busy(&gitdir) {
        return Ok(json!({"action": "skip", "reason": what}));
    }
    let wanted_branch = branch::branch_ref(&store);
    if let Some((_, on)) = git.head_in(&gitdir)
        && on.as_deref() != Some(wanted_branch.as_str())
    {
        return Ok(json!({"action": "skip", "reason": "other_branch"}));
    }
    // Global lock order: `aigit-work.lock` FIRST, then `branch.lock`.
    let TryOpen::Free(wd) = WorkDir::open_if_free_at(&store, root, gitdir)? else {
        return Ok(json!({"action": "skip", "reason": "workdir_busy"}));
    };
    let Some(_branch_turn) = branch::branch_lock(&store, false)? else {
        return Ok(json!({"action": "skip", "reason": "locked"}));
    };
    journal::recover(&store)?;
    if wd.midway().is_some() || workdir::git_busy(&wd.gitdir).is_some() {
        return Ok(json!({"action": "skip", "reason": "busy"}));
    }
    if wd.branch()?.as_deref() != Some(wanted_branch.as_str()) {
        return Ok(json!({"action": "skip", "reason": "other_branch"}));
    }
    let head = wd.head()?;
    let branch_tip = match store.git.ref_commit(&wanted_branch) {
        Ok(Some(tip)) => tip,
        Ok(None) => return Ok(json!({"action": "skip", "reason": "no_branch"})),
        Err(e) if e.code == "bad_ref" => return Ok(json!({"action": "skip", "reason": "bad_ref"})),
        Err(e) => return Err(e),
    };
    if branch_tip != head {
        return Ok(json!({"action": "skip", "reason": "moved"}));
    }
    let seen = store.meta(&branch::seen_key(&store))?;
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(json!({"action": "skip", "reason": "no_main"}));
    };
    let info = store.git.commit_info(&head)?;
    if info.parents.len() != 1 {
        return Ok(json!({"action": "skip", "reason": "not_single_parent"}));
    }
    let parent = &info.parents[0];
    let Some(fork) = rebase_fork(&store, parent, &head, &main, seen.as_deref())? else {
        return Ok(json!({"action": "skip", "reason": "up_to_date"}));
    };
    replay(&store, &wd, &wanted_branch, &head, &fork, &main)
}

/// Entry point for `aigit main-hook`. Never fails loudly: the git commit is
/// already done, so any unexpected error is reported as a single line on stderr.
pub(super) fn run(dir: &Path) -> Value {
    match try_run(dir) {
        Ok(val) => val,
        Err(e) if matches!(e.code, "not_a_repo" | "not_initialized" | "not_a_workdir") => {
            json!({"action": "skip", "reason": e.code})
        }
        Err(e) => {
            eprintln!("aigit: 提交后钩子没有把提交接到主干后面：{}", e.message);
            json!({"action": "error", "error": e.message})
        }
    }
}
