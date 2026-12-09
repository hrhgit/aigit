//! Single source of truth for worktree location, liveness, enumeration, and
//! in-progress git operations (`W02`).
//!
//! Every caller that asks whether a worktree exists, where its root lives,
//! whether `<root>/.git` still points back to its gitdir, or whether git is
//! halfway through an operation goes through this module.
use super::origin::DIR_ID;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::Git;
use aigit_core::store::{Store, usable_dir};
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
    Unreachable { why: String },
}

/// What git itself is in the middle of in `gitdir`.
pub(crate) fn git_busy(gitdir: &Path) -> Option<&'static str> {
    GIT_BUSY_MARKERS
        .into_iter()
        .find(|(file, _)| gitdir.join(file).exists())
        .map(|(_, what)| what)
}

/// Whether any worktree of `store` has an in-progress git operation involving
/// `branch_ref` (full ref name, e.g. `refs/heads/main`) / `short_name` (`main`)
/// when `branch_ref` is not checked out on a live worktree.
pub(crate) fn branch_in_use(
    store: &Store,
    branch_ref: &str,
    short_name: &str,
    branch_tip: Option<&str>,
) -> Option<&'static str> {
    let mut dirs = vec![store.git.common.clone()];
    if let Ok(entries) = fs::read_dir(store.git.common.join("worktrees")) {
        let mut linked: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        linked.sort();
        dirs.extend(linked);
    }
    for gd in dirs {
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
                store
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

/// Resolve the worktree root for `git_dir` (relative to `store.git.common`),
/// following git's rules for bare repositories, `core.worktree`, and relative
/// `<gitdir>/gitdir` pointers.
pub(crate) fn derive_root(store: &Store, git_dir: &str) -> Result<Option<PathBuf>> {
    if git_dir == "." {
        if store.git.config_bool("core.bare", false) {
            return Ok(None);
        }
        if let Some(wt) = store.git.config("core.worktree")? {
            let raw = Path::new(wt.trim());
            let path = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                store.git.common.join(raw)
            };
            return Ok(Some(clean_path(&path)));
        }
        return Ok((store.git.common.file_name() == Some(OsStr::new(".git")))
            .then(|| store.git.common.parent().map(clean_path))
            .flatten());
    }
    let gitdir = store.git.common.join(git_dir);
    let pointer = match fs::read_to_string(gitdir.join("gitdir")) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::from(e)),
    };
    let raw = Path::new(pointer.trim());
    let dot_git = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        gitdir.join(raw)
    };
    Ok(clean_path(&dot_git).parent().map(Path::to_path_buf))
}

/// Best-effort root path string for migrating legacy `dir:<change>` metadata.
pub(crate) fn derive_root_string(store: &Store, git_dir: &str) -> Option<String> {
    derive_root(store, git_dir)
        .ok()
        .flatten()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Locate a worktree by its `git_dir` (relative to `store.git.common`) and
/// optional `aigit-dir-id`.
pub(crate) fn locate_gitdir(store: &Store, git_dir: &str, id: Option<&str>) -> Location {
    let gitdir = if git_dir == "." {
        store.git.common.clone()
    } else {
        store.git.common.join(git_dir)
    };
    match fs::metadata(&gitdir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Location::Gone,
        Err(e) if e.kind() == ErrorKind::NotFound => return Location::Gone,
        Err(e) => {
            return Location::Unreachable {
                why: format!("无法访问 {}：{e}", gitdir.display()),
            };
        }
    }
    if let Some(expected_id) = id {
        match fs::read_to_string(gitdir.join(DIR_ID)) {
            Ok(found) if found.trim() == expected_id => {}
            Ok(_) => return Location::Gone,
            Err(e) if e.kind() == ErrorKind::NotFound => return Location::Gone,
            Err(e) => {
                return Location::Unreachable {
                    why: format!("无法读取 {}：{e}", gitdir.join(DIR_ID).display()),
                };
            }
        }
    }
    let locked = git_dir != "." && gitdir.join("locked").exists();
    let root = match derive_root(store, git_dir) {
        Ok(Some(root)) => root,
        Ok(None) => {
            return if locked {
                Location::Unreachable {
                    why: format!("工作目录 {} 已锁定且找不到根目录", gitdir.display()),
                }
            } else {
                Location::Gone
            };
        }
        Err(e) => {
            return Location::Unreachable {
                why: format!("无法读取工作目录指针 {}：{}", gitdir.display(), e.message),
            };
        }
    };
    let explicit_wt = git_dir == "." && store.git.config("core.worktree").ok().flatten().is_some();
    verify_live(&root, &gitdir, locked, explicit_wt)
}

/// Locate an already-known `(root, gitdir)` pair (used by `ensure_worktree`,
/// `apply`, `follow_by`, `post_commit`, and `snapshot::base`).
pub(crate) fn locate_at(git: &Git, root: &Path, gitdir: &Path) -> Location {
    match fs::metadata(gitdir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Location::Gone,
        Err(e) if e.kind() == ErrorKind::NotFound => return Location::Gone,
        Err(e) => {
            return Location::Unreachable {
                why: format!("无法访问 {}：{e}", gitdir.display()),
            };
        }
    }
    let is_main = same_dir(gitdir, &git.common);
    let locked = !is_main && gitdir.join("locked").exists();
    let explicit_wt = is_main && git.config("core.worktree").ok().flatten().is_some();
    verify_live(root, gitdir, locked, explicit_wt)
}

/// Resolve `(root, gitdir)` directly from a worktree root path (e.g. just
/// created by `git worktree add`) without spawning `git rev-parse`.
pub(crate) fn locate_from_root(store: &Store, root: &Path) -> Result<(PathBuf, PathBuf)> {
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
        let pointed = read_dot_git_pointer(root, &dot_git).ok_or_else(|| {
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
    match locate_at(&store.git, &root, &gitdir) {
        Location::Live { root } => Ok((root, gitdir)),
        Location::Gone => err("not_a_workdir", format!("{} 不是工作目录", root.display())),
        Location::Unreachable { why } => err("worktree_missing", why),
    }
}

/// Enumerate every live worktree registered under `store.git.common`.
/// Skips `Gone` silently and warns once for `Unreachable`.
pub(crate) fn list(store: &Store) -> Result<Vec<Worktree>> {
    let mut live = vec![];
    for git_dir in registered_git_dirs(store) {
        let gitdir = if git_dir == "." {
            store.git.common.clone()
        } else {
            store.git.common.join(&git_dir)
        };
        match locate_gitdir(store, &git_dir, None) {
            Location::Live { root } => {
                let branch = branch_of(store, &gitdir);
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
pub(crate) fn checked_out(store: &Store, branch_ref: &str) -> Result<CheckedOut> {
    for git_dir in registered_git_dirs(store) {
        let gitdir = if git_dir == "." {
            store.git.common.clone()
        } else {
            store.git.common.join(&git_dir)
        };
        let branch = branch_of(store, &gitdir);
        if branch.as_deref() != Some(branch_ref) {
            continue;
        }
        return Ok(match locate_gitdir(store, &git_dir, None) {
            Location::Live { root } => CheckedOut::Live(Worktree {
                root,
                gitdir,
                branch,
            }),
            Location::Unreachable { why } => CheckedOut::Unreachable { why },
            Location::Gone => continue,
        });
    }
    Ok(CheckedOut::Nowhere)
}

fn registered_git_dirs(store: &Store) -> Vec<String> {
    let mut dirs = vec![".".to_string()];
    if let Ok(entries) = fs::read_dir(store.git.common.join("worktrees")) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            dirs.push(format!("worktrees/{name}"));
        }
    }
    dirs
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
        return Location::Live {
            root: usable_or_clean(root),
        };
    }
    let dot_git = root.join(".git");
    match fs::metadata(&dot_git) {
        Ok(m) if m.is_dir() => {
            if same_dir(&dot_git, gitdir) {
                Location::Live {
                    root: usable_or_clean(root),
                }
            } else {
                missing_as()
            }
        }
        Ok(m) if m.is_file() => match fs::read_to_string(&dot_git) {
            Ok(text) => {
                let Some(pointed) = parse_dot_git_pointer(root, &text) else {
                    return missing_as();
                };
                if same_dir(&pointed, gitdir) {
                    Location::Live {
                        root: usable_or_clean(root),
                    }
                } else {
                    missing_as()
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => missing_as(),
            Err(e) => Location::Unreachable {
                why: format!("无法读取 {}：{e}", dot_git.display()),
            },
        },
        Ok(_) => missing_as(),
        Err(e) if e.kind() == ErrorKind::NotFound => missing_as(),
        Err(e) => Location::Unreachable {
            why: format!("无法访问 {}：{e}", dot_git.display()),
        },
    }
}

fn read_dot_git_pointer(root: &Path, dot_git: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(dot_git).ok()?;
    parse_dot_git_pointer(root, &text)
}

fn parse_dot_git_pointer(root: &Path, text: &str) -> Option<PathBuf> {
    let line = text.lines().next()?;
    let raw = line.strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(raw);
    Some(if path.is_absolute() {
        clean_path(path)
    } else {
        clean_path(&root.join(path))
    })
}

fn read_head_symref(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join("HEAD")).ok()?;
    text.trim()
        .strip_prefix("ref:")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn branch_of(store: &Store, gitdir: &Path) -> Option<String> {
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
    store.git.head_position(gitdir).ok().and_then(|(_, b)| b)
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
