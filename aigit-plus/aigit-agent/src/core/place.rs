//! Where a hook runs: the work directory, the repository's data directory,
//! and what kind of place (directory, code / test / doc) a file is in.

use super::run::{MAIN_REF, git};
use crate::platform;
use std::path::{Component, Path, PathBuf};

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
    /// The center's data directory (`AIGIT_DIR` if set, else `<common>/aigit`).
    data_dir: PathBuf,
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
                    PathBuf::from(lines.next()?),
                    PathBuf::from(lines.next()?),
                    PathBuf::from(lines.next()?),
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
        let gitdir = PathBuf::from(lines.next()?);
        let common = PathBuf::from(lines.next()?);
        if lines.next()? != "true" {
            return None;
        }
        let data_dir = resolve_data(&common)?;
        let main_tree = common
            .parent()
            .filter(|top| common.file_name().is_some_and(|n| n == ".git") && top.is_dir());
        let root = main_tree.map_or_else(|| common.clone(), Path::to_path_buf);
        Some(Place {
            root,
            cwd: cwd.to_path_buf(),
            gitdir,
            common,
            data_dir,
        })
    }

    /// The center's data directory (`AIGIT_DIR` or `.git/aigit`).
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
    /// branch checked out, returning `(worktree_root, branch_name)`.
    pub fn main_checkout(&self) -> Option<(PathBuf, String)> {
        main_checkout_of(&self.root)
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

/// What looking for the repository without git found.
enum Found {
    /// The work directory's top level, its git directory, and the git common directory.
    Here(PathBuf, PathBuf, PathBuf),
    /// No repository around: git finds none either.
    Nothing,
    /// Something git decides better: settings that move the repository, a
    /// bare one, an odd `.git`.
    AskGit,
}

/// The repository around `cwd`, found as `git rev-parse --show-toplevel
/// --git-common-dir` finds it in the usual cases, without starting a git:
/// a hook runs at every step, and a git costs more than the rest of it.
fn find(cwd: &Path) -> Found {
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
fn resolve_ref(gitdir: &Path, common: &Path, name: &str, depth: u8) -> Option<String> {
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
fn resolve_data(common: &Path) -> Option<PathBuf> {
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

/// What a file is, for telling when the agent moves on to a new place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Code,
    Test,
    Doc,
}

/// The kind of a work-directory-relative path.
pub fn kind(rel: &str) -> Kind {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let (dirs, name) = parts.split_at(parts.len().saturating_sub(1));
    let name = name.first().copied().unwrap_or("");
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let test_dir = |d: &&str| matches!(*d, "test" | "tests" | "__tests__" | "spec" | "specs");
    let stem = name.split('.').next().unwrap_or("");
    let test_name = stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || name.contains(".test.")
        || name.contains(".spec.");
    if dirs.iter().any(test_dir) || test_name {
        return Kind::Test;
    }
    let doc_dir = |d: &&str| matches!(*d, "doc" | "docs");
    let doc_ext = matches!(ext, "md" | "markdown" | "rst" | "adoc" | "txt");
    if dirs.iter().any(doc_dir) || doc_ext {
        return Kind::Doc;
    }
    Kind::Code
}

/// The directory part of a work-directory-relative path (`""` at the top).
pub fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// One directory is the other, or above it, by path parts (`src/a` is not
/// above `src/ab`). The top (`""`) is above every directory.
fn related(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| {
        outer.is_empty()
            || inner == outer
            || inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    within(a, b) || within(b, a)
}

/// Writing `rel` starts a new place, compared with the files written since
/// the last landing: a directory unrelated to all of theirs (not the same,
/// not above, not below), or a kind (code, doc) none of them is. Tests are
/// left out on both sides: writing code and then its tests (or the other way
/// round) is one piece of work.
pub fn is_new_place(batch: &[String], rel: &str) -> bool {
    if kind(rel) == Kind::Test || batch.iter().any(|f| f == rel) {
        return false;
    }
    let others: Vec<&String> = batch.iter().filter(|f| kind(f) != Kind::Test).collect();
    if others.is_empty() {
        return false;
    }
    let dir = parent(rel);
    let new_dir = !others.iter().any(|f| related(parent(f), dir));
    let new_kind = !others.iter().any(|f| kind(f) == kind(rel));
    new_dir || new_kind
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("src/a.rs"), Kind::Code);
        assert_eq!(kind("tests/a.rs"), Kind::Test);
        assert_eq!(kind("pkg/a_test.go"), Kind::Test);
        assert_eq!(kind("web/a.test.ts"), Kind::Test);
        assert_eq!(kind("py/test_a.py"), Kind::Test);
        assert_eq!(kind("docs/a.rs"), Kind::Doc);
        assert_eq!(kind("README.md"), Kind::Doc);
    }

    #[test]
    fn new_places() {
        let batch = vec!["src/a.rs".to_string()];
        assert!(!is_new_place(&[], "src/a.rs"));
        assert!(!is_new_place(&batch, "src/b.rs"));
        assert!(!is_new_place(&batch, "src/core/b.rs"));
        assert!(is_new_place(&batch, "README.md"));
    }

    #[test]
    fn directories_above_or_below_are_one_place() {
        let one = |f: &str| vec![f.to_string()];
        assert!(!is_new_place(
            &one("textkit/cli.py"),
            "textkit/ops/strings.py"
        ));
        assert!(!is_new_place(
            &one("textkit/ops/strings.py"),
            "textkit/cli.py"
        ));
        // By path parts, not by text: `src/a` is not above `src/ab`.
        assert!(is_new_place(&one("src/a/x.rs"), "src/ab/y.rs"));
        assert!(is_new_place(&one("src/a/x.rs"), "lib/y.rs"));
        // The top is above every directory.
        assert!(!is_new_place(&one("setup.py"), "pkg/a.py"));
        assert!(!is_new_place(&one("pkg/a.py"), "setup.py"));
    }

    #[test]
    fn tests_are_not_a_new_place() {
        let code = vec!["src/a.rs".to_string()];
        // Code, then its tests: not a new place, in any directory.
        assert!(!is_new_place(&code, "src/a_test.rs"));
        assert!(!is_new_place(&code, "tests/test_a.py"));
        // Tests first, then the code: nothing but tests to compare with.
        let tests = vec!["tests/test_a.py".to_string()];
        assert!(!is_new_place(&tests, "pkg/a.py"));
        assert!(!is_new_place(&tests, "docs/a.md"));
        // Code and tests, then code elsewhere: compared with the code only.
        let both = vec!["pkg/a.py".to_string(), "tests/test_a.py".to_string()];
        assert!(!is_new_place(&both, "pkg/b.py"));
        assert!(!is_new_place(&both, "tests/b.py"));
        assert!(is_new_place(&both, "lib/b.py"));
        assert!(is_new_place(&both, "pkg/README.md"));
    }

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

        // 1. Loose branch ref in common dir, pointed to by worktree HEAD.
        fs::create_dir_all(common.join("refs/heads/aigit")).unwrap();
        fs::write(common.join("refs/heads/aigit/w1"), format!("{oid1}\n")).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/aigit/w1\n").unwrap();
        assert_eq!(
            resolve_ref(&wt_git, &common, "HEAD", 8).as_deref(),
            Some(oid1)
        );

        // 2. Packed ref fallback when loose ref file is absent.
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

        // 3. Detached HEAD.
        fs::write(wt_git.join("HEAD"), format!("{oid3}\n")).unwrap();
        assert_eq!(
            resolve_ref(&wt_git, &common, "HEAD", 8).as_deref(),
            Some(oid3)
        );

        let _ = fs::remove_dir_all(&root);
    }
}
