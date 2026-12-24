//! The entire input to the search engine. No parser or language-specific nodes
//! survive extraction. A batch contains one family of comparable source files.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub struct Function {
    pub path: String,
    pub name: String,
    pub symbol: String,
    pub method: bool,
    pub predicate: bool,
    pub start: usize,
    pub code: String,
    pub calls: BTreeMap<Call, BTreeSet<usize>>,
    pub chains: Vec<Chain>,
    pub blocks: Vec<Block>,
    pub changed: bool,
    pub previous: Option<Box<Function>>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub struct Call {
    pub name: String,
    pub method: bool,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Term {
    pub span: (usize, usize),
    pub code: Box<str>,
}
pub type Chain = BTreeMap<String, BTreeSet<Term>>;

pub type Types = BTreeMap<String, String>;

pub struct Block {
    pub types: Arc<Types>,
    pub items: Vec<Statement>,
}

pub struct Statement {
    pub span: (usize, usize),
    pub mutation: Option<(String, String)>,
    pub tokens: Vec<(bool, Box<str>)>,
}

pub fn mark_changes(current: &mut [Function], old: Vec<Function>) {
    let mut by_name: BTreeMap<String, Vec<Function>> = BTreeMap::new();
    for f in old {
        by_name.entry(f.name.clone()).or_default().push(f);
    }
    // Match identical bodies first, including when an earlier edit moved the definition.
    for f in current.iter_mut() {
        f.changed = true;
        if let Some(items) = by_name.get_mut(&f.name)
            && let Some(i) = items.iter().position(|before| before.code == f.code)
        {
            items.swap_remove(i);
            f.changed = false;
        }
    }
    for f in current.iter_mut().filter(|f| f.changed) {
        if let Some(items) = by_name.get_mut(&f.name)
            && items.len() == 1
        {
            f.previous = items.pop().map(Box::new);
        }
    }
}
