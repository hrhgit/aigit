//! Zero-subprocess repository / center discovery and loose/packed ref resolution,
//! split from `place.rs` so each module stays concise and focused.

use super::run::{MAIN_REF, git};
use crate::platform;
use std::path::{Path, PathBuf};

/// What looking for the repository without git found.
pub(super) enum Found {
    /// The work directory's top level, its git directory, and the git common directory.
    Here(PathBuf, PathBuf, PathBuf),
    /// No repository around: git finds none either.
    Nothing,
    /// Something git decides better: settings that move the repository, a
    /// bare one, an odd `.git`.
    AskGit,
}

/// Normalize a path returned by `git rev-parse` identically to `Found::Here`
/// (`canonicalize()` + `platform::git_printed_path()`), so both discovery paths
/// always compute the same `state::key` (L-06).
pub(super) fn normalize_git_path(path: PathBuf) -> PathBuf {
    path.canonicalize()
        .ok()
        .and_then(|p| platform::git_printed_path(&p))
        .unwrap_or(path)
}

/// The repository around `cwd`, found as `git rev-parse --show-toplevel
/// --git-common-dir` finds it in the usual cases, without starting a git:
/// a hook runs at every step, and a git costs more than the rest of it.
pub(super) fn find(cwd: &Path) -> Found {
    const MOVES: &str = "GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_CEILING_DIRECTORIES
        GIT_DISCOVERY_ACROSS_FILESYSTEM GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT";
    if MOVES
        .split_whitespace()
        .any(|k| std::env::var_os(k).is_some())
    {
        return Found::AskGit;
    }
    let Ok(raw_start) = cwd.canonicalize() else {
        return Found::AskGit;
    };
    let Some(start) = platform::git_printed_path(&raw_start) else {
        return Found::AskGit;
    };
    for dir in start.ancestors() {
        let dot = dir.join(".git");
        let gitdir = match dot.symlink_metadata() {
            Ok(meta) if meta.is_dir() => dot,
            Ok(meta) if meta.is_file() => {
                let Ok(text) = std::fs::read_to_string(&dot) else {
                    return Found::AskGit;
                };
                match text.strip_prefix("gitdir: ") {
                    Some(path) => dir.join(path.trim_end_matches(['\n', '\r'])),
                    None => return Found::AskGit,
                }
            }
            Ok(_) => return Found::AskGit,
            // Inside a git directory, or in a bare repository.
            Err(_) if dir.join("HEAD").is_file() && dir.join("objects").is_dir() => {
                return Found::AskGit;
            }
            Err(_) => continue,
        };
        return here(dir, &gitdir).unwrap_or(Found::AskGit);
    }
    Found::Nothing
}

/// The repository with the work tree `dir` and the git directory `gitdir`.
/// `None`: not one to answer for without git.
fn here(dir: &Path, gitdir: &Path) -> Option<Found> {
    if !gitdir.join("HEAD").is_file() || gitdir.join("config.worktree").exists() {
        return None;
    }
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(text) => gitdir.join(text.trim_end_matches(['\n', '\r'])),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => gitdir.to_path_buf(),
        Err(_) => return None,
    };
    let common = common.canonicalize().ok()?;
    let common = platform::git_printed_path(&common)?;
    // The work tree set to be somewhere else (`core.worktree`).
    let config = std::fs::read_to_string(common.join("config")).ok()?;
    let moved = config.lines().any(|line| {
        let key = line.split('=').next().unwrap_or("").trim();
        key.eq_ignore_ascii_case("worktree")
    });
    if moved {
        return None;
    }
    let gitdir = gitdir.canonicalize().ok()?;
    let gitdir = platform::git_printed_path(&gitdir)?;
    Some(Found::Here(dir.to_path_buf(), gitdir, common))
}

/// Resolve a git ref (`HEAD` or `refs/...`) to a full hex object id without
/// starting `git`. Checks worktree-local loose refs, common loose refs, and
/// `packed-refs`.
pub(super) fn resolve_ref(gitdir: &Path, common: &Path, name: &str, depth: u8) -> Option<String> {
    if depth == 0 {
        return None;
    }
    let raw = std::fs::read_to_string(gitdir.join(name))
        .or_else(|_| std::fs::read_to_string(common.join(name)))
        .ok();
    if let Some(raw) = raw {
        let trimmed = raw.trim();
        if let Some(target) = trimmed.strip_prefix("ref:") {
            return resolve_ref(gitdir, common, target.trim(), depth - 1);
        }
        return is_oid(trimmed).then(|| trimmed.to_string());
    }
    let packed = std::fs::read_to_string(common.join("packed-refs")).ok()?;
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

fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Resolve the aigit data directory without probing kernel-internal SQLite files:
/// honor `AIGIT_DIR` only when it belongs to `common` (avoiding cross-repo leaks
/// from hook subprocesses) and points to an initialized center; otherwise check
/// the public data directory (`<common>/aigit`) and public center markers
/// (`hooks/` or `refs/aigit/main`).
pub(super) fn resolve_data(common: &Path) -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("AIGIT_DIR").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_dir);
        if path.is_dir() && belongs_to_common(&path, common) && is_initialized_center(&path, common)
        {
            return Some(path);
        }
    }
    let path = common.join("aigit");
    (path.is_dir() && is_initialized_center(&path, common)).then_some(path)
}

fn belongs_to_common(path: &Path, common: &Path) -> bool {
    let (Ok(real_path), Ok(real_common)) = (path.canonicalize(), common.canonicalize()) else {
        return false;
    };
    real_path.starts_with(&real_common)
}

fn is_initialized_center(data: &Path, common: &Path) -> bool {
    data.join("hooks").is_dir() || has_main_ref(common)
}

fn has_main_ref(common: &Path) -> bool {
    if common.join(MAIN_REF).is_file() {
        return true;
    }
    if std::fs::read_to_string(common.join("packed-refs")).is_ok_and(|text| {
        text.lines().any(|line| {
            !line.starts_with('#')
                && !line.starts_with('^')
                && line.split_whitespace().nth(1) == Some(MAIN_REF)
        })
    }) {
        return true;
    }
    if common.join("reftable").is_dir() {
        return git(common, &["show-ref", "--verify", "--quiet", MAIN_REF]).is_ok();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_fast_resolves_loose_detached_and_packed_refs() {
        use std::fs;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "aigit-agent-headfast-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let common = root.join(".git");
        let wt_git = common.join("worktrees/w1");
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        fs::create_dir_all(&wt_git).unwrap();

        let oid1 = "1111111111111111111111111111111111111111";
        let oid2 = "2222222222222222222222222222222222222222";
        let oid3 = "3333333333333333333333333333333333333333";

        fs::create_dir_all(common.join("refs/heads/aigit")).unwrap();
        fs::write(common.join("refs/heads/aigit/w1"), format!("{oid1}\n")).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/aigit/w1\n").unwrap();
        assert_eq!(
            resolve_ref(&wt_git, &common, "HEAD", 8).as_deref(),
            Some(oid1)
        );

        fs::remove_file(common.join("refs/heads/aigit/w1")).unwrap();
        fs::write(
            common.join("packed-refs"),
            format!("# pack-refs with: peeled\n{oid2} refs/heads/aigit/w1\n"),
        )
        .unwrap();
        assert_eq!(
            resolve_ref(&wt_git, &common, "HEAD", 8).as_deref(),
            Some(oid2)
        );

        fs::write(wt_git.join("HEAD"), format!("{oid3}\n")).unwrap();
        assert_eq!(
            resolve_ref(&wt_git, &common, "HEAD", 8).as_deref(),
            Some(oid3)
        );

        let _ = fs::remove_dir_all(&root);
    }
}
