//! 代码里的名字：图（`aigit-graph`）知道这个文件，就用图里这一行上的定义和引用，注释、字符串里
//! 碰巧同名的不算；图说“不知道”的文件（不支持的语言、解析不了），照旧按文本切名字。

use crate::Result;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{MIN_NAME, names_at, within_at};
use aigit_graph::{FileGraph, Graph, RefForm, RefKind};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// 这次检查要看的几棵树的图：主干的整个建一次，别的提交从主干的图按 `git diff-tree` 增量算。
/// 图按文件内容缓存在 `<数据目录>/graph/`，和别的插件共用。
pub struct Trees {
    repo: aigit_graph::Repo,
    main: Rc<Graph>,
    graphs: HashMap<String, Rc<Graph>>,
}

impl Trees {
    pub fn new(repo: &Repo, main: &str) -> Result<Self> {
        let repo = repo.graph_repo();
        let main_graph = Rc::new(Graph::build(&repo, main)?);
        let mut graphs = HashMap::new();
        graphs.insert(main.to_string(), main_graph.clone());
        Ok(Self {
            repo,
            main: main_graph,
            graphs,
        })
    }

    /// 一个提交的图。
    pub fn get(&mut self, commit: &str) -> Result<Rc<Graph>> {
        if let Some(g) = self.graphs.get(commit) {
            return Ok(g.clone());
        }
        let g = Rc::new(self.main.update(&self.repo, commit)?);
        self.graphs.insert(commit.to_string(), g.clone());
        Ok(g)
    }

    /// 一个提交的图；未命中缓存时优先基于已缓存的就近提交 `near` 增量算，避免滞后改动重复从主干 diff。
    pub fn get_from(&mut self, commit: &str, near: &str) -> Result<Rc<Graph>> {
        if let Some(g) = self.graphs.get(commit) {
            return Ok(g.clone());
        }
        let base = self.graphs.get(near).unwrap_or(&self.main);
        let g = Rc::new(base.update(&self.repo, commit)?);
        self.graphs.insert(commit.to_string(), g.clone());
        Ok(g)
    }

    /// 这次检查实际建过几张图（含主干）。
    pub fn built_count(&self) -> usize {
        self.graphs.len()
    }
}

/// 图知道的文件（解析成了）；不在树里或“不知道”的是 `None`。
pub fn known<'g>(g: &'g Graph, path: &str) -> Option<&'g FileGraph> {
    g.file(path).filter(|f| f.is_ok())
}

/// 一行上的一个名字。
#[derive(Debug, Clone)]
pub struct Name {
    pub name: String,
    /// 图里的引用种类；是定义或按文本切出来的是 `None`。
    pub kind: Option<RefKind>,
    /// 图里引用的调用形态（区分自由函数、实例方法、成员、类型关联）；非调用或非图文件为 `None`。
    pub form: Option<RefForm>,
    /// 源码里直接可见的限定路径前缀（如 `"crate::slots"`、`"std::fs::File"`）。
    pub qualifier: Option<String>,
    /// `code`、`comment` 或 `string`：图给的都是 `code`，按文本切的照 `names::within` 判断。
    pub within: &'static str,
}

type LineName<'a> = (&'a str, Option<RefKind>, Option<RefForm>, Option<&'a str>);

/// 文件里每一行上的名字（引用，`defs` 时也算定义），按行号查。
fn line_index(fg: &FileGraph, defs: bool) -> HashMap<u32, Vec<LineName<'_>>> {
    let mut idx: HashMap<u32, Vec<LineName<'_>>> = HashMap::new();
    for r in &fg.refs {
        for l in &r.lines {
            idx.entry(*l).or_default().push((
                &r.name,
                Some(r.kind),
                r.form,
                r.qualifier.as_deref(),
            ));
        }
    }
    if defs {
        for d in &fg.defs {
            idx.entry(d.line)
                .or_default()
                .push((&d.name, None, None, None));
        }
    }
    idx
}

/// 一个文件里给定的这些行（行号、内容）上的名字，按在这一行里出现的先后。
/// 图知道这个文件就看图，不知道就按文本切。
pub fn lines_names<'d>(
    g: &Graph,
    path: &str,
    lines: impl Iterator<Item = (u32, &'d str)>,
    defs: bool,
) -> Vec<(u32, &'d str, Vec<Name>)> {
    let Some(fg) = known(g, path) else {
        return lines
            .map(|(no, text)| {
                let names = names_at(text)
                    .map(|(pos, n)| Name {
                        name: n.to_string(),
                        kind: None,
                        form: None,
                        qualifier: None,
                        within: within_at(text, pos),
                    })
                    .collect();
                (no, text, names)
            })
            .collect();
    };
    let idx = line_index(fg, defs);
    lines
        .map(|(no, text)| {
            let mut found: Vec<(usize, Name)> = Vec::new();
            for (n, kind, form, qualifier) in idx.get(&no).into_iter().flatten() {
                // 太短的名字和按文本切时一样不算；同行不同形态/限定路径的同名引用都保留。
                if n.len() < MIN_NAME
                    || found.iter().any(|(_, x)| {
                        x.name == *n
                            && x.kind == *kind
                            && x.form == *form
                            && x.qualifier.as_deref() == *qualifier
                    })
                {
                    continue;
                }
                let pos = names_at(text)
                    .find(|(_, t)| t == n)
                    .map_or(usize::MAX, |(p, _)| p);
                found.push((
                    pos,
                    Name {
                        name: n.to_string(),
                        kind: *kind,
                        form: *form,
                        qualifier: qualifier.map(str::to_string),
                        within: "code",
                    },
                ));
            }
            found.sort_by_key(|(p, _)| *p);
            (no, text, found.into_iter().map(|(_, n)| n).collect())
        })
        .collect()
}

/// 一个文件新写的每一行上的名字（看改动之后那棵树的图）。
pub fn added_names<'d>(g: &Graph, f: &'d FileDiff, defs: bool) -> Vec<(u32, &'d str, Vec<Name>)> {
    let lines = f.added.iter().map(|(no, t)| (*no, t.as_str()));
    lines_names(g, &f.path, lines, defs)
}

/// 一个文件删掉的每一行上的名字（看改动之前那棵树的图）。
pub fn removed_names<'d>(g: &Graph, f: &'d FileDiff, defs: bool) -> Vec<(u32, &'d str, Vec<Name>)> {
    let lines = f
        .removed_no
        .iter()
        .copied()
        .zip(f.removed.iter().map(String::as_str));
    lines_names(g, &f.path, lines, defs)
}

/// 树里有要找的名字出现在代码里的一行。
pub struct CodeLine {
    pub path: String,
    pub line: u32,
    pub text: String,
    /// 这一行上要找的那些名字。
    pub names: Vec<String>,
}

/// 提交的树里，有这些名字出现在代码里的每一行。
/// 图知道的文件只算图里这一行上的定义和引用，不知道的文件按文本算。
pub fn code_lines(repo: &Repo, g: &Graph, commit: &str, names: &[&str]) -> Result<Vec<CodeLine>> {
    let wanted: HashSet<&str> = names.iter().copied().collect();
    let mut idx_cache: HashMap<String, Option<HashMap<u32, HashSet<String>>>> = HashMap::new();
    let mut res = Vec::new();
    for (path, no, text) in repo.lines_with(commit, names)? {
        let idx = idx_cache.entry(path.clone()).or_insert_with(|| {
            known(g, &path).map(|fg| {
                let mut m: HashMap<u32, HashSet<String>> = HashMap::new();
                for (l, ns) in line_index(fg, true) {
                    m.entry(l)
                        .or_default()
                        .extend(ns.into_iter().map(|(n, _, _, _)| n.to_string()));
                }
                m
            })
        });
        let found: Vec<String> = names_at(&text)
            .map(|(_, n)| n)
            .filter(|n| wanted.contains(n))
            .filter(|n| match idx {
                Some(m) => m.get(&no).is_some_and(|s| s.contains(*n)),
                None => true,
            })
            .map(str::to_string)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if !found.is_empty() {
            res.push(CodeLine {
                path,
                line: no,
                text,
                names: found,
            });
        }
    }
    Ok(res)
}

/// 这些名字里哪些还出现在提交的树的代码里。图知道的文件看图的定义和引用，不知道的文件按文本搜。
pub fn present(repo: &Repo, g: &Graph, commit: &str, names: &[&str]) -> Result<HashSet<String>> {
    let mut res: HashSet<String> = names
        .iter()
        .filter(|n| !g.defs_of(n).is_empty() || !g.refs_of(n).is_empty())
        .map(|n| n.to_string())
        .collect();
    let rest: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !res.contains(*n))
        .collect();
    if rest.is_empty() {
        return Ok(res);
    }
    for (path, _, text) in repo.lines_with(commit, &rest)? {
        if known(g, &path).is_some() {
            continue;
        }
        for (_, n) in names_at(&text) {
            if rest.contains(&n) {
                res.insert(n.to_string());
            }
        }
    }
    Ok(res)
}
