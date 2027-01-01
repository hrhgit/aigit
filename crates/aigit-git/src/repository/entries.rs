//! Tree entries, raw paths and stored blobs.
use super::Repository;
use gix::objs::{Kind, tree::EntryKind};

/// Non-tree git entry mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeMode {
    Blob,
    BlobExecutable,
    Link,
    Commit,
}

impl TreeMode {
    pub fn octal(self) -> &'static str {
        match self {
            TreeMode::Blob => "100644",
            TreeMode::BlobExecutable => "100755",
            TreeMode::Link => "120000",
            TreeMode::Commit => "160000",
        }
    }

    pub fn git_type(self) -> &'static str {
        match self {
            TreeMode::Commit => "commit",
            TreeMode::Blob | TreeMode::BlobExecutable | TreeMode::Link => "blob",
        }
    }

    pub fn from_octal(s: &[u8]) -> Option<Self> {
        match s {
            b"100644" => Some(TreeMode::Blob),
            b"100755" => Some(TreeMode::BlobExecutable),
            b"120000" => Some(TreeMode::Link),
            b"160000" => Some(TreeMode::Commit),
            _ => None,
        }
    }
}

/// Entry currently present at a path in an existing git tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExistingEntry {
    File { mode: TreeMode, oid: String },
    Dir { oid: String },
}

/// How a path differs between two trees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Deleted,
    Modified,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TreeChange {
    pub path: Vec<u8>,
    pub before: Option<ExistingEntry>,
    pub after: Option<ExistingEntry>,
}

pub(super) fn entry_kind_to_mode(kind: EntryKind) -> Option<TreeMode> {
    match kind {
        EntryKind::Blob => Some(TreeMode::Blob),
        EntryKind::BlobExecutable => Some(TreeMode::BlobExecutable),
        EntryKind::Link => Some(TreeMode::Link),
        EntryKind::Commit => Some(TreeMode::Commit),
        EntryKind::Tree => None,
    }
}

impl Repository {
    /// Store raw blob bytes in-process, skipping disk write if already present.
    pub fn write_blob(&self, bytes: &[u8]) -> Option<String> {
        let id = gix::objs::compute_hash(self.repo.object_hash(), Kind::Blob, bytes).ok()?;
        if self.repo.has_object(id) {
            return Some(id.to_string());
        }
        let written = self.repo.write_blob(bytes).ok()?;
        (written.detach() == id).then(|| id.to_string())
    }

    /// Look up raw byte path `path` inside `root_tree`, walking only ancestor trees.
    /// Outer `None`: `root_tree` or an intermediate tree could not be opened here.
    pub fn tree_lookup_raw(&self, root_tree: &str, path: &[u8]) -> Option<Option<ExistingEntry>> {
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
}
