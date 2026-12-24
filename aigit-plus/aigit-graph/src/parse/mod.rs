//! 用 tree-sitter 从 Rust、Python、TypeScript 源码里抽定义、签名和引用。
//!
//! 语法错太多、二进制或非 UTF-8 文件一律标成 `Unknown`，不当成“没有引用”。

mod python;
mod rust;
#[cfg(test)]
mod tests;
mod typescript;

use crate::model::{Def, DefKind, FileStatus, Lang, Ref, RefForm, RefKind, UnknownReason};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use tree_sitter::{Language, Node, Parser};

/// 单份文件内容解析后的结果（不含路径和 blob 号，便于按内容缓存）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAnalysis {
    pub status: FileStatus,
    pub reason: Option<UnknownReason>,
    pub defs: Vec<Def>,
    pub refs: Vec<Ref>,
}

impl FileAnalysis {
    pub fn unknown(reason: UnknownReason) -> Self {
        Self {
            status: FileStatus::Unknown,
            reason: Some(reason),
            defs: Vec::new(),
            refs: Vec::new(),
        }
    }
}

/// 一次性解析一份源码字节。
pub fn parse_bytes(lang: Lang, bytes: &[u8]) -> FileAnalysis {
    let mut parser = Parser::new();
    parse_with_parser(&mut parser, lang, bytes)
}

/// 复用同一个 `Parser` 解析一份源码字节（适合批量解析）。
pub fn parse_with_parser(parser: &mut Parser, lang: Lang, bytes: &[u8]) -> FileAnalysis {
    match parse_with_tree(parser, lang, bytes) {
        Ok((_, analysis)) => analysis,
        Err(reason) => FileAnalysis::unknown(reason),
    }
}

/// 一次解析同时取得语法树和引用信息，供需要继续分析函数体的调用方复用。
pub fn parse_with_tree(
    parser: &mut Parser,
    lang: Lang,
    bytes: &[u8],
) -> Result<(tree_sitter::Tree, FileAnalysis), UnknownReason> {
    if bytes.contains(&0) {
        return Err(UnknownReason::Binary);
    }
    let Ok(src) = std::str::from_utf8(bytes) else {
        return Err(UnknownReason::Binary);
    };
    if parser.set_language(&ts_language(lang)).is_err() {
        return Err(UnknownReason::ParseError);
    }
    let Some(tree) = parser.parse(src, None) else {
        return Err(UnknownReason::ParseError);
    };

    let root = tree.root_node();
    let non_ws = count_non_ws(src);
    let errs = collect_error_stats(root, src);
    if is_too_broken(root, &errs, non_ws) {
        return Err(UnknownReason::ParseError);
    }

    let mut collector = Collector::default();
    match lang {
        Lang::Rust => rust::extract(root, src, &mut collector),
        Lang::Python => python::extract(root, src, &mut collector),
        Lang::TypeScript | Lang::Tsx => typescript::extract(root, src, &mut collector),
    }
    let (defs, refs) = collector.finish();

    // 非空文件有语法错且一个定义和引用都没抽出来，保守标成“不知道”。
    if (errs.error_nodes + errs.missing_nodes) > 0
        && defs.is_empty()
        && refs.is_empty()
        && non_ws > 0
    {
        return Err(UnknownReason::ParseError);
    }

    Ok((
        tree,
        FileAnalysis {
            status: FileStatus::Ok,
            reason: None,
            defs,
            refs,
        },
    ))
}

fn ts_language(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
    }
}

#[derive(Default)]
struct ErrorStats {
    error_nodes: usize,
    missing_nodes: usize,
    error_non_ws_bytes: usize,
}

fn collect_error_stats(root: Node, src: &str) -> ErrorStats {
    let mut stats = ErrorStats::default();
    if !root.has_error() {
        return stats;
    }
    let mut stack = vec![(root, false)];
    while let Some((node, in_err)) = stack.pop() {
        let is_err = node.is_error();
        if is_err {
            stats.error_nodes += 1;
            if !in_err {
                stats.error_non_ws_bytes += count_non_ws(node_text(node, src));
            }
        }
        if node.is_missing() {
            stats.missing_nodes += 1;
        }
        if node.has_error() {
            let child_in_err = in_err || is_err;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.has_error() || child.is_error() || child.is_missing() {
                    stack.push((child, child_in_err));
                }
            }
        }
    }
    stats
}

fn is_too_broken(root: Node, errs: &ErrorStats, non_ws: usize) -> bool {
    if root.is_error() {
        return true;
    }
    let total_errs = errs.error_nodes + errs.missing_nodes;
    // 错误节点阈值随文件非空白字节数线性放宽（至少 5），避免大文件因少数新语法报错整文件退化。
    let max_errs = 5usize.max(non_ws / 1000);
    if total_errs >= max_errs {
        return true;
    }
    non_ws > 0 && errs.error_non_ws_bytes * 5 >= non_ws
}

fn count_non_ws(s: &str) -> usize {
    s.bytes().filter(|b| !b.is_ascii_whitespace()).count()
}

type RefKey = (String, RefKind, Option<RefForm>, Option<String>);

/// 收集单个文件里的定义与引用。
#[derive(Default)]
pub(crate) struct Collector {
    defs: Vec<Def>,
    refs: BTreeMap<RefKey, BTreeSet<u32>>,
    containers: Vec<String>,
}

impl Collector {
    pub(crate) fn push_container(&mut self, name: String) {
        self.containers.push(name);
    }

    pub(crate) fn pop_container(&mut self) {
        self.containers.pop();
    }

    fn current_container(&self) -> Option<String> {
        (!self.containers.is_empty()).then(|| self.containers.join("::"))
    }

    pub(crate) fn add_def(&mut self, name: &str, kind: DefKind, line: u32, signature: String) {
        let name = name.trim();
        if name.is_empty() || name == "_" {
            return;
        }
        let container = self.current_container();
        self.defs.push(Def {
            name: name.to_string(),
            kind,
            line,
            signature,
            container,
        });
    }

    pub(crate) fn add_ref(&mut self, name: &str, kind: RefKind, line: u32) {
        self.add_ref_full(name, kind, line, None, None);
    }

    pub(crate) fn add_ref_full(
        &mut self,
        name: &str,
        kind: RefKind,
        line: u32,
        form: Option<RefForm>,
        qualifier: Option<String>,
    ) {
        let name = name.trim();
        if name.is_empty() || name == "_" {
            return;
        }
        let qualifier = qualifier
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty());
        self.refs
            .entry((name.to_string(), kind, form, qualifier))
            .or_default()
            .insert(line);
    }

    fn finish(self) -> (Vec<Def>, Vec<Ref>) {
        let refs = self
            .refs
            .into_iter()
            .map(|((name, kind, form, qualifier), lines)| Ref {
                name,
                kind,
                lines: lines.into_iter().collect(),
                form,
                qualifier,
            })
            .collect();
        (self.defs, refs)
    }
}

/// 函数/代码块内的局部绑定栈，用于排除形参、局部变量名、泛型参数名。
#[derive(Default)]
pub(crate) struct Scope {
    frames: Vec<HashSet<String>>,
}

impl Scope {
    pub(crate) fn push(&mut self) {
        self.frames.push(HashSet::new());
    }

    pub(crate) fn pop(&mut self) {
        self.frames.pop();
    }

    pub(crate) fn bind(&mut self, name: &str) {
        if let Some(top) = self.frames.last_mut()
            && !name.is_empty()
            && name != "_"
        {
            top.insert(name.to_string());
        }
    }

    pub(crate) fn is_local(&self, name: &str) -> bool {
        self.frames.iter().rev().any(|f| f.contains(name))
    }
}

pub(crate) fn node_text<'a>(node: Node, src: &'a str) -> &'a str {
    src.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

pub(crate) fn line_of(node: Node) -> u32 {
    node.start_position().row as u32 + 1
}

/// 空白规整成单空格，超长截短。
pub(crate) fn normalize_sig(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    const MAX_SIG: usize = 300;
    if out.chars().count() > MAX_SIG {
        out.chars().take(MAX_SIG).collect::<String>() + "…"
    } else {
        out
    }
}

/// 节点从开头到 `body` 开头之间的文本作为签名（去掉函数体/类体，规整空白）。
pub(crate) fn header_sig(
    src: &str,
    start_byte: usize,
    end_byte: usize,
    body: Option<Node>,
) -> String {
    let stop = body.map_or(end_byte, |b| b.start_byte()).min(end_byte);
    let raw = src.get(start_byte..stop).unwrap_or("");
    let raw = raw.trim_end().trim_end_matches('{').trim_end();
    normalize_sig(raw)
}

/// 取节点的定义行（多行只取第一行，单行取整行）并规整空白。
pub(crate) fn line_sig(src: &str, start_byte: usize, end_byte: usize) -> String {
    let raw = src.get(start_byte..end_byte).unwrap_or("");
    let first = raw.lines().next().unwrap_or(raw);
    normalize_sig(first)
}
