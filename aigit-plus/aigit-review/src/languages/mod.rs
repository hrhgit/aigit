//! The only layer that reads syntax. A grammar describes spellings and
//! boundaries. The shared walkers lower one graph parse into owned facts.
mod conditions;
mod go;
mod names;
mod python;
mod rust;
mod statements;
mod tree;
mod typescript;

use crate::facts::{Call, Function, Types};
use aigit_graph::{
    Lang as GraphLang, Ref, RefForm, RefKind, UnknownReason, parse::parse_with_tree,
};
use aigit_plugin_kit::{Result, err};
use conditions::comparison;
use std::collections::{BTreeMap, BTreeSet};
use tree::*;
use tree_sitter::{Node, Parser};

// Keep the set of review languages independent from the dependency graph.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lang {
    Graph(GraphLang),
    Go,
}

impl Lang {
    pub fn family(self) -> Self {
        match self {
            Self::Graph(lang) => Self::Graph(lang.family()),
            Self::Go => Self::Go,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Graph(lang) => lang.as_str(),
            Self::Go => "go",
        }
    }
}

fn grammar(lang: Lang) -> &'static dyn Grammar {
    match lang {
        Lang::Go => &go::Go,
        Lang::Graph(GraphLang::Rust) => &rust::Rust,
        Lang::Graph(GraphLang::Python) => &python::Python,
        Lang::Graph(GraphLang::TypeScript | GraphLang::Tsx) => &typescript::TypeScript,
    }
}

pub fn family(name: &str) -> Result<Lang> {
    match name {
        "go" => Ok(Lang::Go),
        "rust" => Ok(Lang::Graph(GraphLang::Rust)),
        "python" => Ok(Lang::Graph(GraphLang::Python)),
        "typescript" | "javascript" => Ok(Lang::Graph(GraphLang::TypeScript)),
        _ => err(
            "unknown_language",
            format!("不支持的语言 {name}。可用 go、rust、python、typescript（含 javascript）"),
        ),
    }
}

pub fn for_path(path: &str) -> Option<Lang> {
    let lang = if path.ends_with(".go") {
        Lang::Go
    } else {
        Lang::Graph(GraphLang::from_path(path)?)
    };
    let name = path.rsplit('/').next()?;
    if path.split('/').any(|d| matches!(d, "tests" | "testing"))
        || grammar(lang).skip_file(path, name)
    {
        return None;
    }
    Some(lang)
}

pub fn qualify(lang: Lang, functions: &mut [Function]) {
    names::qualify(grammar(lang), functions)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Logic {
    And,
    Or,
}

struct Definition<'t> {
    node: Node<'t>,
    body: Node<'t>,
    name: String,
    symbol: String,
    types: Types,
    method: bool,
    predicate: bool,
}

impl<'t> Definition<'t> {
    fn new(node: Node<'t>, body: Node<'t>, name: Node, owner: &str, s: &str) -> Self {
        let symbol = text(name, s).to_owned();
        Self {
            node,
            body,
            name: format!("{owner}{symbol}"),
            symbol,
            types: Types::new(),
            method: false,
            predicate: false,
        }
    }
}

trait Grammar {
    fn skip_file(&self, path: &str, name: &str) -> bool;
    fn definitions<'t>(&self, root: Node<'t>, s: &str, out: &mut Vec<Definition<'t>>);
    fn skip(&self, n: Node, s: &str) -> bool;
    fn opaque(&self, _n: Node) -> bool {
        false
    }
    fn statement(&self, _n: Node) -> bool {
        true
    }
    fn block(&self, n: Node) -> bool;
    fn conditional(&self, n: Node) -> bool {
        matches!(n.kind(), "if_statement" | "while_statement")
    }
    // A guard returns its condition and whether it explicitly returns false.
    fn guard<'t>(&self, n: Node<'t>, _s: &str) -> Option<(Node<'t>, bool)> {
        if n.kind() != "if_statement" || field(n, "alternative").is_some() {
            return None;
        }
        let branch = field(n, "consequence")?;
        let exit = if self.block(branch) {
            last_child(branch)?
        } else {
            branch
        };
        if !matches!(
            exit.kind(),
            "return_statement"
                | "continue_statement"
                | "break_statement"
                | "raise_statement"
                | "throw_statement"
        ) {
            return None;
        }
        Some((
            field(n, "condition")?,
            exit.kind() == "return_statement"
                && first_child(exit).is_some_and(|v| v.kind() == "false"),
        ))
    }
    fn tail<'t>(&self, n: Node<'t>) -> Option<Node<'t>> {
        if n.kind() == "return_statement" {
            first_child(n)
        } else {
            None
        }
    }
    fn closure(&self, n: Node) -> bool;
    // A binding with no value invalidates an earlier alias.
    fn binding<'t>(&self, n: Node<'t>) -> Option<(Node<'t>, Option<Node<'t>>)>;
    fn logic(&self, n: Node, s: &str) -> Option<Logic>;
    fn negated<'t>(&self, n: Node<'t>, s: &str) -> Option<Node<'t>>;
    fn atom(&self, n: Node, s: &str, negative: &mut bool) -> Option<String>;
    fn variable(&self, n: Node, s: &str) -> bool;
    fn literal(&self, n: Node) -> bool;
    fn mutation(&self, n: Node, s: &str) -> Option<(String, String)>;
    fn generic(&self, name: &str) -> bool;
}

#[derive(Default)]
pub struct Reader {
    parser: Parser,
}

impl Reader {
    pub fn parse(
        &mut self,
        lang: Lang,
        path: &str,
        bytes: &[u8],
    ) -> std::result::Result<Vec<Function>, UnknownReason> {
        let (tree, refs) = match lang {
            Lang::Graph(lang) => {
                let (tree, graph) = parse_with_tree(&mut self.parser, lang, bytes)?;
                (tree, graph.refs)
            }
            Lang::Go => (go::parse(&mut self.parser, bytes)?, Vec::new()),
        };
        if tree.root_node().has_error() {
            return Err(UnknownReason::ParseError);
        }
        let src = std::str::from_utf8(bytes).map_err(|_| UnknownReason::Binary)?;
        let grammar = grammar(lang);
        let mut items = Vec::new();
        grammar.definitions(tree.root_node(), src, &mut items);
        let mut calls = BTreeMap::<usize, Vec<&Ref>>::new();
        for r in &refs {
            if r.kind == RefKind::Call {
                for &l in &r.lines {
                    calls.entry(l as usize).or_default().push(r);
                }
            }
        }
        Ok(items
            .into_iter()
            .map(|item| {
                let mut sites = BTreeMap::<Call, BTreeSet<usize>>::new();
                for (&l, refs) in calls.range(line(item.body)..=end(item.body)) {
                    for r in refs {
                        let call = Call {
                            name: r.name.clone(),
                            method: matches!(r.form, Some(RefForm::Method | RefForm::Member)),
                        };
                        sites.entry(call).or_default().insert(l);
                    }
                }
                if lang == Lang::Go {
                    go::calls(&item, src, &mut sites);
                }
                Function {
                    path: path.to_owned(),
                    name: item.name,
                    symbol: item.symbol,
                    method: item.method,
                    predicate: item.predicate,
                    start: line(item.node),
                    code: text(item.node, src).to_owned(),
                    calls: sites,
                    chains: conditions::collect(grammar, item.body, src),
                    blocks: statements::collect(grammar, item.body, item.types, src),
                    changed: false,
                    previous: None,
                }
            })
            .collect())
    }
}
