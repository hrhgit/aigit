//! Resolve only unambiguous calls within the current batch.
use crate::facts::Function;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize)]
pub struct Caller {
    pub path: String,
    pub function: String,
    pub line: usize,
}

pub struct Links {
    pub outgoing: Vec<BTreeMap<usize, BTreeSet<usize>>>,
    pub incoming: Vec<Vec<Caller>>,
}

impl Links {
    pub fn new(fs: &[Function]) -> Self {
        let mut definitions = BTreeMap::new();
        for (id, f) in fs.iter().enumerate() {
            definitions
                .entry((f.symbol.as_str(), f.method))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(id));
        }
        let mut incoming = vec![Vec::new(); fs.len()];
        let mut outgoing = vec![BTreeMap::new(); fs.len()];
        for (i, f) in fs.iter().enumerate() {
            for (call, lines) in &f.calls {
                if let Some(&Some(target)) = definitions.get(&(call.name.as_str(), call.method))
                    && i != target
                {
                    outgoing[i].insert(target, lines.clone());
                    if fs[target].predicate {
                        incoming[target].push(Caller {
                            path: f.path.clone(),
                            function: f.name.clone(),
                            line: *lines.first().unwrap(),
                        });
                    }
                }
            }
        }
        Self { outgoing, incoming }
    }
}
