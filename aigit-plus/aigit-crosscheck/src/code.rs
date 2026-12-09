//! 代码里的名字：图（`aigit-graph`）知道这个文件，就用图里这一行上的定义和引用，注释、字符串里
//! 碰巧同名的不算；图说“不知道”的文件（不支持的语言、解析不了），照旧按文本切名字。

use crate::Result;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{MIN_NAME, names_at, within_at};
use crate::resolve::{LangKey, lang_key};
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
                    .filter_map(|(pos, n)| {
                        let w = within_at(text, pos);
                        if !defs && w == "code" && is_text_field_syntax(text, pos, n.len()) {
                            return None;
                        }
                        Some(Name {
                            name: n.to_string(),
                            kind: None,
                            form: None,
                            qualifier: None,
                            within: w,
                        })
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

/// 提交的树里，图不知道（或解析失败）的同语言文件中含 `name` 的每一行。
pub fn text_lines_in_lang(
    repo: &Repo,
    g: &Graph,
    commit: &str,
    lang: &LangKey,
    name: &str,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (path, _, text) in repo.lines_with(commit, &[name])? {
        if known(g, &path).is_some() || lang_key(&path) != *lang {
            continue;
        }
        if names_at(&text).any(|(_, n)| n == name) {
            out.push((path, text));
        }
    }
    Ok(out)
}

/// 文本回退路径下过滤明显的字段语法：`x.name`（不跟 `(`）以及 `name:`（单冒号而非 `::`）。
fn is_text_field_syntax(line: &str, pos: usize, name_len: usize) -> bool {
    let bytes = line.as_bytes();
    let end = (pos + name_len).min(bytes.len());
    let prev = bytes[..pos]
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| (i, bytes[i]));
    let next = bytes[end..]
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|off| (end + off, bytes[end + off]));

    // 字段访问 `x.name`（后面不跟 `(`；排除 `..name` 范围语法）。
    if let Some((i, b'.')) = prev
        && bytes.get(i.wrapping_sub(1)) != Some(&b'.')
        && !matches!(next, Some((_, b'(')))
    {
        return true;
    }
    // 字段初始化/模式 `name:`（紧跟单冒号，排除 `::`）。
    if let Some((i, b':')) = next
        && bytes.get(i + 1) != Some(&b':')
        && !matches!(prev, Some((_, b':')))
    {
        return true;
    }
    false
}

/// 按 `(语言分组, 名字)` 查哪些名字出现在提交的树里同语言文件的代码中。
/// 图知道的语言查图里该语言的 defs/refs（仅当该语言存在解析失败文件时补查那些文件的文本）；
/// 图不知道的语言按同语言扩展名过滤 `git grep`。
pub fn present_in_lang(
    repo: &Repo,
    g: &Graph,
    commit: &str,
    queries: &[(LangKey, &str)],
) -> Result<HashSet<(LangKey, String)>> {
    let mut res: HashSet<(LangKey, String)> = HashSet::new();
    let mut need_grep: HashMap<&str, HashSet<LangKey>> = HashMap::new();
    let unknown_langs: HashSet<LangKey> = g
        .unknown_files()
        .into_iter()
        .map(|f| lang_key(&f.path))
        .collect();

    for (lang, name) in queries {
        if res.contains(&(lang.clone(), (*name).to_string())) {
            continue;
        }
        match lang {
            LangKey::Graph(_) => {
                let in_graph = g.defs_of(name).iter().any(|d| lang_key(&d.path) == *lang)
                    || g.refs_of(name).iter().any(|r| lang_key(&r.path) == *lang);
                if in_graph {
                    res.insert((lang.clone(), (*name).to_string()));
                } else if unknown_langs.contains(lang) {
                    need_grep.entry(*name).or_default().insert(lang.clone());
                }
            }
            LangKey::Ext(_) => {
                need_grep.entry(*name).or_default().insert(lang.clone());
            }
        }
    }
    if need_grep.is_empty() {
        return Ok(res);
    }
    let list: Vec<&str> = need_grep.keys().copied().collect();
    for (path, _, text) in repo.lines_with(commit, &list)? {
        if known(g, &path).is_some() {
            continue;
        }
        let path_lang = lang_key(&path);
        for (_, n) in names_at(&text) {
            if let Some(langs) = need_grep.get(n)
                && langs.contains(&path_lang)
            {
                res.insert((path_lang.clone(), n.to_string()));
            }
        }
    }
    Ok(res)
}
