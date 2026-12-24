//! Normalize boolean expressions, aliases and early exits for all grammars.
use super::{Grammar, Logic, tree::*};
use crate::facts::{Chain, Term};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

type Bindings<'a> = BTreeMap<&'a str, [Chain; 2]>;

pub(super) fn comparison(
    n: Node,
    s: &str,
    mut op: &str,
    member: for<'a> fn(Node, &'a str) -> Option<&'a str>,
    constant: fn(Node, &str) -> bool,
    negative: &mut bool,
) -> Option<String> {
    let (mut left, mut right) = match (field(n, "left"), field(n, "right")) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            let [a, b] = children(n).as_slice().try_into().ok()?;
            (a, b)
        }
    };
    if member(right, s).is_some() {
        std::mem::swap(&mut left, &mut right);
        op = match op {
            "<" => ">",
            ">" => "<",
            ">=" => "<=",
            "<=" => ">=",
            other => other,
        };
    }
    if !constant(right, s) {
        return None;
    }
    let (relation, invert) = match op {
        "==" | "===" | "is" | "<" | ">" => (op, false),
        "!=" => ("==", true),
        "!==" => ("===", true),
        "is not" => ("is", true),
        ">=" => ("<", true),
        "<=" => (">", true),
        _ => return None,
    };
    *negative ^= invert;
    Some(format!(".{}{relation}{}", member(left, s)?, text(right, s)))
}

fn merge(into: &mut Chain, other: Chain) {
    for (k, terms) in other {
        into.entry(k).or_default().extend(terms);
    }
}

struct Collector<'a> {
    grammar: &'a dyn Grammar,
    src: &'a str,
    out: Vec<Chain>,
}

impl<'a> Collector<'a> {
    fn terms(&self, n: Node, mut negative: bool, env: &Bindings) -> Chain {
        let n = ungroup(n);
        let term = || Term {
            span: (line(n), end(n)),
            code: text(n, self.src).into(),
        };
        if n.kind() == "identifier"
            && let Some(binding) = env.get(text(n, self.src))
        {
            let mut used = binding[negative as usize].clone();
            for lines in used.values_mut() {
                lines.insert(term());
            }
            return used;
        }
        if let Some(child) = self.grammar.negated(n, self.src) {
            return self.terms(child, !negative, env);
        }
        if self.grammar.logic(n, self.src) == Some(if negative { Logic::Or } else { Logic::And }) {
            let mut chain = Chain::new();
            for child in children(n) {
                merge(&mut chain, self.terms(child, negative, env));
            }
            return chain;
        }
        self.grammar
            .atom(n, self.src, &mut negative)
            .into_iter()
            .map(|name| {
                let key = if negative { format!("!{name}") } else { name };
                (key, BTreeSet::from([term()]))
            })
            .collect()
    }

    fn block(&mut self, n: Node, env: &Bindings<'a>) {
        let mut env = env.clone();
        let mut guards = Chain::new();
        let mut rejects = Chain::new();
        let statements = children(n);
        for (i, &stmt) in statements.iter().enumerate() {
            if self.grammar.skip(stmt, self.src) {
                continue;
            }
            if let Some((cond, reject)) = self.grammar.guard(stmt, self.src) {
                let rule = self.terms(cond, true, &env);
                if reject {
                    merge(&mut rejects, rule.clone());
                } else {
                    rejects.clear();
                }
                merge(&mut guards, rule);
            } else if i + 1 == statements.len()
                && let Some(tail) = self.grammar.tail(stmt)
            {
                let rule = self.terms(tail, false, &env);
                if !rule.is_empty() && !rejects.is_empty() {
                    merge(&mut rejects, rule);
                    self.out.push(std::mem::take(&mut rejects));
                } else if rule.len() == 1 {
                    self.out.push(rule);
                }
            } else {
                rejects.clear();
            }
            self.walk(stmt, &env);
            if let Some((name, value)) = self.grammar.binding(stmt) {
                let name = text(name, self.src);
                if let Some(value) = value {
                    let values = [false, true].map(|neg| self.terms(value, neg, &env));
                    env.insert(name, values);
                } else {
                    env.remove(name);
                }
            }
        }
        if !guards.is_empty() {
            self.out.push(guards);
        }
    }

    fn walk(&mut self, n: Node, env: &Bindings<'a>) {
        let g = self.grammar;
        if g.skip(n, self.src) || g.opaque(n) {
            return;
        }
        if g.block(n) {
            return self.block(n, env);
        }
        if g.conditional(n)
            && let Some(cond) = field(n, "condition")
            && g.logic(ungroup(cond), self.src).is_none()
        {
            let rule = self.terms(cond, false, env);
            if !rule.is_empty() {
                self.out.push(rule);
            }
        }
        if g.closure(n) {
            let mut local = env.clone();
            if let Some(params) = field(n, "parameters") {
                for p in children(params) {
                    local.remove(text(field(p, "pattern").unwrap_or(p), self.src));
                }
            } else if let Some(p) = field(n, "parameter") {
                local.remove(text(p, self.src));
            }
            if let Some(body) = field(n, "body") {
                self.walk(body, &local);
            }
            return;
        }
        if let Some(op) = g.logic(n, self.src) {
            let mut parent = n.parent();
            while let Some(p) = parent
                && p.kind() == "parenthesized_expression"
            {
                parent = p.parent();
            }
            if parent.and_then(|p| g.logic(p, self.src)) != Some(op) {
                let chain = self.terms(n, op == Logic::Or, env);
                if !chain.is_empty() {
                    self.out.push(chain);
                }
            }
        }
        for child in children(n) {
            self.walk(child, env);
        }
    }
}

pub fn collect(grammar: &dyn Grammar, body: Node, src: &str) -> Vec<Chain> {
    let mut collector = Collector {
        grammar,
        src,
        out: Vec::new(),
    };
    let env = Bindings::new();
    collector.walk(body, &env);
    if !grammar.block(body) && grammar.logic(ungroup(body), src).is_none() {
        let rule = collector.terms(body, false, &env);
        if !rule.is_empty() {
            collector.out.push(rule);
        }
    }
    collector.out
}
