//! Post-commit hook for the branch named by `aigit.main` (`docs/core/main-branch.md`).
//!
//! When a commit is made with plain git on `aigit.main` while `refs/aigit/main`
//! has moved ahead of its parent, this replays the commit on top of main (three-way
//! merge, preserving author, committer, timestamps and message), updates the index
//! and working tree while keeping uncommitted edits intact, and atomically moves
//! the branch from the original commit to the new one.
use crate::workdir::WorkDir;
use crate::{backhook, mirror};
use aigit_core::error::{Result, err};
use aigit_core::store::{MAIN, Store, test_pause};
use aigit_core::{Git, git, platform};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const HOOK_NAME: &str = "post-commit";
const ORIG_NAME: &str = "post-commit.aigit-orig";
const MARKER: &str = "# aigit-main-hook";

/// Outcome of installing the shared git `post-commit` hook during `aigit init`.
pub struct Install {
    pub state: &'static str,
    pub hooks_path: Option<String>,
    pub orig: Option<String>,
    pub note: Option<String>,
    /// The `reference-transaction` hook beside it (`backhook.rs`).
    pub moved: Option<&'static str>,
}

impl Install {
    pub fn to_json(&self) -> Value {
        let mut val = json!({"state": self.state});
        if let Some(path) = &self.hooks_path {
            val["hooks_path"] = json!(path);
        }
        if let Some(orig) = &self.orig {
            val["orig"] = json!(orig);
        }
        if let Some(note) = &self.note {
            val["why"] = json!(note);
        }
        if let Some(moved) = self.moved {
            val["moved"] = json!(moved);
        }
        val
    }
}

fn hooks_path(store: &Store, dir: &Path) -> Result<Option<String>> {
    store.git.at(dir).config("core.hooksPath")
}

/// Report for `aigit status` when `core.hooksPath` prevents installing our hook.
pub fn status(store: &Store, dir: &Path) -> Result<Option<Value>> {
    let Some(path) = hooks_path(store, dir)? else {
        return Ok(None);
    };
    let branch = &store.main_branch;
    let why = format!(
        "仓库设置了 core.hooksPath（{path}），钩子目录在别处，aigit 不改动那里的文件；在 {branch} 分支上的 git 提交会在下一条 aigit 命令时对齐"
    );
    Ok(Some(json!({
        "state": "skipped",
        "hooks_path": path,
        "why": why,
    })))
}

fn has_marker(bytes: &[u8], marker: &str) -> bool {
    bytes
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

fn pick_backup_name(hooks_dir: &Path, orig_name: &str) -> String {
    if fs::symlink_metadata(hooks_dir.join(orig_name)).is_err() {
        return orig_name.to_string();
    }
    for n in 1u64.. {
        let candidate = format!("{orig_name}.{n}");
        if fs::symlink_metadata(hooks_dir.join(&candidate)).is_err() {
            return candidate;
        }
    }
    unreachable!("infinite counter")
}

pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Lines that set `$aigit` to the aigit program to run, or to nothing.
pub(crate) fn find_aigit(exe: Option<&str>) -> Vec<String> {
    let mut lines = vec![
        "aigit=\"\"".to_string(),
        "if [ -n \"${AIGIT_EXE:-}\" ] && [ -x \"$AIGIT_EXE\" ]; then".to_string(),
        "  aigit=\"$AIGIT_EXE\"".to_string(),
    ];
    if let Some(exe) = exe {
        let quoted = sh_quote(exe);
        lines.push(format!("elif [ -x {quoted} ]; then"));
        lines.push(format!("  aigit={quoted}"));
    }
    lines.extend([
        "elif command -v aigit >/dev/null 2>&1; then".to_string(),
        "  aigit=\"aigit\"".to_string(),
        "fi".to_string(),
    ]);
    lines
}

/// Lines that set `$orig` to the hook that was there before ours.
pub(crate) fn find_orig(orig_name: &str) -> Vec<String> {
    vec![
        "case \"$0\" in".to_string(),
        "  */*) hook_dir=\"${0%/*}\" ;;".to_string(),
        "  *) hook_dir=\".\" ;;".to_string(),
        "esac".to_string(),
        format!("orig=\"$hook_dir/\"{}", sh_quote(orig_name)),
    ]
}

fn build_script(exe: Option<&str>, orig: Option<&str>) -> String {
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

/// Install the shared `post-commit` hook in `<git-common-dir>/hooks`, and
/// the `reference-transaction` hook beside it (`backhook.rs`).
///
/// Skips repositories with `core.hooksPath` configured. Preserves an existing
/// non-aigit hook by renaming it alongside ours and calling it first. Safe
/// to call repeatedly: an already-installed hook is left alone.
pub fn install(store: &Store, dir: &Path) -> Result<Install> {
    if let Some(path) = hooks_path(store, dir)? {
        let branch = &store.main_branch;
        let note = format!(
            "未安装 post-commit 钩子：仓库设置了 core.hooksPath（{path}），钩子目录在别处，aigit 不改动那里的文件；在 {branch} 分支上的 git 提交会在下一条 aigit 命令时对齐。"
        );
        return Ok(Install {
            state: "skipped",
            hooks_path: Some(path),
            orig: None,
            note: Some(note),
            moved: None,
        });
    }
    let _turn = mirror::branch_lock(store, true)?;
    let (state, orig) = install_one(store, HOOK_NAME, ORIG_NAME, MARKER, build_script)?;
    let (moved, _) = install_one(
        store,
        backhook::HOOK_NAME,
        backhook::ORIG_NAME,
        backhook::MARKER,
        backhook::build_script,
    )?;
    Ok(Install {
        state,
        hooks_path: None,
        orig,
        note: None,
        moved: Some(moved),
    })
}

type Build = fn(Option<&str>, Option<&str>) -> String;

/// Install one hook: returns the state and where one that was there went.
fn install_one(
    store: &Store,
    name: &str,
    orig_name: &str,
    marker: &str,
    build: Build,
) -> Result<(&'static str, Option<String>)> {
    let hooks_dir = store.git.common.join("hooks");
    let hook_path = hooks_dir.join(name);
    let orig = match fs::symlink_metadata(&hook_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            if meta.is_dir() {
                return err(
                    "hook",
                    format!("{} 是一个目录，没法安装 {name} 钩子", hook_path.display()),
                );
            }
            if let Ok(bytes) = fs::read(&hook_path)
                && has_marker(&bytes, marker)
            {
                return Ok(("existing", None));
            }
            Some(pick_backup_name(&hooks_dir, orig_name))
        }
    };
    fs::create_dir_all(&hooks_dir)?;
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| platform::shell_path(&path));
    let body = build(exe.as_deref(), orig.as_deref());
    let tmp = hooks_dir.join(format!("{name}.aigit-tmp.{}", std::process::id()));
    platform::write_shell_script(&tmp, &body)?;
    if let Some(orig_name) = &orig {
        let orig_path = hooks_dir.join(orig_name);
        if let Err(e) = fs::rename(&hook_path, &orig_path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = fs::rename(&tmp, &hook_path) {
            let _ = fs::rename(&orig_path, &hook_path);
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
    } else if let Err(e) = fs::rename(&tmp, &hook_path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(("installed", orig))
}

pub(crate) fn enabled(git: &Git) -> bool {
    let set = git.config("aigit.mainHook").ok().flatten();
    let set = set.unwrap_or_default().to_ascii_lowercase();
    !matches!(set.as_str(), "false" | "no" | "off" | "0")
}

fn gpgsign_enabled(git: &Git) -> bool {
    let set = git.config("commit.gpgsign").ok().flatten();
    let set = set.unwrap_or_default().to_ascii_lowercase();
    matches!(set.as_str(), "true" | "yes" | "on" | "1")
}

fn git_busy(gitdir: &Path) -> Option<&'static str> {
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
        ("sequencer", "sequencer"),
    ]
    .into_iter()
    .find(|(file, _)| gitdir.join(file).exists())
    .map(|(_, what)| what)
}

struct Actor {
    name: String,
    email: String,
    date: String,
}

struct RawCommit {
    author: Actor,
    committer: Actor,
    encoding: Option<String>,
    signed: bool,
    message: String,
}

fn parse_actor(value: &str) -> Option<Actor> {
    let lt = value.find(" <")?;
    let gt = value.rfind('>')?;
    if gt < lt + 2 {
        return None;
    }
    let date = value[gt + 1..].trim();
    if date.is_empty() {
        return None;
    }
    Some(Actor {
        name: value[..lt].to_string(),
        email: value[lt + 2..gt].to_string(),
        date: date.to_string(),
    })
}

fn read_commit(git: &Git, sha: &str) -> Result<Option<RawCommit>> {
    let out = git.exec(&["cat-file", "commit", sha], &[], None)?;
    if out.code != 0 {
        return err("git", format!("读取提交 {sha} 失败：{}", out.stderr.trim()));
    }
    if !out.text {
        return Ok(None);
    }
    let (header, message) = out
        .stdout
        .split_once("\n\n")
        .unwrap_or((out.stdout.as_str(), ""));
    let mut author = None;
    let mut committer = None;
    let mut encoding = None;
    let mut signed = false;
    for line in header.lines() {
        if let Some(v) = line.strip_prefix("author ") {
            author = parse_actor(v);
        } else if let Some(v) = line.strip_prefix("committer ") {
            committer = parse_actor(v);
        } else if let Some(v) = line.strip_prefix("encoding ") {
            encoding = Some(v.trim().to_string());
        } else if line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 ") {
            signed = true;
        }
    }
    let (Some(author), Some(committer)) = (author, committer) else {
        return Ok(None);
    };
    Ok(Some(RawCommit {
        author,
        committer,
        encoding,
        signed,
        message: message.to_string(),
    }))
}

fn create_commit(git: &Git, tree: &str, parent: &str, raw: &RawCommit) -> Result<String> {
    let mut args = vec![];
    let enc_arg;
    if let Some(enc) = &raw.encoding {
        enc_arg = format!("i18n.commitEncoding={enc}");
        args.push("-c");
        args.push(enc_arg.as_str());
    }
    args.extend(["commit-tree", tree, "-p", parent]);
    let envs = [
        ("GIT_AUTHOR_NAME", raw.author.name.as_str()),
        ("GIT_AUTHOR_EMAIL", raw.author.email.as_str()),
        ("GIT_AUTHOR_DATE", raw.author.date.as_str()),
        ("GIT_COMMITTER_NAME", raw.committer.name.as_str()),
        ("GIT_COMMITTER_EMAIL", raw.committer.email.as_str()),
        ("GIT_COMMITTER_DATE", raw.committer.date.as_str()),
    ];
    git.run_env(&args, &envs, Some(&raw.message))
}

/// Whether `main` has moved strictly ahead of `parent` since the branch and
/// main were last level (`seen`), so this single-parent commit should be
/// replayed onto `main`.
fn should_rebase(
    store: &Store,
    parent: &str,
    head: &str,
    main: &str,
    seen: Option<&str>,
) -> Result<bool> {
    if main == parent || main == head {
        return Ok(false);
    }
    // Main has not moved since the last alignment: the user amended or reset
    // the branch themselves, so leave it for mirror::align's rewrite path.
    if seen == Some(main) {
        return Ok(false);
    }
    if !store.git.is_ancestor(parent, main)? {
        return Ok(false);
    }
    // `parent` lies strictly before the last aligned commit: an amend or reset
    // past `seen`, not a fresh commit sitting behind new landings.
    if let Some(seen) = seen
        && parent != seen
        && store.git.is_ancestor(parent, seen)?
    {
        return Ok(false);
    }
    Ok(true)
}

fn replay(
    store: &Store,
    wd: &WorkDir,
    wanted_branch: &str,
    head: &str,
    parent: &str,
    main: &str,
) -> Result<Value> {
    let Some(raw) = read_commit(&wd.git, head)? else {
        return Ok(json!({"action": "skip", "reason": "unreadable_commit"}));
    };
    if raw.signed {
        return Ok(json!({"action": "skip", "reason": "signed"}));
    }
    let parent_tree = store.git.tree_of(parent)?;
    let head_tree = store.git.tree_of(head)?;
    let main_tree = store.git.tree_of(main)?;
    let merged = store.merge3(&parent_tree, &head_tree, &main_tree)?;
    if !merged.clean() {
        let list = merged.conflicts.join("、");
        eprintln!("aigit: 这次提交和主干有冲突，没有接到主干后面：{list}");
        eprintln!("请运行 git merge aigit/main 解决冲突后提交。");
        return Ok(json!({"action": "conflict", "paths": merged.conflicts}));
    }
    let updated_tree = head_tree != merged.tree;
    if updated_tree {
        let real_index = wd.gitdir.join("index").to_string_lossy().into_owned();
        let ignored = wd.ignored_in_the_way(&head_tree, &merged.tree, &real_index)?;
        if !ignored.is_empty() {
            eprintln!(
                "aigit: 有被 git 忽略的文件挡着主干的新文件（{}），这次提交暂不接到主干后面。",
                ignored.join("、")
            );
            return Ok(json!({"action": "blocked", "ignored": ignored}));
        }
    }
    let new_commit = create_commit(&wd.git, &merged.tree, main, &raw)?;
    if updated_tree {
        let out = wd.git.exec(
            &["read-tree", "-m", "-u", &head_tree, &merged.tree],
            &[],
            None,
        )?;
        if out.code != 0 {
            eprintln!(
                "aigit: 有未提交的修改挡着要更新的文件，这次提交暂不接到主干后面，将在下次 aigit 命令时并入主干。"
            );
            return Ok(json!({"action": "blocked", "detail": out.stderr.trim()}));
        }
    }
    test_pause("main_hook_move");
    let moved = wd.git.exec(
        &[
            "update-ref",
            "--no-deref",
            "-m",
            "aigit: main-hook",
            wanted_branch,
            &new_commit,
            head,
        ],
        &[],
        None,
    )?;
    if moved.code != 0 {
        if updated_tree {
            let _ = wd.git.exec(
                &["read-tree", "-m", "-u", &merged.tree, &head_tree],
                &[],
                None,
            );
        }
        if store.git.ref_commit(wanted_branch)?.as_deref() != Some(head) {
            eprintln!(
                "aigit: 分支 {} 在中途被别的程序移动了，这次提交没有接到主干后面。",
                store.main_branch
            );
            return Ok(json!({"action": "skip", "reason": "branch_moved"}));
        }
        return err(
            "git",
            format!(
                "移动分支 {} 失败：{}",
                store.main_branch,
                moved.stderr.trim()
            ),
        );
    }
    Ok(json!({
        "action": "rebased",
        "from": head,
        "to": new_commit,
        "main": main,
    }))
}

fn try_run(dir: &Path) -> Result<Value> {
    let store = Store::discover(dir)?;
    let (root, gitdir) = WorkDir::find(&store, dir)?;
    let git = store.git.at(&root);
    if !enabled(&git) {
        return Ok(json!({"action": "skip", "reason": "disabled"}));
    }
    if gpgsign_enabled(&git) {
        return Ok(json!({"action": "skip", "reason": "gpgsign"}));
    }
    if let Some(what) = git_busy(&gitdir) {
        return Ok(json!({"action": "skip", "reason": what}));
    }
    let wanted_branch = format!("refs/heads/{}", store.main_branch);
    if let Some((_, on)) = git.head_in(&gitdir)
        && on.as_deref() != Some(wanted_branch.as_str())
    {
        return Ok(json!({"action": "skip", "reason": "other_branch"}));
    }
    let Some(_branch_turn) = mirror::branch_lock(&store, false)? else {
        return Ok(json!({"action": "skip", "reason": "locked"}));
    };
    let Some(wd) = WorkDir::open_if_free(&store, &root)? else {
        return Ok(json!({"action": "skip", "reason": "workdir_busy"}));
    };
    if wd.midway().is_some() || git_busy(&wd.gitdir).is_some() {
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
    let seen = store.meta(&mirror::seen_key(&store))?;
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(json!({"action": "skip", "reason": "no_main"}));
    };
    let info = store.git.commit_info(&head)?;
    if info.parents.len() != 1 {
        return Ok(json!({"action": "skip", "reason": "not_single_parent"}));
    }
    let parent = &info.parents[0];
    if !should_rebase(&store, parent, &head, &main, seen.as_deref())? {
        return Ok(json!({"action": "skip", "reason": "up_to_date"}));
    }
    replay(&store, &wd, &wanted_branch, &head, parent, &main)
}

/// Entry point for `aigit main-hook`. Never fails loudly: the git commit is
/// already done, so any unexpected error is reported as a single line on stderr.
pub fn run(dir: &Path) -> Value {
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
