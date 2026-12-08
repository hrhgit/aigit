//! In-process tree-entry and notes lookups (`gix`) for hot paths that avoid
//! spawning `git merge-tree` or `git log`.
use super::Inside;
use gix::objs::Kind;

impl Inside {
    /// Look up `(mode_bits, oid_hex)` for each path in `tree_rev`.
    /// Returns `None` if `tree_rev` cannot be opened as a tree, a subtree
    /// object is missing, or any path hits a directory or non-tree blocker
    /// (caller falls back to git). Inner `None` means the path is absent.
    pub(crate) fn tree_entries(
        &self,
        tree_rev: &str,
        paths: &[&str],
    ) -> Option<Vec<Option<(u16, String)>>> {
        let root = self.find(tree_rev, Kind::Tree)?.into_tree();
        let mut out = Vec::with_capacity(paths.len());
        for &path in paths {
            let mut parts = path.split('/').peekable();
            let mut cur = root.clone();
            let mut resolved = None;
            while let Some(part) = parts.next() {
                if part.is_empty() {
                    return None;
                }
                let Some(entry) = cur.find_entry(part) else {
                    break;
                };
                if parts.peek().is_some() {
                    if !entry.mode().is_tree() {
                        return None;
                    }
                    cur = entry.object().ok()?.into_tree();
                } else {
                    if entry.mode().is_tree() {
                        return None;
                    }
                    resolved = Some((entry.mode().value(), entry.oid().to_string()));
                }
            }
            out.push(resolved);
        }
        Some(out)
    }
}
