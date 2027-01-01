//! In-process path-scoped tree lookup, blob writing, and tree editing (`gix`).
//!
//! Only opens and rewrites the ancestor tree objects along edited paths
//! (`O(depth + |edits|)`), leaving untouched subtrees and the private index
//! completely unread.
use super::Inside;
use crate::git::tree_edit::{EditNode, NodeOp, TreeMode, git_tree_cmp};
use gix::bstr::BString;
use gix::objs::Kind;
use gix::objs::tree::{Entry, EntryKind};
use std::collections::HashMap;

fn mode_to_entry_kind(mode: TreeMode) -> EntryKind {
    match mode {
        TreeMode::Blob => EntryKind::Blob,
        TreeMode::BlobExecutable => EntryKind::BlobExecutable,
        TreeMode::Link => EntryKind::Link,
        TreeMode::Commit => EntryKind::Commit,
    }
}

impl Inside {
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
        let tree = self.raw().find_tree(tree_oid).ok()?;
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
                    if *mode != TreeMode::Commit && !self.raw().has_object(oid) {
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
