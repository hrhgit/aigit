//! Tracked worktree identity verification (`aigit-dir-id`), single-ticket
//! lookup, `Gone` gitdir checks, and unique tracked worktree enumeration.
use super::{
    Location, Worktree, branch_of, clean_path, derive_root_at, join_relative, locate_gitdir_path,
    parse_dot_git_pointer, registered_gitdirs, warn_unreachable_once,
};
use crate::center::Center;
use crate::workdir::origin::{DIR_ID, DirIdentity, read_dir_id};
use aigit_core::error::Result;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

fn same_real_path(candidate: &Path, expected_real: &Path) -> bool {
    clean_path(candidate) == expected_real
        || fs::canonicalize(candidate).ok().as_deref() == Some(expected_real)
}

fn linked_belongs_to_center(gitdir: &Path, gitdir_real: &Path, common_real: &Path) -> bool {
    let worktrees = common_real.join("worktrees");
    let under_worktrees = gitdir_real.parent() == Some(worktrees.as_path())
        || fs::canonicalize(&worktrees)
            .ok()
            .is_some_and(|w| gitdir_real.parent() == Some(w.as_path()));
    if !under_worktrees {
        return false;
    }
    let Ok(raw) = fs::read_to_string(gitdir.join("commondir")) else {
        return false;
    };
    let trimmed = raw.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return false;
    }
    let pointed = join_relative(gitdir_real, Path::new(trimmed));
    same_real_path(&pointed, common_real)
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
/// with `expected_root`, and still matches `expected` in a single pass without
/// mutating disk or spawning `git` for linked worktrees.
pub(crate) fn verify_dir_identity(
    center: &Center,
    expected_root: &Path,
    gitdir: &Path,
    expected: &DirIdentity,
) -> bool {
    if !center.dir.is_dir() || gitdir.to_str().is_none() {
        return false;
    }
    if !matches!(read_dir_id(gitdir), Ok(Some(ref id)) if id == &expected.0) {
        return false;
    }
    let (Ok(common_real), Ok(gitdir_real)) = (
        fs::canonicalize(&center.git.common),
        fs::canonicalize(gitdir),
    ) else {
        return false;
    };
    let is_main = gitdir_real == common_real;
    if !is_main && !linked_belongs_to_center(gitdir, &gitdir_real, &common_real) {
        return false;
    }
    let Ok(Some((live_root, explicit_wt))) = derive_root_at(center, gitdir, is_main) else {
        return false;
    };
    if live_root.to_str().is_none() {
        return false;
    }
    let Ok(expected_root_real) = fs::canonicalize(expected_root) else {
        return false;
    };
    if !expected_root_real.is_dir() || !same_real_path(&live_root, &expected_root_real) {
        return false;
    }
    if !explicit_wt {
        let Some(target) = dot_git_target(&expected_root_real) else {
            return false;
        };
        if !same_real_path(&target, &gitdir_real) {
            return false;
        }
    }
    true
}

/// Whether `gitdir` itself is gone (removed/pruned by Git) or now carries a
/// different `aigit-dir-id`. Returns `false` while `gitdir` still exists on
/// disk with matching `id` (including temporarily moved/unmounted checkouts or
/// I/O errors), so transient unreachability never prunes `follow_dir`.
pub(crate) fn is_gitdir_gone(gitdir: &Path, id: &str) -> bool {
    match fs::metadata(gitdir) {
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Ok(m) if !m.is_dir() => true,
        Ok(_) => match read_dir_id(gitdir) {
            Ok(Some(found)) => found != id,
            Ok(None) => !gitdir.join("gitdir").exists() && !gitdir.join("HEAD").exists(),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

/// Resolve one scheduled ticket directly from its `gitdir` and `aigit-dir-id`
/// without scanning every worktree in the repository.
pub(crate) fn locate_ticket(center: &Center, gitdir: &Path, id: &str) -> Option<Worktree> {
    let Location::Live { root } = locate_gitdir_path(center, gitdir, Some(id)) else {
        return None;
    };
    let branch = branch_of(center, gitdir);
    Some(Worktree {
        root,
        gitdir: gitdir.to_path_buf(),
        branch,
    })
}

/// Discover existing identities for the CLI record schedule, including
/// temporarily missing roots whose registered Git directories are reachable.
pub(crate) fn record_candidates(center: &Center) -> Vec<(PathBuf, PathBuf, DirIdentity)> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for gitdir in registered_gitdirs(center) {
        let Some(id) = crate::workdir::tracked_identity(&gitdir) else {
            continue;
        };
        if !seen.insert(id.0.clone()) {
            duplicates.insert(id.0.clone());
        }
        let is_main = gitdir == center.git.common;
        let root = match derive_root_at(center, &gitdir, is_main) {
            Ok(Some((root, _))) => root,
            _ => gitdir.clone(),
        };
        candidates.push((root, gitdir, id));
    }
    candidates.retain(|(_, gitdir, id)| {
        if duplicates.contains(&id.0) {
            warn_unreachable_once(gitdir, &format!("{DIR_ID} 重复（{}），暂停自动核对", id.0));
            return false;
        }
        true
    });
    candidates
}

/// Never choose a winner for an ambiguous identity. Both automatic follow and
/// closing finished work must exclude every copy, including the first seen.
pub(crate) fn unique_tracked(center: &Center) -> Result<Vec<(Worktree, DirIdentity)>> {
    Ok(unique_tracked_status(center)?.0)
}

/// Like [`unique_tracked`], also returning `true` when any registered worktree
/// was unreachable, had an invalid/missing `aigit-dir-id`, or duplicated an id
/// (so an explicit calibration pass knows to rescan).
pub(crate) fn unique_tracked_status(
    center: &Center,
) -> Result<(Vec<(Worktree, DirIdentity)>, bool)> {
    let mut live = Vec::new();
    let mut has_issues = false;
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
            Location::Unreachable { why } => {
                has_issues = true;
                warn_unreachable_once(&gitdir, &why);
            }
        }
    }
    let mut dirs = Vec::with_capacity(live.len());
    for wt in live {
        match read_dir_id(&wt.gitdir) {
            Ok(Some(id)) => dirs.push((wt, DirIdentity(id))),
            Ok(None) => {}
            Err(e) => {
                has_issues = true;
                warn_unreachable_once(&wt.gitdir, &e.message);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for (_, id) in &dirs {
        if !seen.insert(&id.0) {
            duplicates.insert(id.0.clone());
        }
    }
    if !duplicates.is_empty() {
        has_issues = true;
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
    Ok((dirs, has_issues))
}
