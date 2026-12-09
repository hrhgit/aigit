//! Path-scoped tree lookup and direct tree editing without reading or copying
//! an index file. Uses `gix` in-process when available and falls back to
//! single-level `git ls-tree -z` / `git mktree -z` under `AIGIT_NO_LIB=1`.
use super::{Git, shared};
use crate::error::{Result, err};
use crate::platform;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::Path;

/// Non-tree git entry mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeMode {
    Blob,
    BlobExecutable,
    Link,
    Commit,
}

impl TreeMode {
    fn octal(self) -> &'static str {
        match self {
            TreeMode::Blob => "100644",
            TreeMode::BlobExecutable => "100755",
            TreeMode::Link => "120000",
            TreeMode::Commit => "160000",
        }
    }

    fn git_type(self) -> &'static str {
        match self {
            TreeMode::Commit => "commit",
            TreeMode::Blob | TreeMode::BlobExecutable | TreeMode::Link => "blob",
        }
    }

    fn from_octal(s: &[u8]) -> Option<Self> {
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

/// One path-scoped edit applied on top of a previous root tree.
#[derive(Clone, Debug)]
pub enum TreeEdit {
    Set {
        mode: TreeMode,
        oid: String,
    },
    Remove,
    /// Replace the entire subtree at this path with relative `(rel_path, mode, oid)` entries.
    ReplaceDir(Vec<(Vec<u8>, TreeMode, String)>),
}

pub(crate) enum NodeOp {
    Set(TreeMode, String),
    Remove,
    ReplaceDir,
}

#[derive(Default)]
pub(crate) struct EditNode {
    pub(crate) op: Option<NodeOp>,
    pub(crate) children: BTreeMap<Vec<u8>, EditNode>,
}

impl EditNode {
    pub(crate) fn from_edits(edits: &[(Vec<u8>, TreeEdit)]) -> Result<Self> {
        let mut root = Self::default();
        for (path, edit) in edits {
            root.insert(path, edit)?;
        }
        Ok(root)
    }

    fn insert(&mut self, path: &[u8], edit: &TreeEdit) -> Result<()> {
        let node = self.walk_mut(path)?;
        match edit {
            TreeEdit::Set { mode, oid } => {
                node.children.clear();
                node.op = Some(NodeOp::Set(*mode, oid.clone()));
            }
            TreeEdit::Remove => {
                node.children.clear();
                node.op = Some(NodeOp::Remove);
            }
            TreeEdit::ReplaceDir(entries) => {
                node.children.clear();
                node.op = Some(NodeOp::ReplaceDir);
                for (rel, mode, oid) in entries {
                    let child = node.walk_mut(rel)?;
                    child.children.clear();
                    child.op = Some(NodeOp::Set(*mode, oid.clone()));
                }
            }
        }
        Ok(())
    }

    fn walk_mut(&mut self, path: &[u8]) -> Result<&mut Self> {
        let mut cur = self;
        let mut any = false;
        for part in path.split(|&b| b == b'/') {
            if part.is_empty() {
                return err("path", "树编辑路径包含空段");
            }
            any = true;
            cur = cur.children.entry(part.to_vec()).or_default();
        }
        if !any {
            return err("path", "树编辑路径不能为空");
        }
        Ok(cur)
    }
}

/// Canonical git tree entry order (`base_name_compare` in git's `tree.c`):
/// directory entries compare as if followed by `'/'`.
pub(crate) fn git_tree_cmp(a_name: &[u8], a_dir: bool, b_name: &[u8], b_dir: bool) -> Ordering {
    let len = a_name.len().min(b_name.len());
    match a_name[..len].cmp(&b_name[..len]) {
        Ordering::Equal => {
            let a_next = a_name.get(len).copied().or(a_dir.then_some(b'/'));
            let b_next = b_name.get(len).copied().or(b_dir.then_some(b'/'));
            a_next.cmp(&b_next)
        }
        other => other,
    }
}

#[derive(Clone)]
struct RawEntry {
    is_dir: bool,
    mode: Option<TreeMode>,
    oid: String,
    name: Vec<u8>,
}

/// Stateful helper sharing per-level `ls-tree` reads between lookups and edits
/// when the in-process git library is disabled (`AIGIT_NO_LIB=1`).
pub struct TreeEditor<'a> {
    git: &'a Git,
    cache: HashMap<String, Vec<RawEntry>>,
}

impl<'a> TreeEditor<'a> {
    pub fn new(git: &'a Git) -> Self {
        Self {
            git,
            cache: HashMap::new(),
        }
    }

    /// Look up `path` inside `root_tree` without reading untouched subtrees.
    pub fn lookup(&mut self, root_tree: &str, path: &[u8]) -> Result<Option<ExistingEntry>> {
        if shared(root_tree)
            && let Some(found) = self.git.inside(|lib| lib.tree_lookup_raw(root_tree, path))
        {
            return Ok(found);
        }
        let mut cur_oid = root_tree.to_string();
        let mut parts = path.split(|&b| b == b'/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                return Ok(None);
            }
            let entries = self.read_level(&cur_oid)?;
            let Some(found) = entries.iter().find(|e| e.name.as_slice() == part) else {
                return Ok(None);
            };
            if parts.peek().is_some() {
                if !found.is_dir {
                    return Ok(None);
                }
                cur_oid = found.oid.clone();
            } else if found.is_dir {
                return Ok(Some(ExistingEntry::Dir {
                    oid: found.oid.clone(),
                }));
            } else if let Some(mode) = found.mode {
                return Ok(Some(ExistingEntry::File {
                    mode,
                    oid: found.oid.clone(),
                }));
            } else {
                return Ok(None);
            }
        }
        Ok(None)
    }

    /// Apply `edits` onto `base_tree` and return the resulting root tree OID.
    pub fn apply(&mut self, base_tree: &str, edits: &[(Vec<u8>, TreeEdit)]) -> Result<String> {
        if edits.is_empty() {
            return Ok(base_tree.to_string());
        }
        let root_edits = EditNode::from_edits(edits)?;
        if shared(base_tree)
            && let Some(id) = self.git.inside(|lib| lib.edit_tree(base_tree, &root_edits))
        {
            return Ok(id);
        }
        match self.apply_via_git(Some(base_tree), &root_edits, true)? {
            Some(oid) => Ok(oid),
            None => self.git.empty_tree(),
        }
    }

    fn read_level(&mut self, tree_oid: &str) -> Result<&[RawEntry]> {
        if !self.cache.contains_key(tree_oid) {
            let out = self
                .git
                .exec_bytes(&["ls-tree", "-z", tree_oid], &[], None)?;
            if out.code != 0 {
                return err("git", format!("git ls-tree 失败：{}", out.stderr.trim()));
            }
            let mut entries = Vec::new();
            for rec in out.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
                let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
                    continue;
                };
                let mut meta = rec[..tab].split(|&b| b == b' ');
                let (Some(mode_b), Some(kind_b), Some(oid_b)) =
                    (meta.next(), meta.next(), meta.next())
                else {
                    continue;
                };
                let Ok(oid) = std::str::from_utf8(oid_b) else {
                    continue;
                };
                let is_dir = kind_b == b"tree";
                entries.push(RawEntry {
                    is_dir,
                    mode: if is_dir {
                        None
                    } else {
                        TreeMode::from_octal(mode_b)
                    },
                    oid: oid.to_string(),
                    name: rec[tab + 1..].to_vec(),
                });
            }
            self.cache.insert(tree_oid.to_string(), entries);
        }
        Ok(self.cache.get(tree_oid).map(Vec::as_slice).unwrap_or(&[]))
    }

    fn apply_via_git(
        &mut self,
        existing_oid: Option<&str>,
        node: &EditNode,
        is_root: bool,
    ) -> Result<Option<String>> {
        let initial = match (&node.op, existing_oid) {
            (Some(NodeOp::ReplaceDir), _) => Vec::new(),
            (_, Some(oid)) => self.read_level(oid)?.to_vec(),
            (_, None) => Vec::new(),
        };
        let mut map: HashMap<Vec<u8>, RawEntry> =
            initial.into_iter().map(|e| (e.name.clone(), e)).collect();

        for (name, child) in &node.children {
            match &child.op {
                Some(NodeOp::Remove) => {
                    map.remove(name);
                }
                Some(NodeOp::Set(mode, oid)) => {
                    map.insert(
                        name.clone(),
                        RawEntry {
                            is_dir: false,
                            mode: Some(*mode),
                            oid: oid.clone(),
                            name: name.clone(),
                        },
                    );
                }
                Some(NodeOp::ReplaceDir) | None => {
                    let sub_existing = map.get(name).filter(|e| e.is_dir).map(|e| e.oid.clone());
                    match self.apply_via_git(sub_existing.as_deref(), child, false)? {
                        Some(sub_oid) => {
                            map.insert(
                                name.clone(),
                                RawEntry {
                                    is_dir: true,
                                    mode: None,
                                    oid: sub_oid,
                                    name: name.clone(),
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

        if map.is_empty() {
            return if is_root {
                Ok(Some(self.git.empty_tree()?))
            } else {
                Ok(None)
            };
        }
        let mut entries: Vec<RawEntry> = map.into_values().collect();
        entries.sort_by(|a, b| git_tree_cmp(&a.name, a.is_dir, &b.name, b.is_dir));
        let mut input = Vec::new();
        for e in &entries {
            let (mode, kind) = if e.is_dir {
                ("040000", "tree")
            } else {
                let m = e.mode.unwrap_or(TreeMode::Blob);
                (m.octal(), m.git_type())
            };
            input.extend_from_slice(mode.as_bytes());
            input.push(b' ');
            input.extend_from_slice(kind.as_bytes());
            input.push(b' ');
            input.extend_from_slice(e.oid.as_bytes());
            input.push(b'\t');
            input.extend_from_slice(&e.name);
            input.push(0);
        }
        let out = self
            .git
            .exec_bytes(&["mktree", "--missing", "-z"], &[], Some(&input))?;
        if out.code != 0 {
            return err("git", format!("git mktree 失败：{}", out.stderr.trim()));
        }
        let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Some(oid))
    }
}

impl Git {
    /// Store raw blob bytes in the object database without running clean/CRLF filters.
    pub fn write_blob_bytes(&self, bytes: &[u8]) -> Result<String> {
        if let Some(id) = self.inside(|lib| lib.write_blob(bytes)) {
            return Ok(id);
        }
        let out = self.exec_bytes(&["hash-object", "-w", "--stdin"], &[], Some(bytes))?;
        if out.code != 0 {
            return err(
                "git",
                format!("git hash-object 失败：{}", out.stderr.trim()),
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Hash and store a regular worktree file as a blob. When `raw_ok` is `true`
    /// (no `.gitattributes`, `core.autocrlf`, or `core.eol` applies), stores raw
    /// bytes in-process without spawning git; otherwise runs `git hash-object -w --path=...`.
    pub fn hash_worktree_file(
        &self,
        rel_bytes: &[u8],
        disk_path: &Path,
        raw_ok: bool,
    ) -> Result<String> {
        let bytes = std::fs::read(disk_path)?;
        if raw_ok {
            return self.write_blob_bytes(&bytes);
        }
        let Some(rel_os) = platform::os_str_from_bytes(rel_bytes) else {
            return err("path", "路径无法传给 git hash-object");
        };
        let mut path_arg = OsString::from("--path=");
        path_arg.push(&rel_os);
        let args = [
            OsString::from("hash-object"),
            OsString::from("-w"),
            path_arg,
            OsString::from("--stdin"),
        ];
        let refs: Vec<&std::ffi::OsStr> = args.iter().map(OsString::as_os_str).collect();
        let out = self.exec_bytes_os(&refs, &[], Some(&bytes))?;
        if out.code != 0 {
            return err(
                "git",
                format!("git hash-object 失败：{}", out.stderr.trim()),
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn git_tree_cmp_matches_git_base_name_compare() {
        assert_eq!(git_tree_cmp(b"a-b", false, b"a", true), Ordering::Less);
        assert_eq!(git_tree_cmp(b"a.txt", false, b"a", true), Ordering::Less);
        assert_eq!(git_tree_cmp(b"a", true, b"a0", false), Ordering::Less);
        assert_eq!(git_tree_cmp(b"a-b", false, b"a.txt", false), Ordering::Less);
        assert_eq!(git_tree_cmp(b"a", false, b"a", false), Ordering::Equal);
    }
}
