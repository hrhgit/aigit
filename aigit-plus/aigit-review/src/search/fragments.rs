//! Index two adjacent statements, then extend matches while retaining variable
//! bindings. Separately index two distinct field writes on the same receiver.
use super::{Detail, Finding, Kind};
use crate::facts::{Block, Function};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default)]
pub struct Pattern<'a> {
    pub key: String,
    pub count: usize,
    pub types: Vec<&'a str>,
}

impl Pattern<'_> {
    pub fn compatible(&self, other: &Self) -> bool {
        self.key == other.key
            && self
                .types
                .iter()
                .zip(&other.types)
                .all(|(a, b)| a.is_empty() || b.is_empty() || a == b)
    }
}

impl Block {
    pub fn pattern(&self, indices: impl IntoIterator<Item = usize>) -> Pattern<'_> {
        let mut result = Pattern::default();
        let mut names = HashMap::new();
        for i in indices {
            for (variable, token) in &self.items[i].tokens {
                if *variable {
                    let next = names.len();
                    let id = names.entry(token.as_ref()).or_insert_with(|| {
                        result
                            .types
                            .push(self.types.get(token.as_ref()).map_or("", String::as_str));
                        next
                    });
                    result.key.push('$');
                    result.key.push_str(&id.to_string());
                } else {
                    result.key.push_str(token);
                }
                result.key.push('\0');
                result.count += 1;
            }
            result.key.push('\0');
        }
        result
    }
}

#[derive(Clone, Copy)]
struct At<'a> {
    id: usize,
    block: &'a Block,
    first: usize,
    last: usize,
}

impl At<'_> {
    fn span(&self) -> (usize, usize) {
        (
            self.block.items[self.first].span.0,
            self.block.items[self.last].span.1,
        )
    }
    fn fields(&self) -> [usize; 2] {
        let attr = |i: usize| &self.block.items[i].mutation.as_ref().unwrap().1;
        if attr(self.first) < attr(self.last) {
            [self.first, self.last]
        } else {
            [self.last, self.first]
        }
    }
}

#[derive(Default)]
struct Index<'a> {
    runs: HashMap<String, Vec<At<'a>>>,
    changes: HashMap<String, Vec<At<'a>>>,
}

impl<'a> Index<'a> {
    fn add(&mut self, id: usize, block: &'a Block) {
        let mut writes = HashMap::<&str, BTreeMap<&str, usize>>::new();
        for (i, item) in block.items.iter().enumerate() {
            if i > 0 {
                let at = At {
                    id,
                    block,
                    first: i - 1,
                    last: i,
                };
                let key = block.pattern(i - 1..=i).key;
                self.runs.entry(key).or_default().push(at);
            }
            if let Some((object, field)) = &item.mutation {
                let prior = writes.entry(object).or_default();
                if prior.contains_key(field.as_str()) {
                    prior.clear();
                }
                for &j in prior.values() {
                    let at = At {
                        id,
                        block,
                        first: j,
                        last: i,
                    };
                    let key = block.pattern(at.fields()).key;
                    self.changes.entry(key).or_default().push(at);
                }
                prior.insert(field, i);
            }
        }
    }
}

fn pairs<'a>(
    index: &HashMap<String, Vec<At<'a>>>,
    previous: &HashMap<String, Vec<At<'a>>>,
    fs: &[Function],
    all: bool,
    mut compare: impl FnMut(At<'a>, At<'a>, &[At<'a>]),
) {
    for (key, group) in index.iter().filter(|(_, g)| g.len() > 1) {
        let prior = previous.get(key).map_or(&[][..], Vec::as_slice);
        for (n, &a) in group.iter().enumerate() {
            if !all && !fs[a.id].changed {
                continue;
            }
            for (m, &b) in group.iter().enumerate() {
                if a.id == b.id || (m < n && (all || fs[b.id].changed)) {
                    continue;
                }
                compare(a, b, prior);
            }
        }
    }
}

fn extend(
    mut a: At,
    mut b: At,
    prior: &[At],
    fs: &[Function],
    all: bool,
    groups: &mut BTreeMap<String, Finding>,
) {
    let mut best = a.block.pattern(a.first..=a.last);
    if !best.compatible(&b.block.pattern(b.first..=b.last)) {
        return;
    }
    while a.last + 1 < a.block.items.len() && b.last + 1 < b.block.items.len() {
        let next = a.block.pattern(a.first..=a.last + 1);
        if !next.compatible(&b.block.pattern(b.first..=b.last + 1)) {
            break;
        }
        best = next;
        a.last += 1;
        b.last += 1;
    }
    if a.first > 0
        && b.first > 0
        && a.block
            .pattern(a.first - 1..=a.last)
            .compatible(&b.block.pattern(b.first - 1..=b.last))
    {
        return;
    }
    // Check the complete run. The first two statements may already have
    // matched before a deletion made the rest adjacent.
    let changed = [a, b].map(|at| {
        fs[at.id].changed
            && !prior.iter().filter(|p| p.id == at.id).any(|p| {
                let end = p.first + (at.last - at.first);
                end < p.block.items.len() && best.compatible(&p.block.pattern(p.first..=end))
            })
    });
    if !all && !changed.contains(&true) {
        return;
    }
    let group = groups.entry(best.key).or_insert_with(|| Finding {
        kind: Kind::Statements,
        weight: best.count,
        shared: Vec::new(),
        sites: BTreeMap::new(),
    });
    for (at, changed) in [a, b].into_iter().zip(changed) {
        let site = group.sites.entry(at.id).or_default();
        site.changed |= changed;
        site.spans.insert(at.span());
    }
}

// A nested match is redundant only if one longer match covers every occurrence.
fn runs(index: &Index, previous: &Index, fs: &[Function], all: bool, out: &mut Vec<Finding>) {
    let mut groups = BTreeMap::new();
    pairs(&index.runs, &previous.runs, fs, all, |a, b, prior| {
        extend(a, b, prior, fs, all, &mut groups)
    });
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.weight));
    let mut seen = BTreeMap::<usize, Vec<(usize, usize, usize)>>::new();
    for group in groups {
        let mut covers: Option<BTreeSet<usize>> = None;
        for (&id, detail) in &group.sites {
            for &(start, end) in &detail.spans {
                let parents = seen
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .filter_map(|&(lo, hi, key)| (lo <= start && end <= hi).then_some(key))
                    .collect::<BTreeSet<_>>();
                covers = Some(match covers {
                    None => parents,
                    Some(mut prev) => {
                        prev.retain(|i| parents.contains(i));
                        prev
                    }
                });
            }
        }
        if covers.is_some_and(|s| !s.is_empty()) {
            continue;
        }
        for (&id, detail) in &group.sites {
            for &(start, end) in &detail.spans {
                seen.entry(id).or_default().push((start, end, out.len()));
            }
        }
        out.push(group);
    }
}

fn updates(index: &Index, previous: &Index, fs: &[Function], all: bool, out: &mut Vec<Finding>) {
    let mut groups = BTreeMap::<String, (BTreeSet<String>, BTreeMap<usize, Detail>)>::new();
    pairs(&index.changes, &previous.changes, fs, all, |a, b, prior| {
        let p = a.block.pattern(a.fields());
        if !p.compatible(&b.block.pattern(b.fields())) {
            return;
        }
        let changed = [a, b].map(|at| {
            fs[at.id].changed
                && !prior
                    .iter()
                    .any(|old| old.id == at.id && p.compatible(&old.block.pattern(old.fields())))
        });
        if !all && !changed.contains(&true) {
            return;
        }
        let (fields, sites) = groups.entry(p.key).or_default();
        for (at, changed) in [a, b].into_iter().zip(changed) {
            let site = sites.entry(at.id).or_default();
            site.changed |= changed;
            for i in at.fields() {
                let s = &at.block.items[i];
                fields.insert(s.mutation.as_ref().unwrap().1.clone());
                site.spans.insert(s.span);
            }
        }
    });
    // A reset of three fields produces three pairs on the same functions.
    let mut merged = BTreeMap::<Vec<usize>, Finding>::new();
    for (fields, sites) in groups.into_values() {
        let group = merged
            .entry(sites.keys().copied().collect())
            .or_insert_with(|| Finding {
                kind: Kind::Updates,
                weight: 0,
                shared: Vec::new(),
                sites: BTreeMap::new(),
            });
        group.shared.extend(fields);
        for (id, d) in sites {
            let site = group.sites.entry(id).or_default();
            site.changed |= d.changed;
            site.spans.extend(d.spans);
        }
    }
    for mut group in merged.into_values() {
        group.shared.sort();
        group.shared.dedup();
        group.weight = group.shared.len();
        out.push(group);
    }
}

pub fn compare(fs: &[Function], all: bool, out: &mut Vec<Finding>) {
    let mut index = Index::default();
    let mut previous = Index::default();
    for (id, f) in fs.iter().enumerate() {
        for b in &f.blocks {
            index.add(id, b);
        }
        if let Some(old) = &f.previous {
            for b in &old.blocks {
                previous.add(id, b);
            }
        }
    }
    runs(&index, &previous, fs, all, out);
    updates(&index, &previous, fs, all, out);
}
