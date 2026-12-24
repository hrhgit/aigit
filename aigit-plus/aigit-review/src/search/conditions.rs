//! An inverted index keeps unrelated functions out of the comparison.
use super::{Detail, Finding, Kind};
use crate::facts::{Chain, Function};
use std::collections::{BTreeMap, BTreeSet, HashMap};

type Groups = BTreeMap<Vec<String>, BTreeMap<usize, Detail>>;

fn record(site: &mut Detail, chain: &Chain, common: &[String], changed: bool) {
    site.changed |= changed;
    for (k, lines) in chain {
        if common.contains(k) {
            site.spans.extend(lines.iter().map(|t| t.span));
        } else {
            site.extra.insert(k.clone());
            site.extra_spans.extend(lines.iter().map(|t| t.span));
        }
    }
}

// Ignore line movement and unrelated edits, but retain the actual inputs to
// each call. The normalized key alone would hide e.g. allows(a) -> allows(b).
fn signature(chain: &Chain) -> Vec<(&str, Vec<&str>)> {
    chain
        .iter()
        .map(|(key, terms)| {
            (
                key.as_str(),
                terms.iter().map(|t| t.code.as_ref()).collect(),
            )
        })
        .collect()
}

fn changed_chains(f: &Function) -> Vec<bool> {
    let Some(old) = &f.previous else {
        return vec![f.changed; f.chains.len()];
    };
    let mut counts = BTreeMap::<_, usize>::new();
    for chain in &old.chains {
        *counts.entry(signature(chain)).or_default() += 1;
    }
    f.chains
        .iter()
        .map(|chain| {
            if let Some(count) = counts.get_mut(&signature(chain))
                && *count > 0
            {
                *count -= 1;
                return false;
            }
            true
        })
        .collect()
}

fn common(a: &Chain, b: &Chain) -> Vec<String> {
    a.keys().filter(|k| b.contains_key(*k)).cloned().collect()
}

fn pairs(chain: &Chain) -> impl Iterator<Item = (&str, &str)> {
    chain.keys().enumerate().flat_map(move |(i, k)| {
        chain
            .keys()
            .skip(i + 1)
            .map(move |j| (k.as_str(), j.as_str()))
    })
}

struct Index<'a> {
    functions: &'a [Function],
    changed: Vec<Vec<bool>>,
    by_pair: HashMap<(&'a str, &'a str), Vec<(usize, usize)>>,
}

impl<'a> Index<'a> {
    fn new(functions: &'a [Function]) -> Self {
        let mut index = Self {
            functions,
            changed: functions.iter().map(changed_chains).collect(),
            by_pair: HashMap::new(),
        };
        for (i, f) in functions.iter().enumerate() {
            for (c, chain) in f.chains.iter().enumerate() {
                for pair in pairs(chain) {
                    index.by_pair.entry(pair).or_default().push((i, c));
                }
            }
        }
        index
    }

    fn matching(&self, chain: &'a Chain) -> BTreeSet<(usize, usize)> {
        pairs(chain)
            .filter_map(|pair| self.by_pair.get(&pair))
            .flatten()
            .copied()
            .collect()
    }

    fn repeated(&self, id: usize, all: bool, groups: &mut Groups) {
        for (idx, chain) in self.functions[id].chains.iter().enumerate() {
            let changed = self.changed[id][idx];
            if !all && !changed {
                continue;
            }
            for (j, c) in self.matching(chain) {
                let other_changed = self.changed[j][c];
                if j == id || (j < id && (all || other_changed)) {
                    continue;
                }
                let other = &self.functions[j].chains[c];
                let rule = common(chain, other);
                let sites = groups.entry(rule.clone()).or_default();
                record(sites.entry(id).or_default(), chain, &rule, changed);
                record(sites.entry(j).or_default(), other, &rule, other_changed);
            }
        }
    }

    // A changed rule used to match an untouched one. Report it
    // only if part of that old rule remains and no current chain still has it all.
    fn diverged(&self, id: usize, old: &'a Function, out: &mut Vec<Finding>) {
        let current = &self.functions[id];
        let mut groups = Groups::new();
        for before in &old.chains {
            for (j, c) in self.matching(before) {
                if j == id || self.changed[j][c] {
                    continue;
                }
                let other = &self.functions[j].chains[c];
                let rule = common(before, other);
                let Some((count, changed, now)) = current
                    .chains
                    .iter()
                    .zip(&self.changed[id])
                    .map(|(chain, &changed)| {
                        (
                            rule.iter().filter(|k| chain.contains_key(*k)).count(),
                            changed,
                            chain,
                        )
                    })
                    .max_by_key(|(n, changed, c)| (*n, *changed, c.len()))
                else {
                    continue;
                };
                if !changed || count == 0 || count == rule.len() {
                    continue;
                }
                let sites = groups.entry(rule.clone()).or_default();
                let changed = sites.entry(id).or_default();
                changed.changed = true;
                for k in &rule {
                    changed.previous.extend(before[k].iter().map(|t| t.span));
                }
                for (k, lines) in now {
                    changed.spans.extend(lines.iter().map(|t| t.span));
                    if !rule.contains(k) {
                        changed.extra.insert(k.clone());
                    }
                }
                record(sites.entry(j).or_default(), other, &rule, false);
            }
        }
        emit(Kind::Diverged, groups, out);
    }
}

fn emit(kind: Kind, groups: Groups, out: &mut Vec<Finding>) {
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(rule, _)| std::cmp::Reverse(rule.len()));
    let mut by_functions = BTreeMap::<Vec<usize>, Vec<usize>>::new();
    for (shared, sites) in groups {
        // A shorter rule can still point at an additional function or branch.
        let larger = by_functions
            .entry(sites.keys().copied().collect())
            .or_default();
        if larger.iter().any(|&i| {
            let other = &out[i];
            shared.iter().all(|k| other.shared.contains(k))
                && sites.iter().all(|(id, site)| {
                    let full = &other.sites[id];
                    site.spans.is_subset(&full.spans) && site.previous.is_subset(&full.previous)
                })
        }) {
            continue;
        }
        larger.push(out.len());
        out.push(Finding {
            kind,
            weight: shared.len(),
            shared,
            sites,
        });
    }
}

pub fn compare(functions: &[Function], all: bool, out: &mut Vec<Finding>) {
    let index = Index::new(functions);
    let mut groups = Groups::new();
    for (id, f) in functions.iter().enumerate() {
        if all || f.changed {
            index.repeated(id, all, &mut groups);
            if let Some(old) = &f.previous {
                index.diverged(id, old, out);
            }
        }
    }
    emit(Kind::Condition, groups, out);
}
