//! The tree of an index file, written as `git write-tree` writes it.
//!
//! Every version recorded is the tree of the directory's own index, and a
//! `land` records three of them. Starting a git for it costs more than the
//! work on Windows. Only the plain case is done here: an index with an entry
//! that is not simply a file, a link or a submodule, with a conflict, an
//! entry only meant to be added (`git add -N`), a split or a sparse index,
//! or one that cannot be read, is left to git, and so is an empty one.
//!
//! Two things git does are not done. The hash at the end of the index is
//! not checked: the index is the one a git has just written (and checked
//! when it read it). What was worked out is not written back into the
//! index; git's next `write-tree` works it out again, as it does here.
use super::Repository;
use gix::bstr::{BStr, ByteSlice};
use gix::index::State;
use gix::index::entry::{Flags, Mode};
use gix::index::extension::Tree as CacheTree;
use gix::objs::Kind;
use gix::objs::tree::{Entry, EntryKind};
use std::collections::{HashMap, HashSet};
use std::path::Path;

mod files;
mod plain;
pub use plain::PlainIndex;

impl Repository {
    /// The id of the tree that the index file `index` describes; the trees
    /// that are not yet stored are stored. `None`: git is asked.
    pub fn write_tree(&self, index: &Path) -> Option<String> {
        let data = std::fs::read(index).ok()?;
        let hash = self.repo.object_hash();
        let options = gix::index::decode::Options::default();
        // The time is kept only for writing the index back, which is not done.
        let (state, _) =
            State::from_bytes(&data, filetime::FileTime::zero(), hash, options).ok()?;
        if state.link().is_some() || state.is_sparse() || state.entries().is_empty() {
            return None;
        }
        let plain = |mode: Mode| {
            [
                Mode::FILE,
                Mode::FILE_EXECUTABLE,
                Mode::SYMLINK,
                Mode::COMMIT,
            ]
            .contains(&mode)
        };
        let odd = Flags::INTENT_TO_ADD | Flags::REMOVE;
        let usual = state.entries().iter().all(|entry| {
            plain(entry.mode)
                && entry.stage_raw() == 0
                && !entry.flags.intersects(odd)
                && !entry.id.is_null()
        });
        if !usual {
            return None;
        }
        let id = Self::subtree(Some(self), &state, state.entries(), 0, state.tree())?;
        Some(id.to_string())
    }

    /// The tree of `entries`, whose paths all begin with the same directory,
    /// `skip` bytes long with its `/`. The index keeps them sorted by path,
    /// so the ones in each directory below follow one another.
    ///
    /// `known` is what the index remembers of the tree of this directory
    /// (git's cache tree). Git takes it as it is when it says it is
    /// still good and the tree is stored; so is it here, when it also
    /// counts the entries that are there. For a read-only comparison we
    /// rebuild from the actual entries, without storing anything.
    fn subtree(
        store: Option<&Repository>,
        state: &State,
        entries: &[gix::index::Entry],
        skip: usize,
        known: Option<&CacheTree>,
    ) -> Option<gix::ObjectId> {
        if let Some(known) = known
            && known
                .num_entries
                .is_some_and(|n| n as usize == entries.len())
            && store.is_some_and(|lib| lib.repo.has_object(known.id))
        {
            return Some(known.id);
        }
        let below: HashMap<&[u8], &CacheTree> = known
            .map(|k| k.children.iter().map(|c| (&c.name[..], c)).collect())
            .unwrap_or_default();
        let mut tree = gix::objs::Tree::empty();
        let mut names: HashSet<&BStr> = HashSet::new();
        let mut at = 0;
        while at < entries.len() {
            let entry = &entries[at];
            let path = entry.path(state);
            let rest = &path[skip..];
            let (name, kind, id) = match rest.find_byte(b'/') {
                None => {
                    at += 1;
                    let kind = entry.mode.to_tree_entry_mode()?.kind();
                    (rest, kind, entry.id)
                }
                Some(slash) => {
                    let dir = &path[..skip + slash + 1];
                    let end = at
                        + entries[at..]
                            .iter()
                            .position(|e| !e.path(state).starts_with(dir))
                            .unwrap_or(entries.len() - at);
                    let name = &rest[..slash];
                    let known = below.get(name.as_bytes()).copied();
                    let id = Self::subtree(store, state, &entries[at..end], dir.len(), known)?;
                    at = end;
                    (name, EntryKind::Tree, id)
                }
            };
            // A file and a directory of the same name: git refuses.
            if name.is_empty() || !names.insert(name) {
                return None;
            }
            tree.entries.push(Entry {
                mode: kind.into(),
                filename: name.into(),
                oid: id,
            });
        }
        if !tree.entries.is_sorted() {
            return None;
        }
        match store {
            Some(lib) => lib.store_tree_checked(&tree, true),
            None => tree_hash(&tree, state.object_hash()),
        }
    }

    /// Store `tree` unless it is stored already. Git checks first that
    /// every file it names is there; the trees in it were stored just before.
    /// A tree that is stored already is taken as it is, as git takes one
    /// its index remembers: the files in it were there when it was stored.
    pub fn store_tree_checked(
        &self,
        tree: &gix::objs::Tree,
        check_blobs: bool,
    ) -> Option<gix::ObjectId> {
        let id = tree_hash(tree, self.repo.object_hash())?;
        if self.repo.has_object(id) {
            return Some(id);
        }
        if check_blobs {
            let file = |e: &&Entry| {
                matches!(
                    e.mode.kind(),
                    EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link
                )
            };
            if !tree
                .entries
                .iter()
                .filter(file)
                .all(|e| self.repo.has_object(e.oid))
            {
                return None;
            }
        }
        let written = self.repo.write_object(tree).ok()?;
        (written.detach() == id).then_some(id)
    }
}

fn tree_hash(tree: &gix::objs::Tree, hash: gix::hash::Kind) -> Option<gix::ObjectId> {
    use gix::objs::WriteTo;
    let mut bytes = Vec::with_capacity(tree.size() as usize);
    tree.write_to(&mut bytes).ok()?;
    gix::objs::compute_hash(hash, Kind::Tree, &bytes).ok()
}
