//! Where a hook runs: the work directory and the repository's data directory.

use super::place_find::{Found, find, normalize_git_path, resolve_data, resolve_ref};
use super::run::git;
use std::cell::OnceCell;
use std::path::{Component, Path, PathBuf};

pub use aigit_plugin_kit::fsutil::same_dir;

/// A work directory of a repository that has an aigit center.
#[derive(Clone, Debug)]
pub struct Place {
    /// The work directory's top level, as git gives it.
    pub root: PathBuf,
    /// The directory the hook said the session is in.
    pub cwd: PathBuf,
    /// The worktree's own git directory (`.git` or `.git/worktrees/<name>`).
    pub gitdir: PathBuf,
    /// The repository's git common directory.
    pub common: PathBuf,
    /// The center's data directory (always `<common>/aigit`).
    data_dir: PathBuf,
    /// Cached `(worktree_root, branch_name)` for `aigit.main` so repeated
    /// checks inside one hook call never re-spawn `git worktree list` (M-24).
    main_checkout: OnceCell<Option<(PathBuf, String)>>,
}

impl Place {
    /// The work directory around `cwd`, when it belongs to a repository with
    /// an aigit center. Anything else is not ours to look after.
    pub fn locate(cwd: &Path) -> Option<Place> {
        if !cwd.is_dir() {
            return None;
        }
        let (root, gitdir, common) = match find(cwd) {
            Found::Here(root, gitdir, common) => (root, gitdir, common),
            Found::Nothing => return None,
            Found::AskGit => {
                let out = git(
                    cwd,
                    &[
                        "rev-parse",
                        "--path-format=absolute",
                        "--show-toplevel",
                        "--git-dir",
                        "--git-common-dir",
                    ],
                )
                .ok()?;
                let mut lines = out.lines();
                (
                    normalize_git_path(PathBuf::from(lines.next()?)),
                    normalize_git_path(PathBuf::from(lines.next()?)),
                    normalize_git_path(PathBuf::from(lines.next()?)),
                )
            }
        };
        let data_dir = resolve_data(&common)?;
        Some(Place {
            root,
            cwd: cwd.to_path_buf(),
            gitdir,
            common,
            data_dir,
            main_checkout: OnceCell::new(),
        })
    }

    /// The same for commands about the whole repository (`status`,
    /// `wake-token`, `install`): also inside the git directory, where aigit
    /// runs `on-event` and git runs its hooks. There the work directory is
    /// the main work tree, or the git directory itself in a bare repository.
    pub fn locate_repo(cwd: &Path) -> Option<Place> {
        if let Some(place) = Place::locate(cwd) {
            return Some(place);
        }
        if !cwd.is_dir() {
            return None;
        }
        let out = git(
            cwd,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
                "--is-inside-git-dir",
            ],
        )
        .ok()?;
        let mut lines = out.lines();
        let gitdir = normalize_git_path(PathBuf::from(lines.next()?));
        let common = normalize_git_path(PathBuf::from(lines.next()?));
        if lines.next()? != "true" {
            return None;
        }
        let data_dir = resolve_data(&common)?;
        let main_tree = common
            .parent()
            .filter(|top| common.file_name().is_some_and(|n| n == ".git") && top.is_dir());
        let root = normalize_git_path(main_tree.map_or_else(|| common.clone(), Path::to_path_buf));
        Some(Place {
            root,
            cwd: cwd.to_path_buf(),
            gitdir,
            common,
            data_dir,
            main_checkout: OnceCell::new(),
        })
    }

    /// The center's data directory (`<common>/aigit`).
    pub fn data(&self) -> PathBuf {
        self.data_dir.clone()
    }

    /// Read this work directory's `HEAD` commit directly from `.git` without
    /// spawning `git`. Returns `None` on unborn branches or non-files backends.
    pub fn head_fast(&self) -> Option<String> {
        resolve_ref(&self.gitdir, &self.common, "HEAD", 8)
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
            .get_or_init(|| main_checkout_of(&self.root))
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
            data_dir,
            main_checkout: OnceCell::new(),
        }
    }
}

/// The path relative to `root` (with `/` separators), excluding `.git` itself
/// and paths outside `root`.
pub fn relative_to(root: &Path, abs_path: &Path) -> Option<String> {
    let abs = lexical(abs_path);
    let root_lex = lexical(root);
    let rel = abs
        .strip_prefix(&root_lex)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let real_root = root.canonicalize().ok()?;
            let real = real_path(&abs)?;
            real.strip_prefix(&real_root).ok().map(Path::to_path_buf)
        })?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() || parts[0] == ".git" {
        return None;
    }
    Some(parts.join("/"))
}

/// Whether `abs_path` is inside (or equal to) `dir` (lexically or after
/// resolving symlinks).
pub fn is_within(abs_path: &Path, dir: &Path) -> bool {
    let abs = lexical(abs_path);
    let dir_lex = lexical(dir);
    if abs.starts_with(&dir_lex) {
        return true;
    }
    let (Ok(real_dir), Some(real_abs)) = (dir.canonicalize(), real_path(&abs)) else {
        return false;
    };
    real_abs.starts_with(&real_dir)
}

/// Find the worktree checked out on `aigit.main` (default `main`) for the
/// repository containing `repo_dir`.
pub fn main_checkout_of(repo_dir: &Path) -> Option<(PathBuf, String)> {
    let branch = git(repo_dir, &["config", "--get", "aigit.main"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "main".to_string());
    let wanted = format!("refs/heads/{branch}");
    let listed = git(repo_dir, &["worktree", "list", "--porcelain", "-z"]).ok()?;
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

/// `.` and `..` taken out without touching the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The real path of a file that may not exist yet: its nearest existing
/// ancestor resolved, the rest appended.
fn real_path(path: &Path) -> Option<PathBuf> {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        rest.push(at.file_name()?.to_os_string());
        at = at.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_dir_distinguishes_nested_worktree_from_parent() {
        let root = std::env::temp_dir().join(format!("aigit-agent-samedir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let nested = root.join(".claude/worktrees/agent-1");
        std::fs::create_dir_all(&nested).unwrap();

        assert!(same_dir(&root, &root.join(".")));
        assert!(same_dir(&nested, &nested));
        assert!(!same_dir(&nested, &root));
        assert!(!same_dir(&root, &nested));

        #[cfg(unix)]
        {
            let link = root.join("wt-link");
            std::os::unix::fs::symlink(&nested, &link).unwrap();
            assert_eq!(normalize_git_path(link), normalize_git_path(nested.clone()));
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
