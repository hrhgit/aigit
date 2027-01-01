//! Locate a repository and keep its already opened handle.
use super::Repository;
use std::path::Path;

/// Where a repository is: the three places as git prints them.
#[derive(Clone, Debug, PartialEq)]
pub struct Located {
    /// The top of the work tree. `None` inside a git directory, and in a
    /// repository without a work tree.
    pub top: Option<String>,
    /// The git directory of this work tree.
    pub gitdir: String,
    /// The git directory that all work trees share.
    pub common: String,
}

/// Variables which change where git looks for a repository.
const ODD_SEARCH: [&str; 2] = ["GIT_CEILING_DIRECTORIES", "GIT_DISCOVERY_ACROSS_FILESYSTEM"];

/// Where the repository around the directory `start` is: what
/// `git rev-parse --show-toplevel --absolute-git-dir --git-common-dir` says
/// there. `None`: git is asked (also when there is no repository).
pub fn locate(
    start: &Path,
    printed_path: impl Fn(&Path) -> Option<String>,
) -> Option<(Located, Repository)> {
    use gix::discover::repository::Path as Found;
    use gix::discover::upwards::{Options, TrustPolicy};
    crate::env::for_library()?;
    let start = std::fs::canonicalize(start).ok()?;
    if !start.is_dir() {
        return None;
    }
    // Git's search limits govern the ascent, never the starting directory.
    // Only ask Git to interpret them when discovery needs to climb.
    if ODD_SEARCH.iter().any(|k| std::env::var_os(k).is_some())
        && !start.join(".git").try_exists().ok()?
    {
        return None;
    }
    let options = Options {
        // Something on the way belongs to someone else: git decides (safe.directory).
        trust: TrustPolicy::Required(gix::sec::Trust::Full),
        ..Default::default()
    };
    let (found, _) = gix::discover::upwards_opts(&start, options).ok()?;
    let (top, gitdir, linked) = match found {
        Found::WorkTree(top) => {
            let gitdir = top.join(".git");
            (Some(top), gitdir, false)
        }
        Found::LinkedWorkTree { work_dir, git_dir } => (Some(work_dir), git_dir, true),
        Found::Repository(dir) => (None, dir, false),
    };
    let gitdir = std::fs::canonicalize(gitdir).ok()?;
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(text) => {
            let text = text.trim_end_matches(['\n', '\r']);
            std::fs::canonicalize(gitdir.join(text)).ok()?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !linked => gitdir.clone(),
        Err(_) => return None, // a submodule, or something that cannot be read
    };
    let lib = Repository::open_checked(&common)?;
    let bare = lib.bare()?;
    let top = match top {
        // Inside a git directory there is no work tree to speak of.
        Some(_) if start.starts_with(&gitdir) || start.starts_with(&common) => None,
        Some(top) => {
            let top = std::fs::canonicalize(top).ok()?;
            if !start.starts_with(&top) || (bare && !linked) {
                return None;
            }
            // A `.git` on the way up that is not this repository's: git may
            // stop at it with an error.
            let mut dir = start.as_path();
            while dir != top {
                if dir.join(".git").symlink_metadata().is_ok() {
                    return None;
                }
                dir = dir.parent()?;
            }
            Some(printed_path(&top)?)
        }
        None => None,
    };
    let at = Located {
        top,
        gitdir: printed_path(&gitdir)?,
        common: printed_path(&common)?,
    };
    Some((at, lib))
}
