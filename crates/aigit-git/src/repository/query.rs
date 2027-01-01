//! First-parent, notes and tree-directory queries.
use super::Repository;
use gix::objs::Kind;
use gix::prelude::FindExt;

impl Repository {
    /// Whether `ancestor` lies on `of`'s first-parent chain (including `ancestor == of`).
    /// Walks only first-parent links using one reused buffer without parsing commit bodies.
    pub fn is_first_parent_ancestor(&self, ancestor: &str, of: &str) -> Option<bool> {
        let target = self.commit(ancestor)?;
        let mut at = self.commit(of)?;
        let mut buf = Vec::new();
        loop {
            if at == target {
                return Some(true);
            }
            let iter = self.repo.objects.find_commit_iter(&at, &mut buf).ok()?;
            let Some(parent) = iter.parent_ids().next() else {
                return Some(false);
            };
            at = parent;
        }
    }

    /// Non-empty git notes under `notes_ref` on the first `limit` commits of
    /// `from`'s first-parent line, newest first as `(commit_sha, behind, text)`.
    /// Returns `None` when the library cannot guarantee exact parity with
    /// `git log --notes=<notes_ref>` (caller falls back to git).
    pub fn first_parent_notes(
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

    /// Which of `dirs` are directories in `tree_rev`. `None`: the tree
    /// cannot be read here.
    pub fn dirs_present(&self, tree_rev: &str, dirs: &[&str]) -> Option<Vec<bool>> {
        let root = self.find(tree_rev, Kind::Tree)?.into_tree();
        let mut out = Vec::with_capacity(dirs.len());
        for &dir in dirs {
            let mut cur = root.clone();
            let mut found = true;
            for part in dir.split('/') {
                match cur.find_entry(part) {
                    Some(entry) if entry.mode().is_tree() => {
                        cur = entry.object().ok()?.into_tree();
                    }
                    _ => {
                        found = false;
                        break;
                    }
                }
            }
            out.push(found && !dir.is_empty());
        }
        Some(out)
    }
}
