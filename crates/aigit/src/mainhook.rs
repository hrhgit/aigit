//! Post-commit hook for the branch named by `aigit.main` (`docs/core/main-branch.md`).
//!
//! When a commit is made with plain git on `aigit.main` while `refs/aigit/main`
//! has moved ahead of its parent, this replays the commit on top of main (three-way
//! merge, preserving author, committer, timestamps and message), updates the index
//! and working tree while keeping uncommitted edits intact, and atomically moves
//! the branch from the original commit to the new one.
use crate::workdir::{self, WorkDir};
use crate::{backhook, mirror};
use aigit_core::error::{Result, err};
use aigit_core::store::{MAIN, Store, failpoint, test_pause};
use aigit_core::{Git, git, platform};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const HOOK_NAME: &str = "post-commit";
const ORIG_NAME: &str = "post-commit.aigit-orig";
const MARKER: &str = "# aigit-main-hook";
const JOURNAL: &str = "mainhook.json";
const MAX_CHAIN: usize = 32;

#[derive(Serialize, Deserialize)]
struct PendingMove {
    branch: String,
    from: String,
    to: String,
}

fn save_journal(store: &Store, move_: &PendingMove) -> Result<()> {
    let path = store.dir.join(JOURNAL);
    let tmp = store.dir.join(format!("{JOURNAL}.tmp"));
    let body = serde_json::to_string(move_)?;
    if let Err(e) = fs::write(&tmp, body).and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn clear_journal(store: &Store) {
    let _ = fs::remove_file(store.dir.join(JOURNAL));
}

/// Complete a branch-ref move left unfinished if `main-hook` crashed or hit a
/// transient ref-lock error between `read-tree -m -u` and `update-ref`.
pub fn recover(store: &Store) -> Result<()> {
    let path = store.dir.join(JOURNAL);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let Ok(pending) = serde_json::from_str::<PendingMove>(&text) else {
        clear_journal(store);
        return Ok(());
    };
    if store.git.ref_commit(&pending.branch)?.as_deref() == Some(pending.from.as_str()) {
        let out = store.git.exec(
            &[
                "update-ref",
                "--no-deref",
                "-m",
                "aigit: main-hook",
                &pending.branch,
                &pending.to,
                &pending.from,
            ],
            &[],
            None,
        )?;
        if out.code != 0
            && store.git.ref_commit(&pending.branch)?.as_deref() == Some(pending.from.as_str())
        {
            return err(
                "git",
                format!(
                    "恢复主干分支 {} 失败：{}",
                    pending.branch,
                    out.stderr.trim()
                ),
            );
        }
    }
    clear_journal(store);
    Ok(())
}

/// When `core.hooksPath` keeps our hooks out: the path, and why that matters.
fn hooks_elsewhere(store: &Store, dir: &Path) -> Result<Option<(String, String)>> {
    let Some(path) = store.git.at(dir).config("core.hooksPath")? else {
        return Ok(None);
    };
    let branch = &store.main_branch;
    let why = format!(
        "仓库设置了 core.hooksPath（{path}），钩子目录在别处，aigit 不改动那里的文件；在 {branch} 分支上的 git 提交会在下一条 aigit 命令时对齐"
    );
    Ok(Some((path, why)))
}

/// Report for `aigit status` when `core.hooksPath` prevents installing our hook.
pub fn status(store: &Store, dir: &Path) -> Result<Option<Value>> {
    let found = hooks_elsewhere(store, dir)?;
    Ok(found.map(|(path, why)| json!({"state": "skipped", "hooks_path": path, "why": why})))
}

fn has_marker(bytes: &[u8], marker: &str) -> bool {
    bytes
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

/// `orig_name`, or `orig_name.<n>` for the first n that is not taken.
fn pick_backup_name(hooks_dir: &Path, orig_name: &str) -> String {
    let name = |n: u64| match n {
        0 => orig_name.to_string(),
        n => format!("{orig_name}.{n}"),
    };
    let free = |name: &String| fs::symlink_metadata(hooks_dir.join(name)).is_err();
    (0..).map(name).find(free).expect("infinite counter")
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
/// the `reference-transaction` hook beside it (`backhook.rs`, `moved`).
///
/// Skips repositories with `core.hooksPath` configured (`why` says so).
/// Preserves an existing non-aigit hook by renaming it alongside ours
/// (`orig`) and calling it first. Safe to call repeatedly: an
/// already-installed hook is left alone, unless it is ours alone and this
/// aigit writes it differently (state `upgraded`).
pub fn install(store: &Store, dir: &Path) -> Result<Value> {
    if let Some((path, why)) = hooks_elsewhere(store, dir)? {
        let why = format!("未安装 post-commit 钩子：{why}。");
        return Ok(json!({"state": "skipped", "hooks_path": path, "why": why}));
    }
    let _turn = mirror::branch_lock(store, true)?;
    let (state, orig) = install_one(store, HOOK_NAME, ORIG_NAME, MARKER, build_script)?;
    let (b_name, b_orig, b_marker) = (backhook::HOOK_NAME, backhook::ORIG_NAME, backhook::MARKER);
    let (moved, _) = install_one(store, b_name, b_orig, b_marker, backhook::build_script)?;
    let mut said = json!({"state": state, "moved": moved});
    if let Some(orig) = orig {
        said["orig"] = json!(orig);
    }
    Ok(said)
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
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| platform::shell_path(&path));
    let mut upgraded = false;
    let orig = match fs::symlink_metadata(&hook_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            if meta.is_dir() {
                let text = format!("{} 是一个目录，没法安装 {name} 钩子", hook_path.display());
                return err("hook", text);
            }
            match fs::read(&hook_path) {
                // Ours, and alone: written again when this aigit would
                // write it differently, so a repository set up by an older
                // one gets what is new. One that calls a hook from before
                // is left as it is: which one it calls is in it.
                Ok(bytes) if has_marker(&bytes, marker) => {
                    let now = platform::shell_script(&build(exe.as_deref(), None));
                    if chained(&bytes) || bytes == now.as_bytes() {
                        return Ok(("existing", None));
                    }
                    upgraded = true;
                    None
                }
                _ => Some(pick_backup_name(&hooks_dir, orig_name)),
            }
        }
    };
    fs::create_dir_all(&hooks_dir)?;
    let body = build(exe.as_deref(), orig.as_deref());
    let tmp = hooks_dir.join(format!("{name}.aigit-tmp.{}", std::process::id()));
    platform::write_shell_script(&tmp, &body)?;
    // The one that was there steps aside first, and comes back if ours
    // cannot take its place.
    let orig_path = orig.as_ref().map(|name| hooks_dir.join(name));
    let aside = orig_path
        .as_ref()
        .map_or(Ok(()), |o| fs::rename(&hook_path, o));
    let placed = aside.and_then(|()| {
        fs::rename(&tmp, &hook_path).inspect_err(|_| {
            if let Some(o) = &orig_path {
                let _ = fs::rename(o, &hook_path);
            }
        })
    });
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok((if upgraded { "upgraded" } else { "installed" }, orig))
}

/// Whether a hook of ours hands each call to one that was there before
/// (`find_orig`).
fn chained(bytes: &[u8]) -> bool {
    has_marker(bytes, "orig=\"$hook_dir/\"")
}

pub(crate) fn enabled(git: &Git) -> bool {
    workdir::flag(git, "aigit.mainHook", true)
}

/// What git is half way through in `gitdir`, a pending sequencer included.
fn git_busy(gitdir: &Path) -> Option<&'static str> {
    let sequencer = || gitdir.join("sequencer").exists().then_some("sequencer");
    workdir::git_busy(gitdir).or_else(sequencer)
}

/// A commit as git keeps it, to be made again on another parent.
struct RawCommit {
    /// `GIT_AUTHOR_*` and `GIT_COMMITTER_*`: name, email and date.
    who: Vec<(String, String)>,
    encoding: Option<String>,
    signed: bool,
    /// Raw commit message bytes (preserved verbatim for non-UTF-8 `encoding`).
    message: Vec<u8>,
}

/// `Name <email> date`, as the three variables git reads it back from.
fn parse_actor(role: &str, value: &str) -> Option<[(String, String); 3]> {
    let lt = value.find(" <")?;
    let gt = value.rfind('>')?;
    let date = value.get(gt + 1..)?.trim();
    if gt < lt + 2 || date.is_empty() {
        return None;
    }
    let var = |part: &str, value: &str| (format!("GIT_{role}_{part}"), value.to_string());
    Some([
        var("NAME", &value[..lt]),
        var("EMAIL", &value[lt + 2..gt]),
        var("DATE", date),
    ])
}

fn read_commit(git: &Git, sha: &str) -> Result<Option<RawCommit>> {
    let out = git.exec_bytes(&["cat-file", "commit", sha], &[], None)?;
    if out.code != 0 {
        return err("git", format!("读取提交 {sha} 失败：{}", out.stderr.trim()));
    }
    let (header_bytes, message) = match out.stdout.windows(2).position(|w| w == b"\n\n") {
        Some(pos) => (&out.stdout[..pos], out.stdout[pos + 2..].to_vec()),
        None => (out.stdout.as_slice(), vec![]),
    };
    let Ok(header) = std::str::from_utf8(header_bytes) else {
        return Ok(None);
    };
    let (mut author, mut committer) = (None, None);
    let mut raw = RawCommit {
        who: vec![],
        encoding: None,
        signed: false,
        message,
    };
    for line in header.lines() {
        if let Some(v) = line.strip_prefix("author ") {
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
fn linear_chain(
    store: &Store,
    git: &Git,
    fork: &str,
    head: &str,
) -> Result<Option<Vec<(String, String, RawCommit)>>> {
    let mut chain = vec![];
    let mut cur = head.to_string();
    while cur != fork {
        if chain.len() >= MAX_CHAIN {
            return Ok(None);
        }
        let info = store.git.commit_info(&cur)?;
        if info.parents.len() != 1 {
            return Ok(None);
        }
        let Some(raw) = read_commit(git, &cur)? else {
            return Ok(None);
        };
        if raw.signed {
            return Ok(None);
        }
        let parent = info.parents[0].clone();
        chain.push((cur, parent.clone(), raw));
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
        if let Err(e) = save_journal(store, pending) {
            let _ = read_tree(onto_tree, head_tree);
            return Err(e);
        }
    }
    test_pause("main_hook_move");
    failpoint("main_hook_before_ref");
    let ask = [
        "update-ref",
        "--no-deref",
        "-m",
        "aigit: main-hook",
        &pending.branch,
        &pending.to,
        &pending.from,
    ];
    let moved = wd.git.exec(&ask, &[], None)?;
    if moved.code != 0 {
        let name = &store.main_branch;
        if store.git.ref_commit(&pending.branch)?.as_deref() != Some(pending.from.as_str()) {
            if updated_tree {
                clear_journal(store);
                let back = read_tree(onto_tree, head_tree)?;
                if back.code != 0 {
                    return err("git", format!("撤回工作区更新失败：{}", back.stderr.trim()));
                }
            }
            eprintln!("aigit: 分支 {name} 在中途被别的程序移动了，这次提交没有接到主干后面。");
            return Ok(json!({"action": "skip", "reason": "branch_moved"}));
        }
        return err(
            "git",
            format!("移动分支 {name} 失败：{}", moved.stderr.trim()),
        );
    }
    if updated_tree {
        clear_journal(store);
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
    let Some(chain) = linear_chain(store, &wd.git, fork, head)? else {
        return Ok(json!({"action": "skip", "reason": "unreplayable_chain"}));
    };
    let mut onto = main.to_string();
    let mut onto_tree = store.git.tree_of(main)?;
    for (commit, parent, raw) in &chain {
        let parent_tree = store.git.tree_of(parent)?;
        let commit_tree = store.git.tree_of(commit)?;
        let merged = store.merge3(&parent_tree, &commit_tree, &onto_tree)?;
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
    if workdir::flag(&git, "commit.gpgsign", false) {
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
    recover(&store)?;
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
    let Some(fork) = rebase_fork(&store, parent, &head, &main, seen.as_deref())? else {
        return Ok(json!({"action": "skip", "reason": "up_to_date"}));
    };
    replay(&store, &wd, &wanted_branch, &head, &fork, &main)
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
