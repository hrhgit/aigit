//! In-process first-parent history, tree-entry, and notes lookups (`gix`) for
//! hot paths that avoid spawning `git merge-tree` or `git log`.
use super::Inside;
use crate::git::{Ident, Logged, is_id};
use gix::bstr::ByteSlice;
use gix::objs::Kind;
use gix::prelude::{Find, FindExt};

impl Inside {
    /// Whether `ancestor` lies on `of`'s first-parent chain (including `ancestor == of`).
    /// Walks only first-parent links using one reused buffer without parsing commit bodies.
    pub(crate) fn is_first_parent_ancestor(&self, ancestor: &str, of: &str) -> Option<bool> {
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

    /// Walk `to`'s first-parent chain once, stopping if `stop` is reached.
    /// Returns `(hit_stop, commits)` in oldest-first order, or `None` when `to`
    /// is not a commit or any visited commit has NUL in its message or an
    /// `encoding` header (which git re-encodes or truncates).
    fn walk_first_parent(
        &self,
        stop: Option<gix::ObjectId>,
        to: &str,
    ) -> Option<(bool, Vec<Logged>)> {
        let mut at = self.commit(to)?;
        let mut commits = vec![];
        let mut buf = Vec::new();
        while Some(at) != stop {
            let obj = self.repo.objects.try_find(&at, &mut buf).ok()??;
            if obj.kind != Kind::Commit {
                return None;
            }
            let text = obj.data.as_bstr();
            let (head, message) = match text.find("\n\n") {
                Some(end) => (&text[..end], &text[end + 2..]),
                None => (text, &text[text.len()..]),
            };
            if message.contains(&0) {
                return None; // git cuts the message there
            }
            let mut parent = None;
            let mut author = Ident::default();
            for line in head.lines() {
                if line.starts_with(b"encoding ") {
                    return None; // git turns the message into UTF-8
                }
                if parent.is_none()
                    && let Some(id) = line.strip_prefix(b"parent ")
                {
                    parent = Some(gix::ObjectId::from_hex(id).ok()?);
                } else if let Some(v) = line.strip_prefix(b"author ") {
                    let v = String::from_utf8_lossy(v);
                    if let Some((name, email, _)) = crate::git::parse_actor(&v) {
                        author.name = name.to_string();
                        author.email = email.to_string();
                    }
                }
            }
            commits.push(Logged {
                id: at.to_string(),
                parent: parent.map(|id| id.to_string()),
                author,
                message: String::from_utf8_lossy(message).into_owned(),
            });
            match parent {
                Some(parent) => at = parent,
                None => break,
            }
        }
        let hit = stop.is_some() && Some(at) == stop;
        commits.reverse();
        Some((hit, commits))
    }

    /// The commits on the first-parent line after `from` (or from the very
    /// first one) up to `to`, oldest first. `None` when `from` is not on
    /// that line: what git lists then depends on more than this line.
    pub(crate) fn log_first_parent(&self, from: Option<&str>, to: &str) -> Option<Vec<Logged>> {
        let stop = match from {
            Some(from) => Some(self.commit(from)?),
            None => None,
        };
        let (hit, commits) = self.walk_first_parent(stop, to)?;
        if stop.is_some() && !hit {
            return None;
        }
        Some(commits)
    }

    /// Single-pass first-parent walk for main reconciliation: stops at `from`
    /// returning `(true, incremental)`, or reaches root returning `(false, all)`
    /// without restarting or spawning git.
    pub(crate) fn log_first_parent_or_all(
        &self,
        from: &str,
        to: &str,
    ) -> Option<(bool, Vec<Logged>)> {
        if !is_id(from) {
            return None;
        }
        let stop = gix::ObjectId::from_hex(from.as_bytes()).ok()?;
        if self
            .repo
            .try_find_header(stop)
            .ok()
            .flatten()
            .is_some_and(|h| h.kind() == Kind::Tag)
        {
            return None;
        }
        self.walk_first_parent(Some(stop), to)
    }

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

    /// Which of `dirs` are directories in `tree_rev`. `None`: the tree
    /// cannot be read here.
    pub(crate) fn dirs_present(&self, tree_rev: &str, dirs: &[&str]) -> Option<Vec<bool>> {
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
