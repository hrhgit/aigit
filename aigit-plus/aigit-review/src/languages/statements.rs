//! Convert blocks to token streams and field writes. Renumbering and matching
//! remain in search, so an adapter never chooses which statements match.
use super::{Grammar, tree::*};
use crate::facts::{Block, Statement, Types};
use std::sync::Arc;
use tree_sitter::Node;

struct Collector<'a> {
    grammar: &'a dyn Grammar,
    src: &'a str,
    types: Arc<Types>,
    blocks: Vec<Block>,
}

impl Collector<'_> {
    fn tokens(&self, n: Node, out: &mut Vec<(bool, Box<str>)>) {
        if comment(n) {
            return;
        }
        let variable = self.grammar.variable(n, self.src);
        if variable || n.child_count() == 0 || self.grammar.literal(n) {
            out.push((variable, text(n, self.src).into()));
            return;
        }
        let mut cursor = n.walk();
        for child in n.children(&mut cursor) {
            self.tokens(child, out);
        }
    }

    fn flush(&mut self, pending: &mut Vec<Node>) {
        if pending.len() >= 2 {
            let items = pending
                .drain(..)
                .map(|n| {
                    let mut tokens = Vec::new();
                    self.tokens(n, &mut tokens);
                    Statement {
                        span: (line(n), end(n)),
                        tokens,
                        mutation: self.grammar.mutation(n, self.src),
                    }
                })
                .collect();
            self.blocks.push(Block {
                items,
                types: Arc::clone(&self.types),
            });
        }
        pending.clear();
    }

    fn walk(&mut self, n: Node) {
        if self.grammar.opaque(n) {
            return;
        }
        let mut pending = Vec::new();
        for c in children(n) {
            if self.grammar.skip(c, self.src) {
                self.flush(&mut pending);
                continue;
            }
            if self.grammar.block(n) && self.grammar.statement(c) {
                pending.push(c);
            }
            self.walk(c);
        }
        self.flush(&mut pending);
    }
}

pub fn collect(grammar: &dyn Grammar, body: Node, types: Types, src: &str) -> Vec<Block> {
    let mut c = Collector {
        grammar,
        src,
        types: Arc::new(types),
        blocks: Vec::new(),
    };
    c.walk(body);
    c.blocks
}
