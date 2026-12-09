//! Conflict-refresh candidate indexing and main-independence proofs: what
//! can be told from paths alone (docs/core/merge-check.md).
use crate::git::{DiffEntry, DiffKind};
use std::collections::{HashMap, HashSet};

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
#[cfg(test)]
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
    /// Every directory above a path main changed (for file/directory clashes).
    dirs: HashSet<String>,
    /// Directories main emptied out: they can be renamed on main's side.
    del_dirs: HashSet<String>,
    /// Directories of the base main added files under: the other side can
    /// rename them.
    add_dirs: HashSet<String>,
    dels: HashSet<String>,
    attr_dirs: HashSet<String>,
    pub(super) has_add: bool,
    pub(super) has_del: bool,
}

/// Which of some directories a tree has. `None`: not known, and every one
/// is taken as the answer that keeps the merge.
pub(super) type DirsIn<'a> = &'a dyn Fn(&[&str]) -> Option<Vec<bool>>;

impl MainDiff {
    /// `in_main` and `in_base` say which directories the two trees have.
    pub(super) fn new(entries: &[DiffEntry], in_main: DirsIn<'_>, in_base: DirsIn<'_>) -> MainDiff {
        let mut exact = HashSet::with_capacity(entries.len());
        let mut dirs = HashSet::new();
        let mut deleted_under = HashSet::new();
        let mut added_under = HashSet::new();
        let mut dels = HashSet::new();
        let mut attr_dirs = HashSet::new();
        for e in entries {
            exact.insert(e.path.clone());
            for d in ancestor_dirs(&e.path) {
                dirs.insert(d.to_string());
            }
            if let Some(d) = attr_dir(&e.path) {
                attr_dirs.insert(d.to_string());
            }
            match e.kind {
                DiffKind::Added => {
                    added_under.extend(ancestor_dirs(&e.path).map(str::to_string));
                }
                DiffKind::Deleted => {
                    dels.insert(e.path.clone());
                    deleted_under.extend(ancestor_dirs(&e.path).map(str::to_string));
                }
                DiffKind::Modified => {}
            }
        }
        // git renames a directory only when it is gone from that side
        // (merge-ort), and only one the base had.
        let keep = |all: HashSet<String>, ask: DirsIn<'_>, want: bool| -> HashSet<String> {
            let list: Vec<&str> = all.iter().map(String::as_str).collect();
            match ask(&list) {
                Some(present) if present.len() == list.len() => list
                    .iter()
                    .zip(present)
                    .filter(|(_, p)| *p == want)
                    .map(|(d, _)| d.to_string())
                    .collect(),
                _ => all,
            }
        };
        let has_add = entries.iter().any(|e| e.kind == DiffKind::Added);
        let has_del = !dels.is_empty();
        MainDiff {
            exact,
            dirs,
            del_dirs: keep(deleted_under, in_main, false),
            add_dirs: keep(added_under, in_base, true),
            dels,
            attr_dirs,
            has_add,
            has_del,
        }
    }

    /// Whether main changed any `.gitattributes` file.
    pub(super) fn touches_attrs(&self) -> bool {
        !self.attr_dirs.is_empty()
    }

    fn under_attrs(&self, path: &str) -> bool {
        self.attr_dirs.contains("") || ancestor_dirs(path).any(|d| self.attr_dirs.contains(d))
    }

    /// True only when `diff(base, ours)` cannot interact with
    /// `diff(base, main)` in `merge3(base, ours, main)`:
    /// - no exact or D/F path overlap,
    /// - no `.gitattributes` on either side governing a path of the other,
    /// - no directory rename: ours adds under a directory main emptied, or
    ///   deletes under a directory main added to.
    ///
    /// Then every path is taken whole from one side: `merge3(base, ours,
    /// main)` is clean and `diff(main, onto) == diff`, whatever the rules.
    pub(super) fn is_independent(&self, diff: &[DiffEntry]) -> bool {
        if self.exact.is_empty() || diff.is_empty() {
            return true;
        }
        for e in diff {
            if self.dirs.contains(&e.path) || and_up(&e.path).any(|p| self.exact.contains(p)) {
                return false;
            }
            if self.under_attrs(&e.path) {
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

    /// Whether a change made on an older base is open to renames that
    /// someone else's landing would make visible to it: it touches a path
    /// main deleted (a double delete, a rename main made another file
    /// could take over), or adds under a directory main emptied (another
    /// change adding that directory's files elsewhere renames it). Such a
    /// change is checked against every other change (S8).
    pub(super) fn exposes(&self, diff: &[DiffEntry]) -> bool {
        diff.iter().any(|e| {
            self.dels.contains(&e.path)
                || (e.kind == DiffKind::Added
                    && ancestor_dirs(&e.path).any(|d| self.del_dirs.contains(d)))
        })
    }
}

/// What the candidate-pair index needs about one open change.
pub(super) struct Footprint<'a> {
    /// Both `diff(base, latest)` and (when different) `diff(main, onto_main)`.
    pub(super) diffs: [&'a [DiffEntry]; 2],
    /// Checked against every other change (`MainDiff::exposes`).
    pub(super) exposed: bool,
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
    exposed_all: Vec<usize>,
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
        if fp.exposed {
            Self::push_unique(&mut self.exposed_all, i);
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
        if fp.exposed {
            for &j in &self.non_empty {
                emit(j);
            }
        }
        if !fp.is_empty() {
            for &j in &self.exposed_all {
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
        if (a.exposed && !b.is_empty()) || (b.exposed && !a.is_empty()) {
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
                exposed: i == 7,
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
}
