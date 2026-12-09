//! 依赖图查询：按名字、按路径、文件级传递依赖以及两张图之间的签名变化。

use crate::graph::Graph;
use crate::model::{
    DefKind, DefSite, FileStatus, Lang, NameQuery, NamedDefSite, NamedRefSite, PathQuery,
    QueryResult, RefSite, SignatureChange, UnknownFile, normalize_path,
};
use crate::sig::caller_signature_with;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tree_sitter::Parser;

impl Graph {
    /// 查名字在图里是否有任意定义（O(1)，不复制定义列表）。
    pub fn has_def(&self, name: &str) -> bool {
        self.index.has_def(name)
    }

    /// 查名字在图里是否有任意引用（O(1)，不复制引用列表）。
    pub fn has_ref(&self, name: &str) -> bool {
        self.index.has_ref(name)
    }

    /// 查名字在图里是否出现过（有定义或有引用，不复制）。
    pub fn has_symbol(&self, name: &str) -> bool {
        self.has_def(name) || self.has_ref(name)
    }

    /// 查一个名字在哪些文件里被定义（带种类、行号和签名）。
    pub fn defs_of(&self, name: &str) -> Vec<DefSite> {
        let Some(locs) = self.index.defs(name) else {
            return Vec::new();
        };
        locs.iter()
            .map(|(path, idx)| {
                let d = &self.files[path.as_ref()].defs[*idx];
                DefSite {
                    path: path.to_string(),
                    kind: d.kind,
                    line: d.line,
                    signature: d.signature.clone(),
                    container: d.container.clone(),
                }
            })
            .collect()
    }

    /// 查一个名字被哪些文件引用（带引用种类和行号）。
    pub fn refs_of(&self, name: &str) -> Vec<RefSite> {
        let Some(locs) = self.index.refs(name) else {
            return Vec::new();
        };
        locs.iter()
            .map(|(path, idx)| {
                let r = &self.files[path.as_ref()].refs[*idx];
                RefSite {
                    path: path.to_string(),
                    kind: r.kind,
                    lines: r.lines.clone(),
                    form: r.form,
                    qualifier: r.qualifier.clone(),
                }
            })
            .collect()
    }

    /// 查某文件直接依赖的其它文件（按名字匹配，不含自身，只匹配同一语言家族）。
    pub fn dependencies_of(&self, path: &str) -> Vec<String> {
        let key = normalize_path(path);
        let Some(fg) = self.files.get(&key) else {
            return Vec::new();
        };
        let Some(fam) = fg.lang_family() else {
            return Vec::new();
        };
        let mut out = BTreeSet::new();
        for r in &fg.refs {
            if let Some(locs) = self.index.defs(&r.name) {
                for (p, _) in locs {
                    if p.as_ref() != key.as_str()
                        && self.files[p.as_ref()].lang_family() == Some(fam)
                    {
                        out.insert(p.to_string());
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// 查直接引用了某文件所定义名字的其它文件（不含自身，只匹配同一语言家族）。
    pub fn dependents_of(&self, path: &str) -> Vec<String> {
        let key = normalize_path(path);
        let Some(fg) = self.files.get(&key) else {
            return Vec::new();
        };
        let Some(fam) = fg.lang_family() else {
            return Vec::new();
        };
        let mut out = BTreeSet::new();
        for d in &fg.defs {
            if let Some(locs) = self.index.refs(&d.name) {
                for (p, _) in locs {
                    if p.as_ref() != key.as_str()
                        && self.files[p.as_ref()].lang_family() == Some(fam)
                    {
                        out.insert(p.to_string());
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// 从 `roots` 出发沿依赖方向传递可达的所有文件（含存在的 `roots` 本身）。
    pub fn transitive_dependencies(&self, roots: &[&str]) -> Vec<String> {
        self.bfs(roots, |p| self.dependencies_of(p))
    }

    /// 从 `changed` 出发沿反向引用传递受影响的所有文件（含存在的 `changed` 本身）。
    pub fn transitive_dependents(&self, changed: &[&str]) -> Vec<String> {
        self.bfs(changed, |p| self.dependents_of(p))
    }

    fn bfs(&self, seeds: &[&str], next: impl Fn(&str) -> Vec<String>) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::new();
        for raw in seeds {
            let p = normalize_path(raw);
            if self.files.contains_key(&p) && seen.insert(p.clone()) {
                queue.push_back(p);
            }
        }
        while let Some(cur) = queue.pop_front() {
            for dep in next(&cur) {
                if seen.insert(dep.clone()) {
                    queue.push_back(dep);
                }
            }
        }
        seen.into_iter().collect()
    }

    /// 批量查若干名字与若干路径，返回完整 JSON 结构。
    pub fn query(&self, names: &[String], paths: &[String]) -> QueryResult {
        let name_results = names
            .iter()
            .map(|name| NameQuery {
                name: name.clone(),
                defs: self.defs_of(name),
                refs: self.refs_of(name),
            })
            .collect();
        let path_results = paths.iter().map(|p| self.query_path(p)).collect();
        let unknown = self
            .unknown_files()
            .into_iter()
            .map(|f| UnknownFile {
                path: f.path.clone(),
                blob: f.blob.clone(),
                lang: f.lang,
                reason: f
                    .reason
                    .expect("unknown file must always carry UnknownReason"),
            })
            .collect();
        QueryResult {
            ok: true,
            commit: self.commit.clone(),
            parser_version: self.parser_version,
            stats: self.stats.clone(),
            names: name_results,
            paths: path_results,
            unknown,
        }
    }

    /// 查全部路径（对应 `--all`）。
    pub fn query_all(&self, names: &[String]) -> QueryResult {
        let all_paths: Vec<String> = self.files.keys().cloned().collect();
        self.query(names, &all_paths)
    }

    fn query_path(&self, raw_path: &str) -> PathQuery {
        let key = normalize_path(raw_path);
        let Some(fg) = self.files.get(&key) else {
            return PathQuery {
                path: key,
                exists: false,
                blob: None,
                lang: None,
                status: "missing".into(),
                reason: Some("missing".into()),
                defs: Vec::new(),
                refs: Vec::new(),
                defined_in: Vec::new(),
                referenced_by: Vec::new(),
            };
        };

        let fam = fg.lang_family();
        let mut defined_in = Vec::new();
        let mut seen_defs = HashSet::new();
        if let Some(fam) = fam {
            for r in &fg.refs {
                if let Some(locs) = self.index.defs(&r.name) {
                    for (p, idx) in locs {
                        if p.as_ref() != key.as_str()
                            && self.files[p.as_ref()].lang_family() == Some(fam)
                            && seen_defs.insert((p.as_ref(), *idx))
                        {
                            let d = &self.files[p.as_ref()].defs[*idx];
                            defined_in.push(NamedDefSite {
                                name: d.name.clone(),
                                path: p.to_string(),
                                kind: d.kind,
                                line: d.line,
                                signature: d.signature.clone(),
                                container: d.container.clone(),
                            });
                        }
                    }
                }
            }
        }

        let mut referenced_by = Vec::new();
        let mut seen_refs = HashSet::new();
        if let Some(fam) = fam {
            for d in &fg.defs {
                if let Some(locs) = self.index.refs(&d.name) {
                    for (p, idx) in locs {
                        if p.as_ref() != key.as_str()
                            && self.files[p.as_ref()].lang_family() == Some(fam)
                            && seen_refs.insert((p.as_ref(), *idx))
                        {
                            let r = &self.files[p.as_ref()].refs[*idx];
                            referenced_by.push(NamedRefSite {
                                name: r.name.clone(),
                                path: p.to_string(),
                                kind: r.kind,
                                lines: r.lines.clone(),
                                form: r.form,
                                qualifier: r.qualifier.clone(),
                            });
                        }
                    }
                }
            }
        }

        let status = match fg.status {
            FileStatus::Ok => "ok",
            FileStatus::Unknown => "unknown",
        };
        PathQuery {
            path: fg.path.clone(),
            exists: true,
            blob: Some(fg.blob.clone()),
            lang: fg.lang,
            status: status.into(),
            reason: fg.reason.map(|r| r.as_str().to_string()),
            defs: fg.defs.clone(),
            refs: fg.refs.clone(),
            defined_in,
            referenced_by,
        }
    }
}

/// 比较两张图之间名字还在但调用方可见签名变了的定义（按 `(path, container, name, kind)` 配对）。
pub fn diff_signatures(base: &Graph, tip: &Graph) -> Vec<SignatureChange> {
    type GroupKey<'a> = (Option<&'a str>, &'a str, DefKind);
    let mut changes = Vec::new();
    let mut parser: Option<Parser> = None;
    let mut base_it = base.files.iter().peekable();
    for (path, tip_fg) in &tip.files {
        if !tip_fg.is_ok() {
            continue;
        }
        while let Some(&(bp, _)) = base_it.peek() {
            if bp.as_str() < path.as_str() {
                base_it.next();
            } else {
                break;
            }
        }
        let Some(&(bp, base_fg)) = base_it.peek() else {
            break;
        };
        if bp != path {
            continue;
        }
        if Arc::ptr_eq(base_fg, tip_fg) || !base_fg.is_ok() || base_fg.blob == tip_fg.blob {
            continue;
        }
        let mut base_groups: BTreeMap<GroupKey<'_>, Vec<(u32, &str)>> = BTreeMap::new();
        for d in &base_fg.defs {
            base_groups
                .entry((d.container.as_deref(), d.name.as_str(), d.kind))
                .or_default()
                .push((d.line, d.signature.as_str()));
        }
        let mut tip_groups: BTreeMap<GroupKey<'_>, Vec<(u32, &str)>> = BTreeMap::new();
        for d in &tip_fg.defs {
            tip_groups
                .entry((d.container.as_deref(), d.name.as_str(), d.kind))
                .or_default()
                .push((d.line, d.signature.as_str()));
        }
        for ((container, name, kind), old_list) in base_groups {
            let Some(new_list) = tip_groups.get(&(container, name, kind)) else {
                continue;
            };
            let new_sigs: HashSet<&str> = new_list.iter().map(|(_, s)| *s).collect();
            let old_sigs: HashSet<&str> = old_list.iter().map(|(_, s)| *s).collect();
            let removed: Vec<(u32, &str)> = old_list
                .into_iter()
                .filter(|(_, s)| !new_sigs.contains(*s))
                .collect();
            let added: Vec<(u32, &str)> = new_list
                .iter()
                .copied()
                .filter(|(_, s)| !old_sigs.contains(*s))
                .collect();
            if removed.is_empty() || added.is_empty() {
                continue;
            }
            let (removed, added) = match tip_fg.lang {
                Some(lang) => filter_caller_equal(
                    parser.get_or_insert_with(Parser::new),
                    lang,
                    kind,
                    removed,
                    added,
                ),
                None => (removed, added),
            };
            for ((old_line, old_sig), (new_line, new_sig)) in removed.into_iter().zip(added) {
                changes.push(SignatureChange {
                    name: name.to_string(),
                    path: path.clone(),
                    kind,
                    container: container.map(str::to_string),
                    old_signature: old_sig.to_string(),
                    new_signature: new_sig.to_string(),
                    old_line,
                    new_line,
                });
            }
        }
    }
    changes
}

type SigEntry<'a> = (u32, &'a str);

/// 过滤掉原始文本不同但调用方可见签名一致的配对（如 Rust 形参加 `mut`、改形参名、多行折行）。
fn filter_caller_equal<'a>(
    parser: &mut Parser,
    lang: Lang,
    kind: DefKind,
    removed: Vec<SigEntry<'a>>,
    added: Vec<SigEntry<'a>>,
) -> (Vec<SigEntry<'a>>, Vec<SigEntry<'a>>) {
    let old_keys: Vec<String> = removed
        .iter()
        .map(|(_, s)| caller_signature_with(parser, lang, kind, s))
        .collect();
    let new_keys: Vec<String> = added
        .iter()
        .map(|(_, s)| caller_signature_with(parser, lang, kind, s))
        .collect();
    let mut new_counts: HashMap<&str, usize> = HashMap::new();
    for k in &new_keys {
        *new_counts.entry(k.as_str()).or_default() += 1;
    }
    let mut old_counts: HashMap<&str, usize> = HashMap::new();
    for k in &old_keys {
        *old_counts.entry(k.as_str()).or_default() += 1;
    }
    let mut out_removed = Vec::new();
    for (entry, k) in removed.into_iter().zip(&old_keys) {
        if let Some(cnt) = new_counts.get_mut(k.as_str())
            && *cnt > 0
        {
            *cnt -= 1;
            continue;
        }
        out_removed.push(entry);
    }
    let mut out_added = Vec::new();
    for (entry, k) in added.into_iter().zip(&new_keys) {
        if let Some(cnt) = old_counts.get_mut(k.as_str())
            && *cnt > 0
        {
            *cnt -= 1;
            continue;
        }
        out_added.push(entry);
    }
    (out_removed, out_added)
}
