//! 仓库目录发现与引用快速解析：
//! - 常见布局直接读 `.git` / `gitdir:` / `commondir`，不起 `git`；
//! - 位于 `.git` 公共目录或裸仓内时直接认出来（0 次 `rev-parse`）；
//! - 碰到 `GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR` 等定位变量时带着环境问 `git` 一次；
//! - 拿到路径后，后续命令一律经 [`command_for`] 显式传 `--git-dir` / `--work-tree`；
//! - `packed-refs` 全仓库只在这里解析一份；`reftable` 仓库自动退回问 `git`。

use super::{command, output};
use crate::{Result, err, platform};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 发现得到的仓库路径。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoDirs {
    /// 工作目录根目录；当起点位于 `.git` 目录内部或裸仓时为 `None`。
    pub worktree: Option<PathBuf>,
    /// 本工作目录对应的 git 目录（主仓 `.git` 或 `.git/worktrees/<name>`）。
    pub git_dir: PathBuf,
    /// 仓库公共 git 目录（所有工作目录共用配置与 `aigit/` 数据目录）。
    pub common_dir: PathBuf,
}

impl RepoDirs {
    /// 与内核一致的 aigit 数据目录（`<common_dir>/aigit`）。
    pub fn data_dir(&self) -> PathBuf {
        self.common_dir.join("aigit")
    }

    /// 插件可能在 init 前写入自己的数据。用 init 建的 hooks 目录或主干引用确认中心。
    pub fn initialized_data_dir(&self) -> Option<PathBuf> {
        let data = self.data_dir();
        let common = &self.common_dir;
        (data.is_dir()
            && (data.join("hooks").is_dir()
                || resolve_ref_fast(common, common, super::MAIN_REF).is_some()))
        .then_some(data)
    }
}

/// 这些变量可以改变起点本身对应的仓库或配置。
const DISCOVERY_ENV_VARS: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Git 只在离开起点后检查边界。空项会改变后续路径的解析方式，
/// 这种列表和跨文件系统的规则交给 Git 自己处理。
fn search_ceilings() -> Option<Vec<PathBuf>> {
    if std::env::var_os("GIT_DISCOVERY_ACROSS_FILESYSTEM").is_some() {
        return None;
    }
    let mut ceilings = Vec::new();
    if let Some(paths) = std::env::var_os("GIT_CEILING_DIRECTORIES") {
        for path in std::env::split_paths(&paths) {
            if !path.is_absolute() {
                return None;
            }
            ceilings.push(platform::git_printed_path(&path.canonicalize().ok()?)?);
        }
    }
    Some(ceilings)
}

/// 把 `git rev-parse` 或本地发现得到的路径统一规范为 `canonicalize() + git_printed_path()`，
/// 保证快路径与问 `git` 路径算出完全相同的路径键。
pub fn normalize_repo_path(path: PathBuf) -> PathBuf {
    path.canonicalize()
        .ok()
        .and_then(|p| platform::git_printed_path(&p))
        .unwrap_or(path)
}

fn has_discovery_env() -> bool {
    DISCOVERY_ENV_VARS
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

fn flag_path(flag: &str, path: &Path) -> OsString {
    let mut arg = OsString::from(flag);
    arg.push(path);
    arg
}

/// 构造在 `dirs` 上运行 `git` 的命令：清掉环境里指向别处的定位变量，显式传 `--git-dir=<路径>`
/// 与（若有工作目录）`--work-tree=<路径>`。
pub fn command_for(dirs: &RepoDirs) -> Command {
    let cwd = dirs.worktree.as_deref().unwrap_or(&dirs.git_dir);
    let mut cmd = command(cwd);
    cmd.arg(flag_path("--git-dir=", &dirs.git_dir));
    if let Some(wt) = &dirs.worktree {
        cmd.arg(flag_path("--work-tree=", wt));
    }
    // 若调用方通过 `GIT_DIR` + `GIT_COMMON_DIR` 拼接了无 `commondir` 文件的布局，保留公共目录提示。
    if dirs.common_dir != dirs.git_dir && !dirs.git_dir.join("commondir").is_file() {
        cmd.env("GIT_COMMON_DIR", &dirs.common_dir);
    }
    cmd
}

/// 构造在 `dirs` 上运行 `git config` 的命令：与 [`command_for`] 相同但不附加 `-c core.quotePath=false`，
/// 避免在 `git config --show-origin --list` 中混入 `command line:` 条目。
pub(super) fn command_for_config(dirs: &RepoDirs) -> Command {
    let cwd = dirs.worktree.as_deref().unwrap_or(&dirs.git_dir);
    let mut cmd = Command::new(platform::git_program());
    cmd.current_dir(cwd);
    for var in super::LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("AIGIT_DIR")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd.arg(flag_path("--git-dir=", &dirs.git_dir));
    if let Some(wt) = &dirs.worktree {
        cmd.arg(flag_path("--work-tree=", wt));
    }
    if dirs.common_dir != dirs.git_dir && !dirs.git_dir.join("commondir").is_file() {
        cmd.env("GIT_COMMON_DIR", &dirs.common_dir);
    }
    cmd
}

/// 构造只带 `--git-dir=<路径>`（及可选 `--work-tree=<路径>`）的 `git` 命令。
pub fn command_at(worktree: Option<&Path>, git_dir: &Path) -> Command {
    let cwd = worktree.unwrap_or(git_dir);
    let mut cmd = command(cwd);
    cmd.arg(flag_path("--git-dir=", git_dir));
    if let Some(wt) = worktree {
        cmd.arg(flag_path("--work-tree=", wt));
    }
    cmd
}

/// 从 `start` 查找仓库路径：先走免子进程快路径（含 `.git` 公共目录直认），读不懂或命中
/// `keep_env && 定位环境变量` 时问 `git` 一次。
pub fn discover_dirs(start: &Path, keep_env: bool) -> Result<RepoDirs> {
    if keep_env && has_discovery_env() {
        return discover_via_git(start, true);
    }
    match discover_fast(start) {
        Fast::Found(dirs) => Ok(dirs),
        Fast::NotRepo => err("not_a_repo", format!("{} 不在 git 仓库里", start.display())),
        Fast::AskGit => discover_via_git(start, keep_env),
    }
}

enum Fast {
    Found(RepoDirs),
    NotRepo,
    AskGit,
}

fn discover_fast(start: &Path) -> Fast {
    let Ok(raw_start) = start.canonicalize() else {
        return Fast::AskGit;
    };
    let Some(canon_start) = platform::git_printed_path(&raw_start) else {
        return Fast::AskGit;
    };
    let anchor = if canon_start.is_file() {
        canon_start.parent().unwrap_or(canon_start.as_path())
    } else {
        canon_start.as_path()
    };

    let ceilings = std::cell::LazyCell::new(search_ceilings);
    for dir in anchor.ancestors() {
        if dir != anchor {
            let Some(paths) = ceilings.as_ref() else {
                return Fast::AskGit;
            };
            if paths.iter().any(|path| path == dir) {
                return Fast::NotRepo;
            }
        }
        let dot = dir.join(".git");
        match dot.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                return match resolve_worktree(dir, &dot) {
                    Some(dirs) => Fast::Found(dirs),
                    None => Fast::AskGit,
                };
            }
            Ok(meta) if meta.is_file() => {
                let Ok(text) = std::fs::read_to_string(&dot) else {
                    return Fast::AskGit;
                };
                let Some(raw) = text.strip_prefix("gitdir: ") else {
                    return Fast::AskGit;
                };
                let gitdir = dir.join(raw.trim_end_matches(['\n', '\r']));
                return match resolve_worktree(dir, &gitdir) {
                    Some(dirs) => Fast::Found(dirs),
                    None => Fast::AskGit,
                };
            }
            Ok(_) => return Fast::AskGit,
            Err(_) if is_git_dir_layout(dir) => {
                return match resolve_inside_git_dir(dir) {
                    Some(dirs) => Fast::Found(dirs),
                    None => Fast::AskGit,
                };
            }
            Err(_) => continue,
        }
    }
    Fast::NotRepo
}

fn is_git_dir_layout(dir: &Path) -> bool {
    dir.join("HEAD").is_file()
        && ((dir.join("objects").is_dir() && dir.join("config").is_file())
            || dir.join("commondir").is_file())
}

fn read_common_dir(gitdir: &Path) -> Option<PathBuf> {
    let raw = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(text) => gitdir.join(text.trim_end_matches(['\n', '\r'])),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => gitdir.to_path_buf(),
        Err(_) => return None,
    };
    let canon = raw.canonicalize().ok()?;
    platform::git_printed_path(&canon)
}

fn config_mentions_worktree(path: &Path) -> Option<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    Some(text.lines().any(|line| {
        let key = line.split('=').next().unwrap_or("").trim();
        key.eq_ignore_ascii_case("worktree")
    }))
}

fn resolve_worktree(root: &Path, gitdir: &Path) -> Option<RepoDirs> {
    if !gitdir.join("HEAD").is_file() {
        return None;
    }
    let common_dir = read_common_dir(gitdir)?;
    if config_mentions_worktree(&common_dir.join("config"))? {
        return None;
    }
    if gitdir.join("config.worktree").exists()
        && config_mentions_worktree(&gitdir.join("config.worktree"))?
    {
        return None;
    }
    let git_dir = platform::git_printed_path(&gitdir.canonicalize().ok()?)?;
    Some(RepoDirs {
        worktree: Some(root.to_path_buf()),
        git_dir,
        common_dir,
    })
}

fn resolve_inside_git_dir(dir: &Path) -> Option<RepoDirs> {
    let common_dir = read_common_dir(dir)?;
    let git_dir = platform::git_printed_path(&dir.canonicalize().ok()?)?;
    Some(RepoDirs {
        worktree: None,
        git_dir,
        common_dir,
    })
}

fn git_cmd_for_discovery(start: &Path, keep_env: bool) -> Command {
    if keep_env {
        let mut cmd = Command::new(platform::git_program());
        cmd.args(["-c", "core.quotePath=false"])
            .current_dir(start)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        cmd
    } else {
        command(start)
    }
}

fn discover_via_git(start: &Path, keep_env: bool) -> Result<RepoDirs> {
    // 优先一次 `rev-parse` 同时拿到 worktree / git-dir / common-dir。
    let mut cmd = git_cmd_for_discovery(start, keep_env);
    cmd.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ]);
    let out = output(&mut cmd, None)?;
    if out.code == 0 {
        let text = out.text();
        let mut lines = text.lines();
        if let (Some(wt), Some(gd), Some(cd)) = (lines.next(), lines.next(), lines.next()) {
            return Ok(RepoDirs {
                worktree: Some(normalize_repo_path(PathBuf::from(wt))),
                git_dir: normalize_repo_path(PathBuf::from(gd)),
                common_dir: normalize_repo_path(PathBuf::from(cd)),
            });
        }
    }

    // 不在工作目录内（如在 `.git` 公共目录、裸仓，或只设了 `GIT_DIR` 未设 `GIT_WORK_TREE`）。
    let mut bare = git_cmd_for_discovery(start, keep_env);
    bare.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ]);
    let bare_out = output(&mut bare, None)?;
    if bare_out.code != 0 {
        let msg = format!(
            "{} 不在 git 仓库里：{}",
            start.display(),
            bare_out.stderr.trim()
        );
        return err("not_a_repo", msg);
    }
    let text = bare_out.text();
    let mut lines = text.lines();
    let (Some(gd), Some(cd)) = (lines.next(), lines.next()) else {
        return err("not_a_repo", format!("{} 不在 git 仓库里", start.display()));
    };
    Ok(RepoDirs {
        worktree: None,
        git_dir: normalize_repo_path(PathBuf::from(gd)),
        common_dir: normalize_repo_path(PathBuf::from(cd)),
    })
}

/// 仓库是否使用 `reftable` 引用存储后端（`extensions.refStorage = reftable`）。
pub fn is_reftable(git_dir: &Path, common_dir: &Path) -> bool {
    git_dir.join("reftable").is_dir() || common_dir.join("reftable").is_dir()
}

pub(super) fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 在 `<common_dir>/packed-refs` 中按全名查找引用目标（全仓库唯一一份 `packed-refs` 解析）。
pub fn lookup_packed_ref(common_dir: &Path, name: &str) -> Option<String> {
    let packed = std::fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in packed.lines() {
        if line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(oid), Some(refname)) = (parts.next(), parts.next()) else {
            continue;
        };
        if refname == name && is_oid(oid) {
            return Some(oid.to_string());
        }
    }
    None
}

fn resolve_loose_or_packed(
    git_dir: &Path,
    common_dir: &Path,
    name: &str,
    depth: u8,
) -> Option<String> {
    if depth == 0 {
        return None;
    }
    let raw = std::fs::read_to_string(git_dir.join(name))
        .or_else(|_| std::fs::read_to_string(common_dir.join(name)))
        .ok();
    if let Some(raw) = raw {
        let trimmed = raw.trim();
        if let Some(target) = trimmed.strip_prefix("ref:") {
            return resolve_loose_or_packed(git_dir, common_dir, target.trim(), depth - 1);
        }
        return is_oid(trimmed).then(|| trimmed.to_string());
    }
    lookup_packed_ref(common_dir, name)
}

/// 快速解析引用（如 `HEAD` 或 `refs/aigit/main`）对应的完整提交/对象号：
/// - `files` 后端先读松散引用与 `packed-refs`，零子进程；
/// - `reftable` 后端（`extensions.refStorage = reftable`）自动退回问 `git rev-parse`。
pub fn resolve_ref_fast(git_dir: &Path, common_dir: &Path, name: &str) -> Option<String> {
    if is_reftable(git_dir, common_dir) {
        let mut cmd = command_at(None, git_dir);
        if common_dir != git_dir && !git_dir.join("commondir").is_file() {
            cmd.env("GIT_COMMON_DIR", common_dir);
        }
        cmd.args(["rev-parse", "--verify", "--quiet", name]);
        let out = output(&mut cmd, None).ok()?;
        let id = out.text();
        return (out.code == 0 && is_oid(&id)).then_some(id);
    }
    resolve_loose_or_packed(git_dir, common_dir, name, 8)
}

/// 工作树里 git 正在进行中的操作标记（与命令行 `crates/aigit/src/workdir/worktree.rs`
/// 的 7 项清单保持一致，由单元测试自动比对）。
pub const GIT_BUSY_MARKERS: [(&str, &str); 7] = [
    ("rebase-merge", "rebase"),
    ("rebase-apply", "rebase"),
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("sequencer", "sequencer"),
    ("BISECT_START", "bisect"),
];

/// 工作树的 `git_dir` 里 git 自己是否正在做某项未完成操作（merge/rebase/cherry-pick/revert/sequencer/bisect）。
pub fn git_busy(git_dir: &Path) -> Option<&'static str> {
    GIT_BUSY_MARKERS
        .into_iter()
        .find(|(file, _)| git_dir.join(file).exists())
        .map(|(_, what)| what)
}
