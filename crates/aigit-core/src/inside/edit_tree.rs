//! In-process path-scoped tree lookup, blob writing, and tree editing (`gix`).
//!
//! Only opens and rewrites the ancestor tree objects along edited paths
//! (`O(depth + |edits|)`), leaving untouched subtrees and the private index
//! completely unread.
use super::Inside;
use crate::git::tree_edit::{EditNode, ExistingEntry, NodeOp, TreeMode, git_tree_cmp};
use gix::bstr::BString;
use gix::objs::Kind;
use gix::objs::tree::{Entry, EntryKind};
use std::collections::HashMap;

pub(super) fn entry_kind_to_mode(kind: EntryKind) -> Option<TreeMode> {
    match kind {
        EntryKind::Blob => Some(TreeMode::Blob),
        EntryKind::BlobExecutable => Some(TreeMode::BlobExecutable),
        EntryKind::Link => Some(TreeMode::Link),
        EntryKind::Commit => Some(TreeMode::Commit),
        EntryKind::Tree => None,
    }
}

fn mode_to_entry_kind(mode: TreeMode) -> EntryKind {
    match mode {
        TreeMode::Blob => EntryKind::Blob,
        TreeMode::BlobExecutable => EntryKind::BlobExecutable,
        TreeMode::Link => EntryKind::Link,
        TreeMode::Commit => EntryKind::Commit,
    }
}

impl Inside {
    /// Store raw blob bytes in-process, skipping disk write if already present.
    pub(crate) fn write_blob(&self, bytes: &[u8]) -> Option<String> {
        let id = gix::objs::compute_hash(self.repo.object_hash(), Kind::Blob, bytes).ok()?;
        if self.repo.has_object(id) {
            return Some(id.to_string());
        }
        let written = self.repo.write_blob(bytes).ok()?;
        (written.detach() == id).then(|| id.to_string())
    }

    /// Look up raw byte path `path` inside `root_tree`, walking only ancestor trees.
    /// Outer `None`: `root_tree` or an intermediate tree could not be opened here.
    pub(crate) fn tree_lookup_raw(
        &self,
        root_tree: &str,
        path: &[u8],
    ) -> Option<Option<ExistingEntry>> {
        let mut cur = self.find(root_tree, Kind::Tree)?.into_tree();
        let mut parts = path.split(|&b| b == b'/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                return None;
            }
            let Some(entry) = cur.find_entry(part) else {
                return Some(None);
            };
            let kind = entry.mode().kind();
            if parts.peek().is_some() {
                if kind != EntryKind::Tree {
                    return Some(None);
                }
                cur = entry.object().ok()?.into_tree();
            } else if kind == EntryKind::Tree {
                return Some(Some(ExistingEntry::Dir {
                    oid: entry.oid().to_string(),
                }));
            } else {
                let mode = entry_kind_to_mode(kind)?;
                return Some(Some(ExistingEntry::File {
                    mode,
                    oid: entry.oid().to_string(),
                }));
            }
        }
        Some(None)
    }

    /// Apply a compiled `EditNode` trie onto `base_tree`, reading and storing
    /// only the ancestor trees along the edited paths.
    pub(crate) fn edit_tree(&self, base_tree: &str, root_edits: &EditNode) -> Option<String> {
        let base_oid = self.object(base_tree, Kind::Tree)?;
        if root_edits.children.is_empty() && root_edits.op.is_none() {
            return Some(base_oid.to_string());
        }
        let edited = self.apply_edit_node(Some(base_oid), root_edits, true)??;
        Some(edited.to_string())
    }

    fn read_tree_entries(&self, tree_oid: gix::ObjectId) -> Option<Vec<Entry>> {
        let tree = self.repo.find_tree(tree_oid).ok()?;
        let mut out = Vec::new();
        for item in tree.iter() {
            let item = item.ok()?;
            out.push(Entry {
                mode: item.mode(),
                filename: item.filename().to_owned(),
                oid: item.oid().to_owned(),
            });
        }
        Some(out)
    }

    /// Recursively apply `node` onto an optional existing directory `existing_oid`.
    /// Outer `None`: object error (fall back to git).
    /// `Some(None)`: non-root directory became empty and should be pruned.
    /// `Some(Some(oid))`: resulting tree object id.
    fn apply_edit_node(
        &self,
        existing_oid: Option<gix::ObjectId>,
        node: &EditNode,
        is_root: bool,
    ) -> Option<Option<gix::ObjectId>> {
        let entries = match (&node.op, existing_oid) {
            (Some(NodeOp::ReplaceDir), _) => Vec::new(),
            (_, Some(oid)) => self.read_tree_entries(oid)?,
            (_, None) => Vec::new(),
        };
        let mut map: HashMap<Vec<u8>, Entry> = entries
            .into_iter()
            .map(|e| (e.filename.to_vec(), e))
            .collect();

        for (name, child) in &node.children {
            match &child.op {
                Some(NodeOp::Remove) => {
                    map.remove(name);
                }
                Some(NodeOp::Set(mode, oid_hex)) => {
                    let oid = gix::ObjectId::from_hex(oid_hex.as_bytes()).ok()?;
                    if *mode != TreeMode::Commit && !self.repo.has_object(oid) {
                        return None;
                    }
                    map.insert(
                        name.clone(),
                        Entry {
                            mode: mode_to_entry_kind(*mode).into(),
                            filename: BString::from(name.as_slice()),
                            oid,
                        },
                    );
                }
                Some(NodeOp::ReplaceDir) | None => {
                    let sub_existing = map
                        .get(name)
                        .filter(|e| e.mode.kind() == EntryKind::Tree)
                        .map(|e| e.oid);
                    match self.apply_edit_node(sub_existing, child, false)? {
                        Some(sub_oid) => {
                            map.insert(
                                name.clone(),
                                Entry {
                                    mode: EntryKind::Tree.into(),
                                    filename: BString::from(name.as_slice()),
                                    oid: sub_oid,
                                },
                            );
                        }
                        None => {
                            map.remove(name);
                        }
                    }
                }
            }
        }

        if map.is_empty() && !is_root {
            return Some(None);
        }
        let mut new_entries: Vec<Entry> = map.into_values().collect();
        new_entries.sort_by(|a, b| {
            git_tree_cmp(
                a.filename.as_ref(),
                a.mode.kind() == EntryKind::Tree,
                b.filename.as_ref(),
                b.mode.kind() == EntryKind::Tree,
            )
        });
        let tree = gix::objs::Tree {
            entries: new_entries,
        };
        Some(Some(self.store_tree_checked(&tree, false)?))
    }
}
