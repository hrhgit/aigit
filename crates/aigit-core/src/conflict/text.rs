//! In-process text line-span screening (`gix`) that proves non-overlapping
//! regular-file text edits merge cleanly without spawning `git merge-tree`
//! (#11, #27).
use super::filter::ancestor_dirs;
use crate::git::{DiffEntry, DiffKind};
use crate::store::Store;
use std::collections::{HashMap, HashSet};

/// Upper bound on blob size read in-process for line-span screening.
const MAX_QUICK_BLOB: usize = 2 * 1024 * 1024;

/// Conservative changed line span `[lo, hi)` in `base` for a single-side edit
/// `base -> side`, widening across repeated boundary lines so the result holds
/// under every diff alignment (Myers, minimal, patience, histogram, indent heuristic).
fn edit_span(base: &[&[u8]], side: &[&[u8]]) -> (usize, usize) {
    let min_len = base.len().min(side.len());
    let mut p = 0;
    while p < min_len && base[p] == side[p] {
        p += 1;
    }
    let mut s = 0;
    while s < min_len && base[base.len() - 1 - s] == side[side.len() - 1 - s] {
        s += 1;
    }
    if p + s <= min_len {
        (p, base.len() - s)
    } else {
        let lo = min_len - s;
        let hi = p + base.len().saturating_sub(side.len());
        (lo, hi.min(base.len()))
    }
}

fn spans_disjoint(a: (usize, usize), b: (usize, usize)) -> bool {
    a.1 < b.0 || b.1 < a.0
}

/// True only when `ours` and `theirs` are non-binary text blobs whose edits
/// relative to `base` are separated by at least one untouched, non-ambiguous
/// line in `base`. Guarantees a clean 3-way text merge (and, when `ours != base`,
/// a merged result different from `theirs`).
pub(crate) fn disjoint_text_edits(base: &[u8], ours: &[u8], theirs: &[u8]) -> bool {
    if base.contains(&0) || ours.contains(&0) || theirs.contains(&0) {
        return false;
    }
    let b: Vec<&[u8]> = base.split_inclusive(|&c| c == b'\n').collect();
    let o: Vec<&[u8]> = ours.split_inclusive(|&c| c == b'\n').collect();
    let t: Vec<&[u8]> = theirs.split_inclusive(|&c| c == b'\n').collect();
    spans_disjoint(edit_span(&b, &o), edit_span(&b, &t))
}

/// True when `path` is a regular text file modified on both `base -> ours` and
/// `base -> target` on strictly separated line spans under plain default merge
/// rules, proving `merge3(base, ours, target)` must change `path` (not a no-op).
#[allow(clippy::too_many_arguments)]
pub(crate) fn quick_text_changes_target(
    store: &Store,
    target: &str,
    path: &str,
    b: &(u16, String),
    o: &(u16, String),
    t: &(u16, String),
) -> bool {
    if b.0 != o.0 || o.0 != t.0 || !matches!(b.0, 0o100644 | 0o100755) {
        return false;
    }
    if b.1 == o.1 || t.1 == b.1 || t.1 == o.1 || !store.git.plain_text_merge_only() {
        return false;
    }
    let mut checks = vec![".gitattributes".to_string()];
    for d in ancestor_dirs(path) {
        checks.push(format!("{d}/.gitattributes"));
    }
    let refs: Vec<&str> = checks.iter().map(String::as_str).collect();
    let no_attrs = store
        .git
        .tree_entries_inside(target, &refs)
        .is_some_and(|v| v.iter().all(Option::is_none));
    if !no_attrs {
        return false;
    }
    let (Some(bb), Some(ob), Some(tb)) = (
        store.git.blob_bytes_inside(&b.1, MAX_QUICK_BLOB),
        store.git.blob_bytes_inside(&o.1, MAX_QUICK_BLOB),
        store.git.blob_bytes_inside(&t.1, MAX_QUICK_BLOB),
    ) else {
        return false;
    };
    disjoint_text_edits(&bb, &ob, &tb)
}

/// Per-refresh memoized cache of tree entries, `.gitattributes` absence checks,
/// blobs, and conservative line spans so N hotspot changes are read once instead
/// of O(N^2) times.
pub(super) struct TextScreen {
    plain_text_cfg: bool,
    entries: HashMap<(String, String), Option<(u16, String)>>,
    no_attrs: HashMap<(String, String), bool>,
    blobs: HashMap<String, Option<Vec<u8>>>,
    spans: HashMap<(String, String), Option<(usize, usize)>>,
}

impl TextScreen {
    pub(super) fn new(store: &Store) -> Self {
        Self {
            plain_text_cfg: store.git.plain_text_merge_only(),
            entries: HashMap::new(),
            no_attrs: HashMap::new(),
            blobs: HashMap::new(),
            spans: HashMap::new(),
        }
    }

    pub(super) fn plain_text_cfg(&self) -> bool {
        self.plain_text_cfg
    }

    fn tree_entry(&mut self, store: &Store, tree: &str, path: &str) -> Option<(u16, String)> {
        let key = (tree.to_string(), path.to_string());
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        let fetched = store
            .git
            .tree_entries_inside(tree, &[path])
            .and_then(|mut v| v.pop())
            .flatten();
        self.entries.insert(key, fetched.clone());
        fetched
    }

    /// True only when `tree` has no `.gitattributes` file at root or on any
    /// ancestor directory of `path`.
    fn no_attrs_for(&mut self, store: &Store, tree: &str, path: &str) -> bool {
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        let key = (tree.to_string(), dir.to_string());
        if let Some(&ok) = self.no_attrs.get(&key) {
            return ok;
        }
        let mut checks = vec![".gitattributes".to_string()];
        for d in ancestor_dirs(path) {
            checks.push(format!("{d}/.gitattributes"));
        }
        let refs: Vec<&str> = checks.iter().map(String::as_str).collect();
        let ok = store
            .git
            .tree_entries_inside(tree, &refs)
            .is_some_and(|v| v.iter().all(Option::is_none));
        self.no_attrs.insert(key, ok);
        ok
    }

    fn blob(&mut self, store: &Store, oid: &str) -> Option<&[u8]> {
        if !self.blobs.contains_key(oid) {
            let bytes = store
                .git
                .blob_bytes_inside(oid, MAX_QUICK_BLOB)
                .filter(|b| !b.contains(&0));
            self.blobs.insert(oid.to_string(), bytes);
        }
        self.blobs.get(oid).and_then(Option::as_deref)
    }

    fn span(&mut self, store: &Store, base_oid: &str, side_oid: &str) -> Option<(usize, usize)> {
        let key = (base_oid.to_string(), side_oid.to_string());
        if let Some(&cached) = self.spans.get(&key) {
            return cached;
        }
        let res = if self.blob(store, base_oid).is_some() && self.blob(store, side_oid).is_some() {
            let b_bytes = self.blobs[base_oid].as_deref()?;
            let s_bytes = self.blobs[side_oid].as_deref()?;
            let b: Vec<&[u8]> = b_bytes.split_inclusive(|&c| c == b'\n').collect();
            let s: Vec<&[u8]> = s_bytes.split_inclusive(|&c| c == b'\n').collect();
            Some(edit_span(&b, &s))
        } else {
            None
        };
        self.spans.insert(key, res);
        res
    }

    /// Fast path proving `merge3(base, ours, theirs)` is clean without spawning
    /// `git merge-tree`, when `ours_diff` (`diff(base, ours)`) only modifies
    /// regular text files and every file touched by both sides has strictly
    /// separated line edits under plain default text merge rules.
    pub(super) fn quick_pair_clean(
        &mut self,
        store: &Store,
        base: &str,
        ours: &str,
        theirs: &str,
        ours_diff: &[DiffEntry],
    ) -> bool {
        if !self.plain_text_cfg || ours_diff.is_empty() {
            return false;
        }
        if ours_diff
            .iter()
            .any(|e| e.kind != DiffKind::Modified || e.link)
        {
            return false;
        }
        for e in ours_diff {
            let p = e.path.as_str();
            let (Some((bm, bo)), Some((om, oo)), Some((tm, to))) = (
                self.tree_entry(store, base, p),
                self.tree_entry(store, ours, p),
                self.tree_entry(store, theirs, p),
            ) else {
                return false;
            };
            if bm != om || om != tm || !matches!(bm, 0o100644 | 0o100755) {
                return false;
            }
            if to == bo || to == oo {
                continue;
            }
            if !self.no_attrs_for(store, base, p)
                || !self.no_attrs_for(store, ours, p)
                || !self.no_attrs_for(store, theirs, p)
            {
                return false;
            }
            let (Some(os), Some(ts)) = (self.span(store, &bo, &oo), self.span(store, &bo, &to))
            else {
                return false;
            };
            if !spans_disjoint(os, ts) {
                return false;
            }
        }
        true
    }

    /// Fast path for two same-base changes `(x, y)` when `main` also modified
    /// the hotspot file(s): proves BOTH `merge3(base, y, x_onto)` AND
    /// `merge3(base, x, y_onto)` are clean whenever `main`, `x`, and `y` touch
    /// pairwise strictly separated line spans on every file in `x_diff ∪ y_diff`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quick_triple_clean(
        &mut self,
        store: &Store,
        base: &str,
        main_tree: &str,
        x_tree: &str,
        y_tree: &str,
        x_diff: &[DiffEntry],
        y_diff: &[DiffEntry],
    ) -> bool {
        if !self.plain_text_cfg || x_diff.is_empty() || y_diff.is_empty() {
            return false;
        }
        if x_diff
            .iter()
            .chain(y_diff)
            .any(|e| e.kind != DiffKind::Modified || e.link)
        {
            return false;
        }
        let mut seen = HashSet::with_capacity(x_diff.len() + y_diff.len());
        for e in x_diff.iter().chain(y_diff) {
            let p = e.path.as_str();
            if !seen.insert(p) {
                continue;
            }
            let (Some((bm, bo)), Some((mm, mo)), Some((xm, xo)), Some((ym, yo))) = (
                self.tree_entry(store, base, p),
                self.tree_entry(store, main_tree, p),
                self.tree_entry(store, x_tree, p),
                self.tree_entry(store, y_tree, p),
            ) else {
                return false;
            };
            if bm != mm || mm != xm || xm != ym || !matches!(bm, 0o100644 | 0o100755) {
                return false;
            }
            if !self.no_attrs_for(store, base, p) || !self.no_attrs_for(store, main_tree, p) {
                return false;
            }
            let changed: Vec<&str> = [mo.as_str(), xo.as_str(), yo.as_str()]
                .into_iter()
                .filter(|&oid| oid != bo.as_str())
                .collect();
            if changed.len() <= 1 || (changed.len() == 2 && changed[0] == changed[1]) {
                continue;
            }
            let mut spans = Vec::with_capacity(changed.len());
            for oid in changed {
                let Some(sp) = self.span(store, &bo, oid) else {
                    return false;
                };
                spans.push(sp);
            }
            for i in 0..spans.len() {
                for j in (i + 1)..spans.len() {
                    if !spans_disjoint(spans[i], spans[j]) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::disjoint_text_edits;

    #[test]
    fn disjoint_text_edits_handles_boundaries_and_repeated_lines() {
        let base = b"0\n1\n2\n3\n4\n";
        assert!(disjoint_text_edits(
            base,
            b"A\n1\n2\n3\n4\n",
            b"0\n1\nB\n3\n4\n"
        ));
        assert!(!disjoint_text_edits(
            base,
            b"A\n1\n2\n3\n4\n",
            b"0\nB\n2\n3\n4\n"
        ));
        assert!(!disjoint_text_edits(
            base,
            b"A\n1\n2\n3\n4\n",
            b"C\n1\n2\n3\n4\n"
        ));
        // Binary NUL byte rejected.
        assert!(!disjoint_text_edits(
            b"0\n1\n2\n\0\n4\n",
            b"A\n1\n2\n\0\n4\n",
            b"0\n1\n2\n\0\nB\n"
        ));
        // Repeated boundary lines widen conservatively.
        assert!(!disjoint_text_edits(
            b"x\nx\nx\ny\n",
            b"x\nx\ny\n",
            b"X\nx\nx\ny\n"
        ));
        assert!(disjoint_text_edits(
            b"x\nx\nx\ny\nz\n",
            b"x\nx\ny\nz\n",
            b"x\nx\nx\ny\nZ\n"
        ));
        // Empty base rejected conservatively.
        assert!(!disjoint_text_edits(b"", b"a\n", b"b\n"));
    }
}
