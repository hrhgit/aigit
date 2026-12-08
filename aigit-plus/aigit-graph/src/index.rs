//! 写时复制分层倒排索引。
//!
//! - 基底 `LazyBase` 持有构图时的文件表指针列表，仅在首次按名字查询时构建 `BaseIndex`，
//!   之后由原图和所有经 `Graph::update` 派生出的图通过 `Arc` 共享，完全不复制整张倒排表。
//! - `Graph::update` / `Graph::update_in_place` 只记录相对基底发生增删改的文件（`deltas`）；
//!   仅当派生图实际被按名字查询时，才为受影响的少量名字按需物化轻量 `Overlay`。

use crate::model::FileGraph;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

/// 倒排表里的一条位置记录：`(路径, 文件内 defs/refs 下标)`。
pub(crate) type Loc = (Arc<str>, usize);

#[derive(Debug)]
struct BaseIndex {
    defs: HashMap<String, Vec<Loc>>,
    refs: HashMap<String, Vec<Loc>>,
}

impl BaseIndex {
    fn build(source: &[(Arc<str>, Arc<FileGraph>)]) -> Self {
        let mut defs: HashMap<String, Vec<Loc>> = HashMap::with_capacity(source.len() * 2);
        let mut refs: HashMap<String, Vec<Loc>> = HashMap::with_capacity(source.len() * 2);
        for (path, fg) in source {
            if !fg.is_ok() {
                continue;
            }
            for (idx, d) in fg.defs.iter().enumerate() {
                push_loc(&mut defs, &d.name, path, idx);
            }
            for (idx, r) in fg.refs.iter().enumerate() {
                push_loc(&mut refs, &r.name, path, idx);
            }
        }
        Self { defs, refs }
    }
}

fn push_loc(map: &mut HashMap<String, Vec<Loc>>, name: &str, path: &Arc<str>, idx: usize) {
    if let Some(list) = map.get_mut(name) {
        list.push((Arc::clone(path), idx));
    } else {
        map.insert(name.to_string(), vec![(Arc::clone(path), idx)]);
    }
}

#[derive(Debug)]
struct LazyBase {
    /// 与基底构图时 `BTreeMap` 顺序一致的文件列表，供首次查索引时按需构建有序倒排表。
    source: Vec<(Arc<str>, Arc<FileGraph>)>,
    index: OnceLock<BaseIndex>,
}

impl LazyBase {
    fn index(&self) -> &BaseIndex {
        self.index.get_or_init(|| BaseIndex::build(&self.source))
    }
}

#[derive(Debug)]
struct Overlay {
    /// 仅包含相对基底变动过的名字：`Some(v)` 为最新有序列表，`None` 为已删空。
    defs: HashMap<String, Option<Vec<Loc>>>,
    refs: HashMap<String, Option<Vec<Loc>>>,
}

type DeltaPair = (Option<Arc<FileGraph>>, Option<Arc<FileGraph>>);

/// 叠在不可变共享基底之上的增量倒排索引。
#[derive(Debug)]
pub(crate) struct LayeredIndex {
    base: Arc<LazyBase>,
    /// 相对 `base` 发生过增删改的路径：`path -> (base 时的 FileGraph, 当前 FileGraph)`。
    deltas: HashMap<Arc<str>, DeltaPair>,
    /// 仅在 `deltas` 非空且首次按名字查询时按需物化。
    overlay: OnceLock<Arc<Overlay>>,
}

impl Clone for LayeredIndex {
    fn clone(&self) -> Self {
        let overlay = OnceLock::new();
        if let Some(ov) = self.overlay.get() {
            let _ = overlay.set(Arc::clone(ov));
        }
        Self {
            base: Arc::clone(&self.base),
            deltas: self.deltas.clone(),
            overlay,
        }
    }
}

impl LayeredIndex {
    /// 从构图完成的文件表创建新基底（延迟构建倒排表，O(N) 只复制 `Arc` 指针）。
    pub(crate) fn from_files(files: &BTreeMap<String, Arc<FileGraph>>) -> Self {
        let source = files
            .iter()
            .map(|(p, fg)| (Arc::from(p.as_str()), Arc::clone(fg)))
            .collect();
        Self {
            base: Arc::new(LazyBase {
                source,
                index: OnceLock::new(),
            }),
            deltas: HashMap::new(),
            overlay: OnceLock::new(),
        }
    }

    /// 记录单个路径相对上一次状态的变化（增、删、改），不触碰基底倒排表。
    pub(crate) fn apply_change(
        &mut self,
        path: &str,
        old_fg: Option<Arc<FileGraph>>,
        new_fg: Option<Arc<FileGraph>>,
    ) {
        if same_opt_fg(&old_fg, &new_fg) {
            return;
        }
        self.overlay = OnceLock::new();
        if let Some(pair) = self.deltas.get_mut(path) {
            pair.1 = new_fg;
            if same_opt_fg(&pair.0, &pair.1) {
                self.deltas.remove(path);
            }
            return;
        }
        let key: Arc<str> = Arc::from(path);
        match self.deltas.entry(key) {
            Entry::Vacant(e) => {
                e.insert((old_fg, new_fg));
            }
            Entry::Occupied(mut e) => {
                e.get_mut().1 = new_fg;
                if same_opt_fg(&e.get().0, &e.get().1) {
                    e.remove();
                }
            }
        }
    }

    /// 连续多次原地更新使改动文件数超过整棵树一半时重建基底，防止叠加层无限膨胀。
    pub(crate) fn maybe_compact(&mut self, files: &BTreeMap<String, Arc<FileGraph>>) {
        if self.deltas.len() > files.len() / 2 + 64 {
            *self = Self::from_files(files);
        }
    }

    /// 查一个名字的所有定义位置（有序，零复制）。
    pub(crate) fn defs(&self, name: &str) -> Option<&[Loc]> {
        if !self.deltas.is_empty()
            && let Some(entry) = self.materialize_overlay().defs.get(name)
        {
            return entry.as_deref();
        }
        self.base.index().defs.get(name).map(Vec::as_slice)
    }

    /// 查一个名字的所有引用位置（有序，零复制）。
    pub(crate) fn refs(&self, name: &str) -> Option<&[Loc]> {
        if !self.deltas.is_empty()
            && let Some(entry) = self.materialize_overlay().refs.get(name)
        {
            return entry.as_deref();
        }
        self.base.index().refs.get(name).map(Vec::as_slice)
    }

    pub(crate) fn has_def(&self, name: &str) -> bool {
        self.defs(name).is_some_and(|v| !v.is_empty())
    }

    pub(crate) fn has_ref(&self, name: &str) -> bool {
        self.refs(name).is_some_and(|v| !v.is_empty())
    }

    fn materialize_overlay(&self) -> &Overlay {
        self.overlay
            .get_or_init(|| Arc::new(build_overlay(self.base.index(), &self.deltas)))
    }

    #[cfg(test)]
    pub(crate) fn shares_base(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.base, &other.base)
    }

    #[cfg(test)]
    pub(crate) fn delta_count(&self) -> usize {
        self.deltas.len()
    }
}

fn same_opt_fg(a: &Option<Arc<FileGraph>>, b: &Option<Arc<FileGraph>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

fn build_overlay(base: &BaseIndex, deltas: &HashMap<Arc<str>, DeltaPair>) -> Overlay {
    let mut touched_defs: HashSet<&str> = HashSet::new();
    let mut touched_refs: HashSet<&str> = HashSet::new();
    let mut new_defs: HashMap<&str, Vec<Loc>> = HashMap::new();
    let mut new_refs: HashMap<&str, Vec<Loc>> = HashMap::new();

    for (path, (orig, cur)) in deltas {
        if let Some(fg) = orig.as_deref().filter(|f| f.is_ok()) {
            for d in &fg.defs {
                touched_defs.insert(d.name.as_str());
            }
            for r in &fg.refs {
                touched_refs.insert(r.name.as_str());
            }
        }
        if let Some(fg) = cur.as_deref().filter(|f| f.is_ok()) {
            for (idx, d) in fg.defs.iter().enumerate() {
                touched_defs.insert(d.name.as_str());
                new_defs
                    .entry(d.name.as_str())
                    .or_default()
                    .push((Arc::clone(path), idx));
            }
            for (idx, r) in fg.refs.iter().enumerate() {
                touched_refs.insert(r.name.as_str());
                new_refs
                    .entry(r.name.as_str())
                    .or_default()
                    .push((Arc::clone(path), idx));
            }
        }
    }

    Overlay {
        defs: merge_buckets(&base.defs, deltas, touched_defs, new_defs),
        refs: merge_buckets(&base.refs, deltas, touched_refs, new_refs),
    }
}

fn merge_buckets(
    base_map: &HashMap<String, Vec<Loc>>,
    deltas: &HashMap<Arc<str>, DeltaPair>,
    touched: HashSet<&str>,
    mut added: HashMap<&str, Vec<Loc>>,
) -> HashMap<String, Option<Vec<Loc>>> {
    let mut out = HashMap::with_capacity(touched.len());
    for name in touched {
        let mut list = Vec::new();
        let in_base = if let Some(base_locs) = base_map.get(name) {
            for (p, idx) in base_locs {
                if !deltas.contains_key(p.as_ref()) {
                    list.push((Arc::clone(p), *idx));
                }
            }
            true
        } else {
            false
        };
        if let Some(extra) = added.remove(name) {
            list.extend(extra);
        }
        if list.is_empty() {
            if in_base {
                out.insert(name.to_string(), None);
            }
        } else {
            list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            out.insert(name.to_string(), Some(list));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Def, DefKind, FileStatus, Lang, Ref, RefKind, UnknownReason};

    fn ok_file(path: &str, defs: &[&str], refs: &[&str]) -> Arc<FileGraph> {
        Arc::new(FileGraph {
            path: path.into(),
            blob: format!("blob-{path}"),
            lang: Some(Lang::Rust),
            status: FileStatus::Ok,
            reason: None,
            defs: defs
                .iter()
                .enumerate()
                .map(|(i, n)| Def {
                    name: (*n).into(),
                    kind: DefKind::Fn,
                    line: i as u32 + 1,
                    signature: format!("fn {n}()"),
                    container: None,
                })
                .collect(),
            refs: refs
                .iter()
                .enumerate()
                .map(|(i, n)| Ref {
                    name: (*n).into(),
                    kind: RefKind::Call,
                    lines: vec![i as u32 + 10],
                    form: None,
                    qualifier: None,
                })
                .collect(),
        })
    }

    fn unknown_file(path: &str) -> Arc<FileGraph> {
        Arc::new(FileGraph {
            path: path.into(),
            blob: format!("bad-{path}"),
            lang: Some(Lang::Rust),
            status: FileStatus::Unknown,
            reason: Some(UnknownReason::ParseError),
            defs: vec![],
            refs: vec![],
        })
    }

    fn to_pairs(locs: Option<&[Loc]>) -> Vec<(String, usize)> {
        locs.unwrap_or(&[])
            .iter()
            .map(|(p, i)| (p.to_string(), *i))
            .collect()
    }

    #[test]
    fn layered_index_shares_base_and_matches_fresh_across_edits_deletes_and_reverts() {
        let mut base_files = BTreeMap::new();
        let a1 = ok_file("a.rs", &["alpha", "shared"], &["beta"]);
        let b1 = ok_file("b.rs", &["beta", "shared"], &["alpha"]);
        base_files.insert("a.rs".into(), Arc::clone(&a1));
        base_files.insert("b.rs".into(), Arc::clone(&b1));

        let idx_base = LayeredIndex::from_files(&base_files);
        let mut idx_child = idx_base.clone();
        assert!(idx_child.shares_base(&idx_base));

        // 修改 a.rs（删掉 alpha、保留 shared、新增 gamma）、删掉 b.rs、新增 c.rs（定义 shared 并引用 gamma）。
        let mut cur_files = base_files.clone();
        let a2 = ok_file("a.rs", &["shared", "gamma"], &[]);
        let c1 = ok_file("c.rs", &["shared"], &["gamma"]);
        let old_a = cur_files.insert("a.rs".into(), Arc::clone(&a2));
        idx_child.apply_change("a.rs", old_a, Some(Arc::clone(&a2)));
        let old_b = cur_files.remove("b.rs");
        idx_child.apply_change("b.rs", old_b, None);
        cur_files.insert("c.rs".into(), Arc::clone(&c1));
        idx_child.apply_change("c.rs", None, Some(Arc::clone(&c1)));

        // 基底保持原样且仍共享同一个 Arc<LazyBase>。
        assert!(idx_child.shares_base(&idx_base));
        assert!(idx_base.has_def("alpha"));
        assert!(idx_base.has_def("beta"));
        assert!(!idx_base.has_def("gamma"));

        // 派生索引与从头建的索引逐符号完全一致。
        let fresh = LayeredIndex::from_files(&cur_files);
        for sym in ["alpha", "beta", "gamma", "shared", "missing"] {
            assert_eq!(
                to_pairs(idx_child.defs(sym)),
                to_pairs(fresh.defs(sym)),
                "defs {sym}"
            );
            assert_eq!(
                to_pairs(idx_child.refs(sym)),
                to_pairs(fresh.refs(sym)),
                "refs {sym}"
            );
            assert_eq!(idx_child.has_def(sym), fresh.has_def(sym));
            assert_eq!(idx_child.has_ref(sym), fresh.has_ref(sym));
        }

        // 文件变为 Unknown（解析失败）时，原定义和引用全部消失。
        let a_bad = unknown_file("a.rs");
        let old_a2 = cur_files.insert("a.rs".into(), Arc::clone(&a_bad));
        idx_child.apply_change("a.rs", old_a2, Some(Arc::clone(&a_bad)));
        assert!(!idx_child.has_def("gamma"));
        assert_eq!(to_pairs(idx_child.defs("shared")), vec![("c.rs".into(), 0)]);

        // 把 a.rs 改回基底原 Arc 时，该路径自动从 deltas 中抵消。
        let old_a3 = cur_files.insert("a.rs".into(), Arc::clone(&a1));
        idx_child.apply_change("a.rs", old_a3, Some(Arc::clone(&a1)));
        assert_eq!(idx_child.delta_count(), 2); // 只剩 b.rs 与 c.rs
        let fresh2 = LayeredIndex::from_files(&cur_files);
        for sym in ["alpha", "beta", "gamma", "shared"] {
            assert_eq!(to_pairs(idx_child.defs(sym)), to_pairs(fresh2.defs(sym)));
            assert_eq!(to_pairs(idx_child.refs(sym)), to_pairs(fresh2.refs(sym)));
        }
    }
}
