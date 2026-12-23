//! Answers from a git library inside this process.
//!
//! Starting a git costs a few milliseconds on Linux and tens on Windows, and
//! one command asks dozens of small questions. The ones here are answered by
//! gitoxide, without starting anything. The git program stays the reference:
//! whatever the library is not sure of (a repository it does not open, an
//! error, a name that is not there, anything unusual) is `None` here, and the
//! caller starts a git for it as before. Files in the work tree and merges
//! are never touched from here; an index is only read, to store its tree
//! (`tree.rs`).
mod config;
mod edit_tree;
mod history;
mod query;
mod read;
mod tree;
mod write;

use crate::git::{Located, is_id};
use crate::platform::printed_path;
use gix::objs::Kind;
use gix::refs::FullName;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Inside {
    pub(super) repo: gix::Repository,
}

/// Things in the environment that change what git reads, which the library
/// does not follow in the same way. With any of them set, git is asked.
const ODD_ENVIRONMENT: [&str; 10] = [
    "AIGIT_NO_LIB", // tests: everything must also work with the library off
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REPLACE_REF_BASE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
];

/// More of them, which change where git looks for a repository.
const ODD_SEARCH: [&str; 2] = ["GIT_CEILING_DIRECTORIES", "GIT_DISCOVERY_ACROSS_FILESYSTEM"];

fn any_set(keys: &[&str]) -> bool {
    keys.iter().any(|k| std::env::var_os(k).is_some())
}

/// Where the repository around the directory `start` is: what
/// `git rev-parse --show-toplevel --absolute-git-dir --git-common-dir` says
/// there. `None`: git is asked (also when there is no repository).
pub(crate) fn locate(start: &Path) -> Option<(Located, Inside)> {
    use gix::discover::repository::Path as Found;
    use gix::discover::upwards::{Options, TrustPolicy};
    if any_set(&ODD_ENVIRONMENT) {
        return None;
    }
    let start = std::fs::canonicalize(start).ok()?;
    if !start.is_dir() {
        return None;
    }
    // Git's search limits govern the ascent, never the starting directory.
    // Only ask Git to interpret them when discovery needs to climb.
    if any_set(&ODD_SEARCH) && !start.join(".git").try_exists().ok()? {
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
    let lib = Inside::open(&common)?;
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

impl Inside {
    /// Open the git directory `dir` (the shared one, or a work tree's own).
    pub(crate) fn open(dir: &Path) -> Option<Inside> {
        if any_set(&ODD_ENVIRONMENT) {
            return None;
        }
        // Not the variables that point a git somewhere else (the work tree,
        // the index): `Git` takes those away from the gits it starts, too.
        let options = gix::open::Options::default()
            .clone_without_trust()
            .open_path_as_is(true)
            // A repository that belongs to someone else: git decides (safe.directory).
            .bail_if_untrusted(true)
            // What is recorded is what the objects say (see `Git::command`).
            .config_overrides(["core.useReplaceRefs=false"]);
        let mut repo = gix::open_opts(dir, options).ok()?;
        let set = |key: &str| repo.config_snapshot().string(key);
        let plain = repo.object_hash() == gix::hash::Kind::Sha1
            && set("extensions.refStorage").is_none_or(|kind| kind.eq_ignore_ascii_case(b"files"))
            // The work tree is not where the git directory says it is.
            && set("core.worktree").is_none()
            && !repo.common_dir().join("info").join("grafts").exists()
            && !repo.common_dir().join("shallow").exists();
        if !plain {
            return None;
        }
        repo.object_cache_size_if_unset(4 * 1024 * 1024);
        Some(Inside { repo })
    }

    /// Direct read of a shared loose ref file `<common_dir>/<name>` without
    /// refreshing `packed-refs`: in git's `files` backend a loose ref always
    /// shadows `packed-refs`. Returns `None` when the ref is absent, symbolic,
    /// symlinked, per-worktree, or anything unusual (caller falls back to
    /// `fresh()` + `gix`).
    pub(super) fn loose_ref_id(&self, name: &str) -> Option<gix::ObjectId> {
        if !name.starts_with("refs/")
            || name.starts_with("refs/bisect/")
            || name.starts_with("refs/worktree/")
            || name.starts_with("refs/rewritten/")
            || name.contains(['\\', '\0'])
            || FullName::try_from(name).is_err()
        {
            return None;
        }
        let mut path = self.repo.common_dir().to_path_buf();
        for part in name.split('/') {
            path.push(part);
        }
        // Symlinks (e.g. `core.preferSymlinkRefs`) and directories fall back to `gix`.
        if !std::fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let trimmed = text.trim_end_matches(['\n', '\r']);
        if trimmed.len() != 40 || !is_id(trimmed) {
            return None;
        }
        gix::ObjectId::from_hex(trimmed.as_bytes()).ok()
    }

    /// The `kind` of object `name` leads to: `name` is an id, or a full ref name.
    pub(super) fn find(&self, name: &str, kind: Kind) -> Option<gix::Object<'_>> {
        let id = if is_id(name) {
            gix::ObjectId::from_hex(name.as_bytes()).ok()?
        } else if let Some(id) = self.loose_ref_id(name) {
            id
        } else {
            self.fresh()?;
            let mut named = self.repo.try_find_reference(name).ok()??;
            if named.name().as_bstr() != name {
                return None; // found under another name by git's guessing rules
            }
            named.peel_to_id().ok()?.detach()
        };
        self.repo.try_find_object(id).ok()??.peel_to_kind(kind).ok()
    }

    /// The id, if it is the full id of a commit.
    pub(super) fn commit(&self, id: &str) -> Option<gix::ObjectId> {
        self.object(id, Kind::Commit)
    }

    /// The id, if it is the full id of an object of this kind.
    pub(super) fn object(&self, id: &str, kind: Kind) -> Option<gix::ObjectId> {
        if !is_id(id) {
            return None;
        }
        let id = gix::ObjectId::from_hex(id.as_bytes()).ok()?;
        let header = self.repo.try_find_header(id).ok()??;
        (header.kind() == kind).then_some(id)
    }

    /// The list of packed refs as it is on disk now: it is read again every
    /// time. The library would keep the one it has for as long as the file's
    /// time stamp stays the same, and two changes can fall on one time stamp.
    /// When `packed-refs` has been deleted since it was cached, refresh via
    /// `cached_packed_buffer` so the stale buffer is dropped.
    pub(super) fn fresh(&self) -> Option<()> {
        if self.repo.refs.packed_refs_path().exists() {
            self.repo.refs.force_refresh_packed_buffer().ok()?;
        } else {
            self.repo.refs.cached_packed_buffer().ok()?;
        }
        Some(())
    }
}
