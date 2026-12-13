//! Single source of truth for worktree location, liveness, enumeration, and
//! in-progress git operations (`W02`).
//!
//! Every caller that asks whether a worktree exists, where its root lives,
//! whether `<root>/.git` still points back to its gitdir, or whether git is
//! halfway through an operation goes through this module.
use super::origin::{DIR_ID, DirIdentity, read_dir_id, tracked_identity};
use crate::center::Center;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::Git;
use aigit_core::platform::usable_dir;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// All git in-progress operation markers checked across the CLI.
pub(crate) const GIT_BUSY_MARKERS: [(&str, &str); 7] = [
    ("rebase-merge", "rebase"),
    ("rebase-apply", "rebase"),
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("sequencer", "sequencer"),
    ("BISECT_START", "bisect"),
];

/// Result of locating a worktree on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    /// Root is a readable directory and `<root>/.git` points back to `gitdir`
    /// (or `core.worktree` points at `root` for the main checkout).
    Live { root: PathBuf },
    /// Worktree metadata or root is missing (`NotFound`), `.git` does not point
    /// back to `gitdir`, or `aigit-dir-id` changed.
    Gone,
    /// Worktree is locked while missing, or filesystem returned a non-`NotFound`
    /// error (`EACCES`, `ENOTCONN`, etc.). Never close changes, never clear
    /// conflict markers, and never treat as live: skip and report once.
    Unreachable { why: String },
}

/// One live worktree belonging to this repository.
#[derive(Clone, Debug)]
pub(crate) struct Worktree {
    pub root: PathBuf,
    pub gitdir: PathBuf,
    pub branch: Option<String>,
}

/// Where a given branch ref is checked out across all registered worktrees.
#[derive(Clone, Debug)]
pub(crate) enum CheckedOut {
    /// Not checked out in any registered worktree.
    Nowhere,
    /// Checked out in a live worktree.
    Live(Worktree),
    /// Checked out in a worktree that is currently unreachable.
    Unreachable { gitdir: PathBuf, why: String },
}

/// What git itself is in the middle of in `gitdir`.
pub(crate) fn git_busy(gitdir: &Path) -> Option<&'static str> {
    GIT_BUSY_MARKERS
        .into_iter()
        .find(|(file, _)| gitdir.join(file).exists())
        .map(|(_, what)| what)
}

/// Single enumeration of every registered gitdir for this repository (main
/// repo common dir + sorted linked `.git/worktrees/*` dirs, preserving raw
/// `PathBuf` including non-UTF-8 directory names). Shared by `list`,
/// `checked_out`, and `branch_in_use`.
fn registered_gitdirs(center: &Center) -> Vec<PathBuf> {
    let mut dirs = vec![center.git.common.clone()];
    if let Ok(entries) = fs::read_dir(center.git.common.join("worktrees")) {
        let mut linked: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        linked.sort();
        dirs.extend(linked);
    }
    dirs
}

/// Whether any worktree of `center` has an in-progress git operation involving
/// `branch_ref` (full ref name, e.g. `refs/heads/main`) / `short_name` (`main`)
/// when `branch_ref` is not checked out on a live worktree.
pub(crate) fn branch_in_use(
    center: &Center,
    branch_ref: &str,
    short_name: &str,
    branch_tip: Option<&str>,
) -> Option<&'static str> {
    for gd in registered_gitdirs(center) {
        for sub in ["rebase-merge/head-name", "rebase-apply/head-name"] {
            if let Ok(text) = fs::read_to_string(gd.join(sub))
                && text.trim() == branch_ref
            {
                return Some("rebase");
            }
        }
        if let Ok(text) = fs::read_to_string(gd.join("BISECT_START"))
            && matches!(text.trim(), s if s == short_name || s == branch_ref)
        {
            return Some("bisect");
        }
        // Check all 7 markers when this gitdir's HEAD targets `branch_ref`
        // or is detached at `branch_tip`.
        let head_matches = match read_head_symref(&gd) {
            Some(ref sym) => sym == branch_ref,
            None => branch_tip.is_some_and(|tip| {
                center
                    .git
                    .head_position(&gd)
                    .ok()
                    .is_some_and(|(h, b)| b.is_none() && h == tip)
            }),
        };
        if head_matches && let Some(what) = git_busy(&gd) {
            return Some(what);
        }
    }
    None
}

/// Print an unreachable-worktree warning at most once per path per process.
pub(crate) fn warn_unreachable_once(key: &Path, why: &str) {
    thread_local! {
        static WARNED: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    }
    let first = WARNED.with(|w| w.borrow_mut().insert(key.to_path_buf()));
    if first {
        eprintln!("aigit: 跳过无法访问的工作目录：{why}");
    }
}

fn join_relative(base: &Path, raw: &Path) -> PathBuf {
    if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base.join(raw)
    }
}

pub(crate) fn resolve_gitdir(common: &Path, git_dir: &str) -> PathBuf {
    if git_dir == "." {
        common.to_path_buf()
    } else {
        common.join(git_dir)
    }
}

pub(crate) fn same_gitdir(a: &Path, b: &Path) -> bool {
    same_dir(a, b)
}

fn check_gitdir(gitdir: &Path) -> Option<Location> {
    match fs::metadata(gitdir) {
        Ok(m) if m.is_dir() => None,
        Ok(_) => Some(Location::Gone),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(Location::Gone),
        Err(e) => Some(Location::Unreachable {
            why: format!("无法访问 {}：{e}", gitdir.display()),
        }),
    }
}

/// Resolve the worktree root for `gitdir`, following git's rules for bare
/// repositories, `core.worktree`, and relative `<gitdir>/gitdir` pointers.
/// The boolean is `true` when the main checkout uses an explicit `core.worktree`.
fn derive_root_at(
    center: &Center,
    gitdir: &Path,
    is_main: bool,
) -> Result<Option<(PathBuf, bool)>> {
    if is_main {
        if center.git.config_bool("core.bare", false) {
            return Ok(None);
        }
        if let Some(wt) = center.git.config("core.worktree")? {
            return Ok(Some((
                clean_path(&join_relative(&center.git.common, Path::new(wt.trim()))),
                true,
            )));
        }
        return Ok((center.git.common.file_name() == Some(OsStr::new(".git")))
            .then(|| center.git.common.parent().map(|p| (clean_path(p), false)))
            .flatten());
    }
    let pointer = match fs::read_to_string(gitdir.join("gitdir")) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::from(e)),
    };
    let dot_git = join_relative(gitdir, Path::new(pointer.trim()));
    Ok(clean_path(&dot_git)
        .parent()
        .map(|p| (p.to_path_buf(), false)))
}

/// Locate a worktree by its `gitdir` path and optional `aigit-dir-id`,
/// also reporting whether `core.worktree` explicitly set the main root.
/// Non-UTF-8 `gitdir` or `root` paths are reported as `Location::Unreachable`
/// (never silently treated as `Gone` or `Nowhere`).
fn locate_gitdir_detail(center: &Center, gitdir: &Path, id: Option<&str>) -> (Location, bool) {
    if let Some(early) = check_gitdir(gitdir) {
        return (early, false);
    }
    if gitdir.to_str().is_none() {
        return (
            Location::Unreachable {
                why: format!("工作目录元数据路径 {} 不是 UTF-8", gitdir.display()),
            },
            false,
        );
    }
    if let Some(expected_id) = id {
        match read_dir_id(gitdir) {
            Ok(Some(found)) if found == expected_id => {}
            Ok(_) => return (Location::Gone, false),
            Err(e) => {
                return (
                    Location::Unreachable {
                        why: format!("无法读取 {}：{e}", gitdir.join(DIR_ID).display()),
                    },
                    false,
                );
            }
        }
    }
    let is_main = same_dir(gitdir, &center.git.common);
    let locked = !is_main && gitdir.join("locked").exists();
    let (root, explicit_wt) = match derive_root_at(center, gitdir, is_main) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return (
                if locked {
                    Location::Unreachable {
                        why: format!("工作目录 {} 已锁定且找不到根目录", gitdir.display()),
                    }
                } else {
                    Location::Gone
                },
                false,
            );
        }
        Err(e) => {
            return (
                Location::Unreachable {
                    why: format!("无法读取工作目录指针 {}：{}", gitdir.display(), e.message),
                },
                false,
            );
        }
    };
    if root.to_str().is_none() {
        return (
            Location::Unreachable {
                why: format!("工作目录路径 {} 不是 UTF-8", root.display()),
            },
            false,
        );
    }
    (verify_live(&root, gitdir, locked, explicit_wt), explicit_wt)
}

fn locate_gitdir_path(center: &Center, gitdir: &Path, id: Option<&str>) -> Location {
    locate_gitdir_detail(center, gitdir, id).0
}

fn linked_belongs_to_center(
    center: &Center,
    gitdir: &Path,
    gitdir_real: &Path,
    common_real: &Path,
) -> bool {
    let Ok(worktrees_real) = fs::canonicalize(center.git.common.join("worktrees")) else {
        return false;
    };
    if gitdir_real.parent() != Some(worktrees_real.as_path()) {
        return false;
    }
    let Ok(raw) = fs::read_to_string(gitdir.join("commondir")) else {
        return false;
    };
    let trimmed = raw.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return false;
    }
    let pointed = join_relative(gitdir, Path::new(trimmed));
    fs::canonicalize(&pointed).ok().as_deref() == Some(common_real)
}

fn dot_git_target(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        Some(dot_git)
    } else if meta.is_file() {
        let text = fs::read_to_string(&dot_git).ok()?;
        parse_dot_git_pointer(root, &text)
    } else {
        None
    }
}

/// Re-verify that `gitdir` still belongs to `center`, corresponds both ways
/// with `expected_root`, and still matches `expected` without mutating disk or
/// spawning `git` for linked worktrees.
pub(crate) fn verify_dir_identity(
    center: &Center,
    expected_root: &Path,
    gitdir: &Path,
    expected: &DirIdentity,
) -> bool {
    if !center.dir.is_dir() || check_gitdir(gitdir).is_some() {
        return false;
    }
    let (Ok(common_real), Ok(gitdir_real)) = (
        fs::canonicalize(&center.git.common),
        fs::canonicalize(gitdir),
    ) else {
        return false;
    };
    let is_main = gitdir_real == common_real;
    if !is_main && !linked_belongs_to_center(center, gitdir, &gitdir_real, &common_real) {
        return false;
    }
    let (Location::Live { root: live_root }, explicit_wt) =
        locate_gitdir_detail(center, gitdir, Some(&expected.0))
    else {
        return false;
    };
    if !same_dir(&live_root, expected_root) {
        return false;
    }
    let (Ok(live_root_real), Ok(expected_root_real)) = (
        fs::canonicalize(&live_root),
        fs::canonicalize(expected_root),
    ) else {
        return false;
    };
    if live_root_real != expected_root_real {
        return false;
    }
    if !explicit_wt {
        let Some(target) = dot_git_target(&expected_root_real) else {
            return false;
        };
        if fs::canonicalize(&target).ok().as_deref() != Some(gitdir_real.as_path()) {
            return false;
        }
    }
    true
}

/// Locate a worktree by its `git_dir` (relative to `center.git.common`) and
/// optional `aigit-dir-id`.
pub(crate) fn locate_gitdir(center: &Center, git_dir: &str, id: Option<&str>) -> Location {
    locate_gitdir_path(center, &resolve_gitdir(&center.git.common, git_dir), id)
}

/// Locate an already-known `(root, gitdir)` pair (used by `ensure_worktree`,
/// `apply`, `follow_by`, `post_commit`, and `snapshot::base`).
pub(crate) fn locate_at(git: &Git, root: &Path, gitdir: &Path) -> Location {
    if let Some(early) = check_gitdir(gitdir) {
        return early;
    }
    let is_main = same_dir(gitdir, &git.common);
    let locked = !is_main && gitdir.join("locked").exists();
    let explicit_wt = is_main && git.config("core.worktree").ok().flatten().is_some();
    verify_live(root, gitdir, locked, explicit_wt)
}

/// Resolve `(root, gitdir)` directly from a worktree root path (e.g. just
/// created by `git worktree add`) without spawning `git rev-parse`.
pub(crate) fn locate_from_root(center: &Center, root: &Path) -> Result<(PathBuf, PathBuf)> {
    let dot_git = root.join(".git");
    let meta = fs::metadata(&dot_git).map_err(|e| {
        Error::new(
            "not_a_workdir",
            format!("{} 下没有可用的 .git：{e}", root.display()),
        )
    })?;
    let gitdir = if meta.is_dir() {
        usable_path(&dot_git)?
    } else if meta.is_file() {
        let pointed = fs::read_to_string(&dot_git)
            .ok()
            .and_then(|text| parse_dot_git_pointer(root, &text))
            .ok_or_else(|| {
                Error::new(
                    "not_a_workdir",
                    format!("{} 的 .git 没有指向有效的 git 目录", root.display()),
                )
            })?;
        usable_path(&pointed)?
    } else {
        return err("not_a_workdir", format!("{} 不是工作目录", root.display()));
    };
    let root = usable_path(root)?;
    match locate_at(&center.git, &root, &gitdir) {
        Location::Live { root } => Ok((root, gitdir)),
        Location::Gone => err("not_a_workdir", format!("{} 不是工作目录", root.display())),
        Location::Unreachable { why } => err("worktree_missing", why),
    }
}

/// Never choose a winner for an ambiguous identity. Both automatic follow and
/// closing finished work must exclude every copy, including the first seen.
pub(crate) fn unique_tracked(center: &Center) -> Result<Vec<(Worktree, DirIdentity)>> {
    let mut dirs: Vec<_> = list(center)?
        .into_iter()
        .filter_map(|wt| {
            let id = tracked_identity(&wt.gitdir)?;
            Some((wt, id))
        })
        .collect();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for (_, id) in &dirs {
        if !seen.insert(&id.0) {
            duplicates.insert(id.0.clone());
        }
    }
    dirs.retain(|(wt, id)| {
        if duplicates.contains(&id.0) {
            warn_unreachable_once(
                &wt.gitdir,
                &format!(
                    "{} 的 {DIR_ID} 重复（{}），暂停自动处理",
                    wt.root.display(),
                    id.0
                ),
            );
            return false;
        }
        true
    });
    Ok(dirs)
}

/// Enumerate every live worktree registered under `center.git.common`.
/// Skips `Gone` silently and warns once for `Unreachable`.
pub(crate) fn list(center: &Center) -> Result<Vec<Worktree>> {
    let mut live = vec![];
    for gitdir in registered_gitdirs(center) {
        match locate_gitdir_path(center, &gitdir, None) {
            Location::Live { root } => {
                let branch = branch_of(center, &gitdir);
                live.push(Worktree {
                    root,
                    gitdir,
                    branch,
                });
            }
            Location::Gone => {}
            Location::Unreachable { why } => warn_unreachable_once(&gitdir, &why),
        }
    }
    Ok(live)
}

/// Find whether `branch_ref` (full name, e.g. `refs/heads/main`) is checked out
/// in any registered worktree (live or unreachable).
pub(crate) fn checked_out(center: &Center, branch_ref: &str) -> Result<CheckedOut> {
    for gitdir in registered_gitdirs(center) {
        let branch = branch_of(center, &gitdir);
        if branch.as_deref() != Some(branch_ref) {
            continue;
        }
        return Ok(match locate_gitdir_path(center, &gitdir, None) {
            Location::Live { root } => CheckedOut::Live(Worktree {
                root,
                gitdir,
                branch,
            }),
            Location::Unreachable { why } => CheckedOut::Unreachable { gitdir, why },
            Location::Gone => continue,
        });
    }
    Ok(CheckedOut::Nowhere)
}

fn verify_live(root: &Path, gitdir: &Path, locked: bool, explicit_wt: bool) -> Location {
    let missing_as = || {
        if locked {
            Location::Unreachable {
                why: format!("工作目录 {} 已锁定且当前不在", root.display()),
            }
        } else {
            Location::Gone
        }
    };
    let live = || Location::Live {
        root: usable_or_clean(root),
    };
    match fs::metadata(root) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return missing_as(),
        Err(e) if e.kind() == ErrorKind::NotFound => return missing_as(),
        Err(e) => {
            return Location::Unreachable {
                why: format!("无法访问 {}：{e}", root.display()),
            };
        }
    }
    if explicit_wt {
        return live();
    }
    let dot_git = root.join(".git");
    let target = match fs::metadata(&dot_git) {
        Ok(m) if m.is_dir() => dot_git,
        Ok(m) if m.is_file() => match fs::read_to_string(&dot_git) {
            Ok(text) => match parse_dot_git_pointer(root, &text) {
                Some(pointed) => pointed,
                None => return missing_as(),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => return missing_as(),
            Err(e) => {
                return Location::Unreachable {
                    why: format!("无法读取 {}：{e}", dot_git.display()),
                };
            }
        },
        Ok(_) => return missing_as(),
        Err(e) if e.kind() == ErrorKind::NotFound => return missing_as(),
        Err(e) => {
            return Location::Unreachable {
                why: format!("无法访问 {}：{e}", dot_git.display()),
            };
        }
    };
    if same_dir(&target, gitdir) {
        live()
    } else {
        missing_as()
    }
}

fn parse_dot_git_pointer(root: &Path, text: &str) -> Option<PathBuf> {
    let line = text.lines().next()?;
    let raw = line.strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(clean_path(&join_relative(root, Path::new(raw))))
}

fn read_head_symref(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join("HEAD")).ok()?;
    text.trim()
        .strip_prefix("ref:")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn branch_of(center: &Center, gitdir: &Path) -> Option<String> {
    let head_file = gitdir.join("HEAD");
    if fs::symlink_metadata(&head_file)
        .ok()
        .is_some_and(|m| m.is_file())
        && let Ok(text) = fs::read_to_string(&head_file)
    {
        let trimmed = text.trim();
        if let Some(sym) = trimmed.strip_prefix("ref:") {
            let sym = sym.trim();
            if sym.starts_with("refs/heads/") {
                return Some(sym.to_string());
            }
        } else if aigit_core::git::is_id(trimmed) {
            return None;
        }
    }
    center.git.head_position(gitdir).ok().and_then(|(_, b)| b)
}

fn usable_path(path: &Path) -> Result<PathBuf> {
    usable_dir(&path.to_string_lossy())
}

fn usable_or_clean(path: &Path) -> PathBuf {
    usable_path(path).unwrap_or_else(|_| clean_path(path))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    usable_or_clean(a) == usable_or_clean(b)
}

fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
