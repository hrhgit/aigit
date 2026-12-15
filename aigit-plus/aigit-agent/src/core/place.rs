//! Where a hook runs: the work directory and the repository's data directory.
//! All git repository discovery, `packed-refs`, `reftable` ref resolution, and
//! path normalization delegate to `aigit_plugin_kit`.

use super::place_find::resolve_data;
use super::run::{git_at, git_code_at};
use aigit_plugin_kit::fsutil as kit_fsutil;
use aigit_plugin_kit::git::{self as kit_git, RepoDirs};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

pub use aigit_plugin_kit::fsutil::same_dir;

/// A work directory of a repository that has an aigit center.
#[derive(Clone, Debug)]
pub struct Place {
    /// The work directory's top level, as git gives it (or `common` for bare repos).
    pub root: PathBuf,
    /// The directory the hook or CLI said the session is in.
    pub cwd: PathBuf,
    /// The worktree's own git directory (`.git` or `.git/worktrees/<name>`).
    pub gitdir: PathBuf,
    /// The repository's git common directory.
    pub common: PathBuf,
    /// Whether `root` is a real git worktree (`false` only for bare repos).
    has_worktree: bool,
    /// The center's data directory (always `<common>/aigit`).
    data_dir: PathBuf,
    /// Cached `(worktree_root, branch_name)` for `aigit.main` so repeated
    /// checks inside one hook call never re-spawn `git worktree list` (M-24).
    main_checkout: OnceCell<Option<(PathBuf, String)>>,
}

impl Place {
    /// The work directory around `cwd`, honoring `GIT_DIR`/`GIT_WORK_TREE`/
    /// `GIT_COMMON_DIR` when set, when it belongs to an aigit center.
    pub fn locate(cwd: &Path) -> Option<Place> {
        Self::locate_with_env(cwd, true)
    }

    /// The work directory around an explicit directory `dir`, ignoring ambient
    /// `GIT_DIR`/`GIT_WORK_TREE` variables from the caller's environment.
    pub fn locate_at(dir: &Path) -> Option<Place> {
        Self::locate_with_env(dir, false)
    }

    fn locate_with_env(cwd: &Path, keep_env: bool) -> Option<Place> {
        if !cwd.is_dir() {
            return None;
        }
        let dirs = kit_git::discover_dirs(cwd, keep_env).ok()?;
        let root = dirs.worktree?;
        let data_dir = resolve_data(&dirs.common_dir)?;
        Some(Place {
            root,
            cwd: cwd.to_path_buf(),
            gitdir: dirs.git_dir,
            common: dirs.common_dir,
            has_worktree: true,
            data_dir,
            main_checkout: OnceCell::new(),
        })
    }

    /// The same for commands about the whole repository (`status`,
    /// `wake-token`, `install`, `on-event`): also recognizes being inside the
    /// `.git` common directory directly without spawning `git rev-parse`.
    pub fn locate_repo(cwd: &Path) -> Option<Place> {
        Self::locate_repo_with_env(cwd, true)
    }

    /// Like [`Self::locate_repo`], targeting an explicit directory `dir` while
    /// ignoring ambient `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR` variables.
    pub fn locate_repo_at(dir: &Path) -> Option<Place> {
        Self::locate_repo_with_env(dir, false)
    }

    fn locate_repo_with_env(cwd: &Path, keep_env: bool) -> Option<Place> {
        if !cwd.is_dir() {
            return None;
        }
        let dirs = kit_git::discover_dirs(cwd, keep_env).ok()?;
        let data_dir = resolve_data(&dirs.common_dir)?;
        let (root, has_worktree) = match dirs.worktree {
            Some(wt) => (wt, true),
            None => {
                let main_tree = dirs.common_dir.parent().filter(|top| {
                    dirs.common_dir.file_name().is_some_and(|n| n == ".git") && top.is_dir()
                });
                match main_tree {
                    Some(top) => (kit_git::normalize_repo_path(top.to_path_buf()), true),
                    None => (dirs.common_dir.clone(), false),
                }
            }
        };
        Some(Place {
            root,
            cwd: cwd.to_path_buf(),
            gitdir: dirs.git_dir,
            common: dirs.common_dir,
            has_worktree,
            data_dir,
            main_checkout: OnceCell::new(),
        })
    }

    /// Discovered [`RepoDirs`] for running subsequent git commands with explicit
    /// `--git-dir` (and `--work-tree` when present).
    pub fn repo_dirs(&self) -> RepoDirs {
        RepoDirs {
            worktree: self.has_worktree.then(|| self.root.clone()),
            git_dir: self.gitdir.clone(),
            common_dir: self.common.clone(),
        }
    }

    /// Run `git` explicitly targeting this place (`--git-dir` / `--work-tree`).
    pub fn git(&self, args: &[&str]) -> Result<String, String> {
        git_at(&self.repo_dirs(), args)
    }

    /// Run `git` explicitly targeting this place, returning exit code `0 | 1` and stdout.
    pub fn git_code(&self, args: &[&str]) -> Result<(i32, String), String> {
        git_code_at(&self.repo_dirs(), args)
    }

    /// Whether `anc` is an ancestor of (or equal to) `desc`.
    pub fn is_ancestor(&self, anc: &str, desc: &str) -> bool {
        anc == desc
            || self
                .git_code(&["merge-base", "--is-ancestor", anc, desc])
                .is_ok_and(|(code, _)| code == 0)
    }

    /// Whether `commit`'s tree SHA equals `tree`.
    pub fn tree_equals(&self, commit: &str, tree: &str) -> bool {
        let expr = format!("{commit}^{{tree}}");
        self.git(&["rev-parse", "--verify", "--quiet", &expr])
            .ok()
            .is_some_and(|out| out.trim() == tree)
    }

    /// Whether commits `a` and `b` have the same tree SHA.
    pub fn same_tree(&self, a: &str, b: &str) -> bool {
        let ta = format!("{a}^{{tree}}");
        let tb = format!("{b}^{{tree}}");
        let Ok(out) = self.git(&["rev-parse", &ta, &tb]) else {
            return false;
        };
        let mut lines = out.lines();
        matches!((lines.next(), lines.next(), lines.next()), (Some(x), Some(y), None) if x == y)
    }

    /// The center's data directory (`<common>/aigit`).
    pub fn data(&self) -> PathBuf {
        self.data_dir.clone()
    }

    /// Persistent work-directory identity stored locally at `<gitdir>/aigit-dir-id`.
    pub fn dir_id(&self) -> Option<String> {
        std::fs::read_to_string(self.gitdir.join("aigit-dir-id"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Whether git has an in-progress operation in this worktree (shared 7-item
    /// list in `aigit_plugin_kit::git::GIT_BUSY_MARKERS`).
    pub fn git_busy(&self) -> bool {
        kit_git::git_busy(&self.gitdir).is_some()
    }

    /// Read this work directory's `HEAD` commit via kit's `resolve_ref_fast`:
    /// zero-subprocess on `files` backend, automatic `git rev-parse` fallback on
    /// `reftable` repositories.
    pub fn head_fast(&self) -> Option<String> {
        kit_git::resolve_ref_fast(&self.gitdir, &self.common, "HEAD")
    }

    /// Read `refs/aigit/main` via kit's `resolve_ref_fast`: zero-subprocess on
    /// `files` backend, automatic `git rev-parse` fallback on `reftable`
    /// repositories.
    pub fn main_fast(&self) -> Option<String> {
        kit_git::resolve_ref_fast(&self.gitdir, &self.common, kit_git::MAIN_REF)
    }

    /// An absolute form of a path the host gave (absolute, or relative to
    /// the session's directory).
    pub fn absolute(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    /// The path relative to the work directory, with `/` between parts.
    /// `None` for paths outside it (or inside `.git`).
    pub fn relative(&self, path: &Path) -> Option<String> {
        relative_to(&self.root, &self.absolute(path))
    }

    /// Locate the worktree that currently has the repository's `aigit.main`
    /// branch checked out, returning `(worktree_root, branch_name)`. Cached
    /// per [`Place`] instance.
    pub fn main_checkout(&self) -> Option<(PathBuf, String)> {
        self.main_checkout
            .get_or_init(|| main_checkout_for(self))
            .clone()
    }

    /// Seed the cached `main_checkout` result when another [`Place`] in the
    /// same repository already queried it.
    pub fn seed_main_checkout(&self, value: Option<(PathBuf, String)>) {
        let _ = self.main_checkout.set(value);
    }

    #[cfg(test)]
    pub(crate) fn dummy(root: PathBuf) -> Place {
        let gitdir = root.join(".git");
        let data_dir = gitdir.join("aigit");
        Place {
            cwd: root.clone(),
            common: gitdir.clone(),
            root,
            gitdir,
            has_worktree: true,
            data_dir,
            main_checkout: OnceCell::new(),
        }
    }
}

/// The path relative to `root` (with `/` separators), excluding `.git` itself
/// and paths outside `root`. Resolves symlinks before collapsing `..` via
/// `kit::fsutil::normalize_path`.
pub fn relative_to(root: &Path, abs_path: &Path) -> Option<String> {
    let real_root = kit_fsutil::normalize_path(root);
    let real_abs = kit_fsutil::normalize_path(abs_path);
    let rel = real_abs.strip_prefix(&real_root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() || parts[0] == ".git" {
        return None;
    }
    Some(parts.join("/"))
}

/// Whether `abs_path` is inside (or equal to) `dir` after symlink-aware path
/// normalization (`kit::fsutil::normalize_path`).
pub fn is_within(abs_path: &Path, dir: &Path) -> bool {
    kit_fsutil::normalize_path(abs_path).starts_with(kit_fsutil::normalize_path(dir))
}

fn main_checkout_for(place: &Place) -> Option<(PathBuf, String)> {
    let branch = place
        .git(&["config", "--get", "aigit.main"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "main".to_string());
    let wanted = format!("refs/heads/{branch}");
    let listed = place.git(&["worktree", "list", "--porcelain", "-z"]).ok()?;
    for group in listed.split("\0\0") {
        let mut wt: Option<&str> = None;
        let mut head_branch: Option<&str> = None;
        let mut bare = false;
        for line in group.split('\0') {
            if let Some(p) = line.strip_prefix("worktree ") {
                wt = Some(p);
            } else if let Some(b) = line.strip_prefix("branch ") {
                head_branch = Some(b);
            } else if line == "bare" {
                bare = true;
            }
        }
        if !bare && head_branch == Some(wanted.as_str()) {
            return wt.map(|p| (PathBuf::from(p), branch));
        }
    }
    None
}
