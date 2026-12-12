//! In-process object, ref, ancestry, HEAD, and tree-diff reads (`gix`).
use super::Inside;
use crate::git::is_id;
use gix::objs::Kind;
use std::collections::{BTreeMap, BTreeSet};

impl Inside {
    /// `name^{commit}`: the id of the commit that `name` leads to.
    pub(crate) fn commit_id(&self, name: &str) -> Option<String> {
        Some(self.find(name, Kind::Commit)?.id.to_string())
    }

    /// `name^{tree}`: the id of the tree that `name` leads to.
    pub(crate) fn tree_id(&self, name: &str) -> Option<String> {
        Some(self.find(name, Kind::Tree)?.id.to_string())
    }

    /// A positive answer only: confirm uncertain or absent objects with Git.
    pub(crate) fn has_tree(&self, id: &str) -> Option<()> {
        self.object(id, Kind::Tree).map(|_| ())
    }

    /// The resolved commit id and raw commit bytes `name` leads to, as git stores it.
    pub(crate) fn commit_raw(&self, name: &str) -> Option<(String, Vec<u8>)> {
        let found = self.find(name, Kind::Commit)?;
        Some((found.id.to_string(), found.data.to_vec()))
    }

    /// The commit that the ref of exactly this name points at, itself.
    /// `None` also for a symbolic ref and for what is no commit: git says.
    pub(crate) fn ref_commit(&self, name: &str) -> Option<String> {
        let id = if let Some(id) = self.loose_ref_id(name) {
            id
        } else {
            self.fresh()?;
            let named = self.repo.try_find_reference(name).ok()??;
            if named.name().as_bstr() != name {
                return None; // found under another name by git's guessing rules
            }
            named.target().try_id()?.to_owned()
        };
        let header = self.repo.try_find_header(id).ok()??;
        (header.kind() == Kind::Commit).then(|| id.to_string())
    }

    /// Whether there is a ref of exactly this name. `None`: not known from
    /// here (and so when what is there goes by another name).
    pub(crate) fn has_ref(&self, name: &str) -> Option<bool> {
        if let Some(id) = self.loose_ref_id(name) {
            return self.repo.try_find_header(id).ok()?.map(|_| true);
        }
        self.fresh()?;
        match self.repo.try_find_reference(name).ok()? {
            None => Some(false),
            Some(named) => (named.name().as_bstr() == name).then_some(true),
        }
    }

    /// The commit HEAD is at and the full name of the branch it is on
    /// (`None` when it is on no branch). For a work tree's own git directory.
    pub(crate) fn head(&self) -> Option<(String, Option<String>)> {
        if let Some(found) = self.head_at(self.repo.git_dir()) {
            return Some(found);
        }
        self.fresh()?;
        let mut head = self.repo.head().ok()?;
        let branch = head.referent_name().map(|name| name.as_bstr().to_string());
        let commit = head.peel_to_commit().ok()?;
        Some((commit.id.to_string(), branch))
    }

    /// Read `gitdir/HEAD` directly, resolving loose or packed `refs/heads/*`
    /// refs and detached commit ids through this repository handle.
    pub(crate) fn head_at(&self, gitdir: &std::path::Path) -> Option<(String, Option<String>)> {
        let file = gitdir.join("HEAD");
        // A HEAD kept as a link (`core.preferSymlinkRefs`) falls back to git/head().
        if !std::fs::symlink_metadata(&file).ok()?.is_file() {
            return None;
        }
        let text = std::fs::read_to_string(file).ok()?;
        let text = text.trim_end();
        match text.strip_prefix("ref: ") {
            Some(name) if name.starts_with("refs/heads/") => {
                let commit = self.ref_commit(name)?;
                Some((commit, Some(name.to_string())))
            }
            Some(_) => None,
            None if is_id(text) => Some((self.commit_id(text)?, None)),
            None => None,
        }
    }

    pub(crate) fn is_ancestor(&self, ancestor: &str, of: &str) -> Option<bool> {
        let (ancestor, of) = (self.commit(ancestor)?, self.commit(of)?);
        self.repo.is_ancestor(ancestor, of).ok()
    }

    /// `Some(None)`: the two have no history in common.
    pub(crate) fn merge_base(&self, a: &str, b: &str) -> Option<Option<String>> {
        let (a, b) = (self.commit(a)?, self.commit(b)?);
        let base = self.repo.merge_base(a, b).ok()?;
        Some(base.map(|id| id.to_string()))
    }

    /// The files that differ between two trees, in path order, each with
    /// whether it is a submodule pointer on either side and its change kind.
    pub(crate) fn changed(
        &self,
        a: &str,
        b: &str,
    ) -> Option<Vec<(Vec<u8>, bool, crate::git::DiffKind)>> {
        use crate::git::DiffKind;
        use gix::diff::tree::recorder::Change::*;
        let hash = self.repo.object_hash();
        let old = self.find(a, Kind::Tree)?;
        let new = self.find(b, Kind::Tree)?;
        let mut seen = gix::diff::tree::Recorder::default();
        gix::diff::tree(
            gix::objs::TreeRefIter::from_bytes(&old.data, hash),
            gix::objs::TreeRefIter::from_bytes(&new.data, hash),
            gix::diff::tree::State::default(),
            &self.repo.objects,
            &mut seen,
        )
        .ok()?;
        // Track `(link, present_in_a, present_in_b)` per non-tree path so
        // directory/file replacements and mode changes classify identically
        // to `git diff-tree -r --raw --no-renames`.
        let mut files: BTreeMap<Vec<u8>, (bool, bool, bool)> = BTreeMap::new();
        for change in seen.records {
            let (path, old_mode, new_mode) = match change {
                Addition {
                    entry_mode, path, ..
                } => (path, None, Some(entry_mode)),
                Deletion {
                    entry_mode, path, ..
                } => (path, Some(entry_mode), None),
                Modification {
                    previous_entry_mode,
                    entry_mode,
                    path,
                    ..
                } => (path, Some(previous_entry_mode), Some(entry_mode)),
            };
            let old_file = old_mode.filter(|m| !m.is_tree());
            let new_file = new_mode.filter(|m| !m.is_tree());
            if old_file.is_none() && new_file.is_none() {
                continue;
            }
            let link =
                old_file.is_some_and(|m| m.is_commit()) || new_file.is_some_and(|m| m.is_commit());
            let entry = files.entry(path.into()).or_insert((false, false, false));
            entry.0 |= link;
            entry.1 |= old_file.is_some();
            entry.2 |= new_file.is_some();
        }
        let classify = |(path, (link, in_a, in_b))| {
            let kind = match (in_a, in_b) {
                (false, true) => DiffKind::Added,
                (true, false) => DiffKind::Deleted,
                _ => DiffKind::Modified,
            };
            (path, link, kind)
        };
        Some(files.into_iter().map(classify).collect())
    }

    /// Which of `paths` exist as non-tree entries in the tree of `rev`.
    pub(crate) fn tree_contains(&self, rev: &str, paths: &[&str]) -> Option<BTreeSet<String>> {
        let tree_obj = self.find(rev, Kind::Tree)?;
        let tree = tree_obj.into_tree();
        let mut found = BTreeSet::new();
        for &path in paths {
            if let Some(entry) = tree.lookup_entry_by_path(path).ok()?
                && !entry.mode().is_tree()
            {
                found.insert(path.to_string());
            }
        }
        Some(found)
    }
}
