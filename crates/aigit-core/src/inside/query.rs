//! In-process tree-entry and notes lookups (`gix`) for hot paths that avoid
//! spawning `git merge-tree` or `git log`.
use super::Inside;
use gix::objs::Kind;

impl Inside {
    /// Non-empty git notes under `notes_ref` on the first `limit` commits of
    /// `from`'s first-parent line, newest first as `(commit_sha, behind, text)`.
    /// Returns `None` when the library cannot guarantee exact parity with
    /// `git log --notes=<notes_ref>` (caller falls back to git).
    pub(crate) fn first_parent_notes(
        &self,
        from: &str,
        notes_ref: &str,
        limit: usize,
    ) -> Option<Vec<(String, usize, String)>> {
        if limit == 0 {
            return Some(vec![]);
        }
        // `git log --notes=<ref>` also honors `notes.displayRef` and output re-encoding.
        if !self.config("notes.displayRef")?.is_empty()
            || !self.config("i18n.logOutputEncoding")?.is_empty()
        {
            return None;
        }
        let notes_tree = self.find(notes_ref, Kind::Tree)?.into_tree();
        let mut at = self.commit(from)?;
        let mut out = vec![];
        for behind in 0..limit {
            let hex = at.to_string();
            if let Some(note) = self.lookup_note(&notes_tree, &hex)?
                && !note.trim().is_empty()
            {
                out.push((hex, behind, note.trim_end().to_string()));
            }
            let commit = self.repo.find_commit(at).ok()?;
            let Some(parent) = commit.parent_ids().next() else {
                break;
            };
            at = parent.detach();
        }
        Some(out)
    }

    /// Look up the note blob for a 40-char commit hex in a git notes tree,
    /// supporting arbitrary 2-hex-digit fanout levels.
    /// Outer `None`: unusual object, NUL byte, or non-UTF-8 -> fall back to git.
    fn lookup_note(&self, root: &gix::Tree<'_>, hex: &str) -> Option<Option<String>> {
        let mut cur = root.clone();
        let mut rem = hex;
        loop {
            if let Some(entry) = cur.find_entry(rem) {
                if entry.mode().is_tree() {
                    return None;
                }
                let obj = entry.object().ok()?;
                if obj.kind != Kind::Blob || obj.data.contains(&0) {
                    return None;
                }
                let text = std::str::from_utf8(&obj.data).ok()?;
                return Some(Some(text.to_string()));
            }
            if rem.len() <= 2 {
                return Some(None);
            }
            let (prefix, rest) = rem.split_at(2);
            let Some(entry) = cur.find_entry(prefix) else {
                return Some(None);
            };
            if !entry.mode().is_tree() {
                return Some(None);
            }
            cur = entry.object().ok()?.into_tree();
            rem = rest;
        }
    }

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

    /// Read raw bytes of a blob by full hex OID if its size is at most `max_bytes`.
    pub(crate) fn blob_bytes(&self, oid_hex: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let id = gix::ObjectId::from_hex(oid_hex.as_bytes()).ok()?;
        let header = self.repo.try_find_header(id).ok()??;
        if header.kind() != Kind::Blob || header.size() as usize > max_bytes {
            return None;
        }
        let obj = self.repo.try_find_object(id).ok()??;
        (obj.kind == Kind::Blob && obj.data.len() <= max_bytes).then(|| obj.detach().data)
    }
}
