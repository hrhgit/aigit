//! Repository handles for repeated reads. The caller refreshes references
//! before reading them, even if packed-refs has the same timestamp.
mod config;
mod locate;
pub use locate::{Located, locate};
mod entries;
mod query;
mod read;
mod ref_check;
pub use ref_check::RefCheck;
#[cfg(feature = "index")]
mod tree;
pub use entries::{DiffKind, ExistingEntry, TreeChange, TreeMode};
#[cfg(feature = "index")]
pub use tree::PlainIndex;

use crate::is_id;
use gix::objs::Kind;
use gix::refs::FullName;
use std::path::Path;

#[derive(Debug)]
pub struct Repository {
    repo: gix::Repository,
}

/// One-shot reads append command-scope settings in their original order.
/// Long-lived handles let gix apply them directly.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Config {
    Strict,
    Inherited,
}

pub(crate) fn open(dir: &Path, mode: Config) -> Option<gix::Repository> {
    let mut options = gix::open::Options::default().clone_without_trust();
    if mode == Config::Strict {
        let mut permissions = gix::open::Permissions::default();
        permissions.config.env = false;
        options = options.permissions(permissions).strict_config(true);
    }
    let options = options
        .open_path_as_is(true)
        .bail_if_untrusted(true)
        .config_overrides(["core.useReplaceRefs=false"]);
    let repo = gix::open_opts(dir, options).ok()?;
    let config = repo.config_snapshot();
    if repo.object_hash() != gix::hash::Kind::Sha1
        || config
            .string("extensions.refStorage")
            .is_some_and(|kind| !kind.eq_ignore_ascii_case(b"files"))
        || config.string("core.worktree").is_some()
        || repo.common_dir().join("info/grafts").exists()
        || repo.common_dir().join("shallow").exists()
    {
        return None;
    }
    if mode == Config::Strict
        && (config.boolean("extensions.worktreeConfig") == Some(true)
            || config.plumbing().sections_by_name("includeIf").is_some())
    {
        return None;
    }
    Some(repo)
}

impl Repository {
    pub fn open(dir: &Path) -> Option<Self> {
        crate::env::for_library()?;
        Self::open_checked(dir)
    }

    fn open_checked(dir: &Path) -> Option<Self> {
        let mut repo = open(dir, Config::Inherited)?;
        repo.object_cache_size_if_unset(4 * 1024 * 1024);
        Some(Self { repo })
    }

    /// Access the same handle for specialized operations such as ref transactions.
    pub fn raw(&self) -> &gix::Repository {
        &self.repo
    }

    /// Direct read of a shared loose ref file `<common_dir>/<name>` without
    /// refreshing `packed-refs`: in git's `files` backend a loose ref always
    /// shadows `packed-refs`. Returns `None` when the ref is absent, symbolic,
    /// symlinked, per-worktree, or anything unusual (caller falls back to
    /// `fresh()` + `gix`).
    pub fn loose_ref_id(&self, name: &str) -> Option<gix::ObjectId> {
        Self::loose_ref_id_at(self.repo.common_dir(), name)
    }

    pub fn loose_ref_id_at(common: &Path, name: &str) -> Option<gix::ObjectId> {
        let path = Self::shared_ref_path(common, name)?;
        if !std::fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        Self::read_loose(&path)
    }

    fn shared_ref_path(common: &Path, name: &str) -> Option<std::path::PathBuf> {
        if !name.starts_with("refs/")
            || name.starts_with("refs/bisect/")
            || name.starts_with("refs/worktree/")
            || name.starts_with("refs/rewritten/")
            || name.contains(['\\', '\0'])
            || FullName::try_from(name).is_err()
        {
            return None;
        }
        let mut path = common.to_path_buf();
        for part in name.split('/') {
            path.push(part);
        }
        Some(path)
    }

    fn read_loose(path: &Path) -> Option<gix::ObjectId> {
        let bytes = std::fs::read(path).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let trimmed = text.trim_end_matches(['\n', '\r']);
        if trimmed.len() != 40 || !is_id(trimmed) {
            return None;
        }
        gix::ObjectId::from_hex(trimmed.as_bytes()).ok()
    }

    /// The `kind` of object `name` leads to: `name` is an id, or a full ref name.
    pub fn find(&self, name: &str, kind: Kind) -> Option<gix::Object<'_>> {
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
    pub fn commit(&self, id: &str) -> Option<gix::ObjectId> {
        self.object(id, Kind::Commit)
    }

    /// The id, if it is the full id of an object of this kind.
    pub fn object(&self, id: &str, kind: Kind) -> Option<gix::ObjectId> {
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
    pub fn fresh(&self) -> Option<()> {
        if self.repo.refs.packed_refs_path().exists() {
            self.repo.refs.force_refresh_packed_buffer().ok()?;
        } else {
            self.repo.refs.cached_packed_buffer().ok()?;
        }
        Some(())
    }
}
