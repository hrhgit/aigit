//! Conflict-refresh candidate indexing, main-independence proofs, and
//! in-process disjoint-line text checks (#4, #11, #21, #26).
use crate::git::{DiffEntry, DiffKind};
use crate::store::Store;
use std::collections::{HashMap, HashSet};

/// Upper bound on blob size read in-process for line-span conflict screening.
const MAX_QUICK_BLOB: usize = 2 * 1024 * 1024;

/// Ancestor directories of `path`, excluding root (`""`).
pub(super) fn ancestor_dirs(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

/// Ancestor directories of `path`, then `path` itself.
pub(super) fn and_up(path: &str) -> impl Iterator<Item = &str> {
    ancestor_dirs(path).chain([path])
}

/// If `path` is a `.gitattributes` file, returns the directory subtree it
/// governs (`""` for root `.gitattributes`, `"dir"` for `"dir/.gitattributes"`).
pub(super) fn attr_dir(path: &str) -> Option<&str> {
    if path == ".gitattributes" {
        Some("")
    } else {
        path.strip_suffix("/.gitattributes")
    }
}

/// Whether `path` lies inside directory `dir` (`""` means repository root).
fn dir_contains(dir: &str, path: &str) -> bool {
    if dir.is_empty() {
        !path.is_empty()
    } else {
        path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'/')
    }
}

/// Pre-indexed summary of `diff(base_tree, main_tree)` shared by all open
/// changes with the same `base_tree`.
pub(super) struct MainDiff {
    exact: HashSet<String>,
    dirs: HashSet<String>,
    del_dirs: HashSet<String>,
    add_dirs: HashSet<String>,
    dels: HashSet<String>,
    attr_dirs: Vec<String>,
    pub(super) has_add: bool,
    pub(super) has_del: bool,
}

impl MainDiff {
    pub(super) fn from_entries(entries: &[DiffEntry]) -> MainDiff {
        let mut exact = HashSet::with_capacity(entries.len());
        let mut dirs = HashSet::new();
        let mut del_dirs = HashSet::new();
        let mut add_dirs = HashSet::new();
        let mut dels = HashSet::new();
        let mut attr_dirs = vec![];
        let mut has_add = false;
        let mut has_del = false;
        for e in entries {
            exact.insert(e.path.clone());
            for d in ancestor_dirs(&e.path) {
                dirs.insert(d.to_string());
            }
            if let Some(d) = attr_dir(&e.path) {
                attr_dirs.push(d.to_string());
            }
            match e.kind {
                DiffKind::Added => {
                    has_add = true;
                    for d in ancestor_dirs(&e.path) {
                        add_dirs.insert(d.to_string());
                    }
                }
                DiffKind::Deleted => {
                    has_del = true;
                    dels.insert(e.path.clone());
                    for d in ancestor_dirs(&e.path) {
                        del_dirs.insert(d.to_string());
                    }
                }
                DiffKind::Modified => {}
            }
        }
        MainDiff {
            exact,
            dirs,
            del_dirs,
            add_dirs,
            dels,
            attr_dirs,
            has_add,
            has_del,
        }
    }

    /// True only when `diff(base, ours)` is guaranteed not to interact with
    /// `diff(base, main)` in `merge3(base, ours, main)`:
    /// - no exact or D/F path overlap,
    /// - no `.gitattributes` on either side governing a path of the other,
    /// - no directory-rename interaction (delete under `d/` vs add under `d/`).
    ///
    /// When true, `merge3(base, ours, main)` is clean and `diff(main, onto) == diff`.
    pub(super) fn is_independent(&self, diff: &[DiffEntry]) -> bool {
        if self.exact.is_empty() || diff.is_empty() {
            return true;
        }
        for e in diff {
            if self.dirs.contains(&e.path) || and_up(&e.path).any(|p| self.exact.contains(p)) {
                return false;
            }
            if self.attr_dirs.iter().any(|d| dir_contains(d, &e.path)) {
                return false;
            }
            if let Some(d) = attr_dir(&e.path) {
                if d.is_empty() {
                    return false; // root .gitattributes governs all paths in self
                }
                if self.dirs.contains(d) || self.exact.contains(d) {
                    return false;
                }
            }
            match e.kind {
                DiffKind::Added => {
                    if ancestor_dirs(&e.path).any(|d| self.del_dirs.contains(d)) {
                        return false;
                    }
                }
                DiffKind::Deleted => {
                    if ancestor_dirs(&e.path).any(|d| self.add_dirs.contains(d)) {
                        return false;
                    }
                }
                DiffKind::Modified => {}
            }
        }
        true
    }

    /// Whether `diff` deletes any path that `main` also deleted since `base`.
    /// Such a double-deleted path can trigger a cross-baseline phantom
    /// `rename/delete` conflict when another change adds or edits a similar file.
    pub(super) fn has_double_delete(&self, diff: &[DiffEntry]) -> bool {
        !self.dels.is_empty()
            && diff
                .iter()
                .any(|e| e.kind == DiffKind::Deleted && self.dels.contains(&e.path))
    }
}

/// What the candidate-pair index needs about one open change.
pub(super) struct Footprint<'a> {
    /// Both `diff(base, latest)` and (when different) `diff(main, onto_main)`.
    pub(super) diffs: [&'a [DiffEntry]; 2],
    pub(super) double_delete: bool,
    pub(super) eligible: bool,
}

impl<'a> Footprint<'a> {
    fn entries(&self) -> impl Iterator<Item = &'a DiffEntry> {
        self.diffs[0].iter().chain(self.diffs[1].iter())
    }

    fn is_empty(&self) -> bool {
        self.diffs[0].is_empty() && self.diffs[1].is_empty()
    }
}

#[derive(Default)]
struct Index<'a> {
    by_exact: HashMap<&'a str, Vec<usize>>,
    by_dir: HashMap<&'a str, Vec<usize>>,
    del_by_dir: HashMap<&'a str, Vec<usize>>,
    add_by_dir: HashMap<&'a str, Vec<usize>>,
    attr_by_dir: HashMap<&'a str, Vec<usize>>,
    root_attrs: Vec<usize>,
    double_dels: Vec<usize>,
    non_empty: Vec<usize>,
}

impl<'a> Index<'a> {
    fn push_unique(slot: &mut Vec<usize>, idx: usize) {
        if slot.last() != Some(&idx) {
            slot.push(idx);
        }
    }

    fn insert(&mut self, i: usize, fp: &Footprint<'a>) {
        if !fp.is_empty() {
            Self::push_unique(&mut self.non_empty, i);
        }
        if fp.double_delete {
            Self::push_unique(&mut self.double_dels, i);
        }
        for e in fp.entries() {
            let p = e.path.as_str();
            Self::push_unique(self.by_exact.entry(p).or_default(), i);
            for d in ancestor_dirs(p) {
                Self::push_unique(self.by_dir.entry(d).or_default(), i);
            }
            match e.kind {
                DiffKind::Deleted => {
                    for d in ancestor_dirs(p) {
                        Self::push_unique(self.del_by_dir.entry(d).or_default(), i);
                    }
                }
                DiffKind::Added => {
                    for d in ancestor_dirs(p) {
                        Self::push_unique(self.add_by_dir.entry(d).or_default(), i);
                    }
                }
                DiffKind::Modified => {}
            }
            if let Some(d) = attr_dir(p) {
                if d.is_empty() {
                    Self::push_unique(&mut self.root_attrs, i);
                } else {
                    Self::push_unique(self.attr_by_dir.entry(d).or_default(), i);
                }
            }
        }
    }

    fn probe(&self, fp: &Footprint<'a>, mut emit: impl FnMut(usize)) {
        if fp.double_delete {
            for &j in &self.non_empty {
                emit(j);
            }
        }
        if !fp.is_empty() {
            for &j in &self.double_dels {
                emit(j);
            }
            for &j in &self.root_attrs {
                emit(j);
            }
        }
        for e in fp.entries() {
            let p = e.path.as_str();
            for d in and_up(p) {
                if let Some(js) = self.by_exact.get(d) {
                    for &j in js {
                        emit(j);
                    }
                }
            }
            if let Some(js) = self.by_dir.get(p) {
                for &j in js {
                    emit(j);
                }
            }
            for d in ancestor_dirs(p) {
                if let Some(js) = self.attr_by_dir.get(d) {
                    for &j in js {
                        emit(j);
                    }
                }
            }
            match e.kind {
                DiffKind::Added => {
                    for d in ancestor_dirs(p) {
                        if let Some(js) = self.del_by_dir.get(d) {
                            for &j in js {
                                emit(j);
                            }
                        }
                    }
                }
                DiffKind::Deleted => {
                    for d in ancestor_dirs(p) {
                        if let Some(js) = self.add_by_dir.get(d) {
                            for &j in js {
                                emit(j);
                            }
                        }
                    }
                }
                DiffKind::Modified => {}
            }
            if let Some(d) = attr_dir(p) {
                if d.is_empty() {
                    for &j in &self.non_empty {
                        emit(j);
                    }
                } else {
                    if let Some(js) = self.by_dir.get(d) {
                        for &j in js {
                            emit(j);
                        }
                    }
                    if let Some(js) = self.by_exact.get(d) {
                        for &j in js {
                            emit(j);
                        }
                    }
                }
            }
        }
    }
}

/// Find all deduplicated index pairs `(x, y)` (`x < y`, both `eligible`, and
/// at least one satisfies `want`) that can potentially conflict under
/// `git merge-tree` (exact/D-F paths, cross-baseline `onto_diff`, directory
/// renames, `.gitattributes`, and double-deleted phantom renames).
///
/// Uses an O(1) generation-counter array instead of `BTreeSet`, and indexes
/// only the small `want` subset when doing scoped single-change refreshes.
pub(super) fn candidate_pairs<F: Fn(usize) -> bool>(
    items: &[Footprint<'_>],
    want: F,
) -> Vec<(usize, usize)> {
    let n = items.len();
    let wanted: Vec<usize> = (0..n).filter(|&i| items[i].eligible && want(i)).collect();
    if wanted.is_empty() {
        return vec![];
    }
    let mut pairs = vec![];
    let mut seen = vec![0u32; n];
    let mut epoch = 0u32;

    if wanted.len() * 4 <= n {
        // Small-scope fast path (#21): index only wanted items and stream-probe the rest.
        let mut idx = Index::default();
        let mut is_wanted = vec![false; n];
        for &i in &wanted {
            is_wanted[i] = true;
            idx.insert(i, &items[i]);
        }
        for (j, fp) in items.iter().enumerate() {
            if !fp.eligible {
                continue;
            }
            epoch += 1;
            let wanted_j = is_wanted[j];
            idx.probe(fp, |i| {
                if i == j || (wanted_j && i > j) || seen[i] == epoch {
                    return;
                }
                seen[i] = epoch;
                pairs.push((i.min(j), i.max(j)));
            });
        }
        pairs.sort_unstable();
        return pairs;
    }

    // Full or large-scope path: index all eligible items and probe each wanted item.
    let mut idx = Index::default();
    let mut is_wanted = vec![false; n];
    for (i, fp) in items.iter().enumerate() {
        if fp.eligible {
            idx.insert(i, fp);
            if want(i) {
                is_wanted[i] = true;
            }
        }
    }
    for &i in &wanted {
        epoch += 1;
        idx.probe(&items[i], |j| {
            if i == j || (is_wanted[j] && j < i) || seen[j] == epoch {
                return;
            }
            seen[j] = epoch;
            pairs.push((i.min(j), i.max(j)));
        });
    }
    pairs.sort_unstable();
    pairs
}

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
    let (o_lo, o_hi) = edit_span(&b, &o);
    let (t_lo, t_hi) = edit_span(&b, &t);
    o_hi < t_lo || t_hi < o_lo
}

/// Fast path proving `merge3(base, ours, theirs)` is clean without spawning
/// `git merge-tree`, when `ours_diff` (`diff(base, ours)`) only modifies
/// regular text files and every file touched by both sides has strictly
/// separated line edits under plain default text merge rules.
pub(super) fn quick_pair_clean(
    store: &Store,
    plain_text_cfg: bool,
    base: &str,
    ours: &str,
    theirs: &str,
    ours_diff: &[DiffEntry],
) -> bool {
    if !plain_text_cfg || ours_diff.is_empty() {
        return false;
    }
    if ours_diff
        .iter()
        .any(|e| e.kind != DiffKind::Modified || e.link)
    {
        return false;
    }
    let paths: Vec<&str> = ours_diff.iter().map(|e| e.path.as_str()).collect();
    let Some(b) = store.git.tree_entries_inside(base, &paths) else {
        return false;
    };
    let Some(o) = store.git.tree_entries_inside(ours, &paths) else {
        return false;
    };
    let Some(t) = store.git.tree_entries_inside(theirs, &paths) else {
        return false;
    };
    let mut attr_paths: Vec<String> = vec![".gitattributes".to_string()];
    let mut attr_seen: HashSet<String> = HashSet::new();
    attr_seen.insert(".gitattributes".to_string());
    let mut both_modified = vec![];
    for i in 0..paths.len() {
        let (Some((bm, bo)), Some((om, oo)), Some((tm, to))) = (&b[i], &o[i], &t[i]) else {
            return false;
        };
        if bm != om || om != tm || !matches!(*bm, 0o100644 | 0o100755) {
            return false;
        }
        if to != bo && to != oo {
            for d in ancestor_dirs(paths[i]) {
                let candidate = format!("{d}/.gitattributes");
                if attr_seen.insert(candidate.clone()) {
                    attr_paths.push(candidate);
                }
            }
            both_modified.push((bo.as_str(), oo.as_str(), to.as_str()));
        }
    }
    if both_modified.is_empty() {
        return true;
    }
    let attr_refs: Vec<&str> = attr_paths.iter().map(String::as_str).collect();
    let Some(attrs) = store.git.tree_entries_inside(theirs, &attr_refs) else {
        return false;
    };
    if attrs.iter().any(Option::is_some) {
        return false;
    }
    for (bo, oo, to) in both_modified {
        let (Some(bb), Some(ob), Some(tb)) = (
            store.git.blob_bytes_inside(bo, MAX_QUICK_BLOB),
            store.git.blob_bytes_inside(oo, MAX_QUICK_BLOB),
            store.git.blob_bytes_inside(to, MAX_QUICK_BLOB),
        ) else {
            return false;
        };
        if !disjoint_text_edits(&bb, &ob, &tb) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: DiffKind) -> DiffEntry {
        DiffEntry {
            path: path.to_string(),
            link: false,
            kind,
        }
    }

    fn naive_pair(a: &Footprint<'_>, b: &Footprint<'_>) -> bool {
        if !(a.eligible && b.eligible) {
            return false;
        }
        if (a.double_delete && !b.is_empty()) || (b.double_delete && !a.is_empty()) {
            return true;
        }
        let ea: Vec<&DiffEntry> = a.entries().collect();
        let eb: Vec<&DiffEntry> = b.entries().collect();
        let set_a: HashSet<&str> = ea.iter().map(|e| e.path.as_str()).collect();
        let set_b: HashSet<&str> = eb.iter().map(|e| e.path.as_str()).collect();
        if eb
            .iter()
            .any(|e| and_up(&e.path).any(|d| set_a.contains(d)))
            || ea
                .iter()
                .any(|e| and_up(&e.path).any(|d| set_b.contains(d)))
        {
            return true;
        }
        let dir_overlap = |xs: &[&DiffEntry], ys: &[&DiffEntry]| -> bool {
            let dels: HashSet<&str> = xs
                .iter()
                .filter(|e| e.kind == DiffKind::Deleted)
                .flat_map(|e| ancestor_dirs(&e.path))
                .collect();
            ys.iter()
                .filter(|e| e.kind == DiffKind::Added)
                .any(|e| ancestor_dirs(&e.path).any(|d| dels.contains(d)))
        };
        if dir_overlap(&ea, &eb) || dir_overlap(&eb, &ea) {
            return true;
        }
        let attr_hits = |xs: &[&DiffEntry], ys: &[&DiffEntry]| -> bool {
            xs.iter().filter_map(|e| attr_dir(&e.path)).any(|d| {
                ys.iter()
                    .any(|y| dir_contains(d, &y.path) || (!d.is_empty() && y.path == d))
            })
        };
        attr_hits(&ea, &eb) || attr_hits(&eb, &ea)
    }

    #[test]
    fn candidate_pairs_matches_naive_for_full_and_scoped_queries() {
        let diffs: Vec<Vec<DiffEntry>> = vec![
            vec![
                entry("a/b.rs", DiffKind::Modified),
                entry("d/x.txt", DiffKind::Added),
            ],
            vec![entry("a/c.rs", DiffKind::Modified)],
            vec![entry("a", DiffKind::Added)],
            vec![entry("d/old.txt", DiffKind::Deleted)],
            vec![entry("sub/.gitattributes", DiffKind::Modified)],
            vec![entry("sub/deep/f.txt", DiffKind::Modified)],
            vec![entry(".gitattributes", DiffKind::Deleted)],
            vec![entry("vanish.txt", DiffKind::Deleted)],
            vec![],
        ];
        let fps: Vec<Footprint<'_>> = diffs
            .iter()
            .enumerate()
            .map(|(i, d)| Footprint {
                diffs: [d.as_slice(), &[]],
                double_delete: i == 7,
                eligible: true,
            })
            .collect();
        let check = |want: &dyn Fn(usize) -> bool| {
            let got = candidate_pairs(&fps, want);
            let mut expected = vec![];
            for i in 0..fps.len() {
                for j in (i + 1)..fps.len() {
                    if (want(i) || want(j)) && naive_pair(&fps[i], &fps[j]) {
                        expected.push((i, j));
                    }
                }
            }
            assert_eq!(got, expected);
        };
        check(&|_| true);
        for single in 0..fps.len() {
            check(&|i| i == single);
        }
        check(&|i| i % 2 == 0);
    }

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
