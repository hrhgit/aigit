//! Conflicts between two open changes: whoever lands first, does the other
//! still go onto main? The candidates come from paths (`filter.rs`); every
//! candidate is then merged by git, all of one round in one go.
use super::apply::{Computed, Found};
use super::filter::{Footprint, candidate_pairs};
use super::shape::{Context, Onto, Shape};
use crate::error::Result;
use crate::git::{Merge, MergeAsk};
use crate::merges::MergeNeed;
use std::collections::HashSet;

/// One candidate pair and what it is merged against.
struct Pair {
    x: usize,
    y: usize,
    /// Both are on the same base and neither met main: merge on the base
    /// (`can_project`).
    project: bool,
    /// `(tree, attrs)` each lands as, once there.
    x_lands: Option<(String, String)>,
    y_lands: Option<(String, String)>,
}

/// Merging the two on their common base gives what merging them on main
/// would: both are on the same base, neither met main (`independent`), and
/// main did not delete where one adds or add where one deletes (no
/// directory rename between them that main's changes could set off).
fn can_project(cx: &mut Context<'_>, x: &Shape, y: &Shape) -> bool {
    if !cx.policy.clear || x.base_tree != y.base_tree || !(x.independent && y.independent) {
        return false;
    }
    if x.base_tree == cx.main_tree {
        return true;
    }
    let Some(md) = cx.main_diff(&x.base_tree) else {
        return false;
    };
    !(md.has_del && (x.has_add || y.has_add)) && !(md.has_add && (x.has_del || y.has_del))
}

/// `(tree, attrs)` a change is merged against when projected: its own
/// tree, merged by main's `.gitattributes` when it and main kept them.
fn projected(cx: &Context<'_>, s: &Shape) -> (String, String) {
    let tree = s.latest.tree.clone();
    let attrs = if !s.touches_attrs && s.base_attrs_as_main {
        cx.main_tree.to_string()
    } else {
        tree.clone()
    };
    (tree, attrs)
}

/// Pair conflicts of `shapes` (sorted by change), for the wanted ones.
pub(super) fn eval_pairs(
    cx: &mut Context<'_>,
    shapes: &mut [Shape],
    scope_set: Option<&HashSet<&str>>,
    out: &mut Computed,
) -> Result<()> {
    let candidates = {
        let footprints: Vec<Footprint<'_>> = shapes.iter().map(Shape::footprint).collect();
        candidate_pairs(&footprints, |i| {
            scope_set.is_none_or(|s| s.contains(shapes[i].latest.change.as_str()))
        })
    };
    if candidates.is_empty() {
        return Ok(());
    }
    let pairs: Vec<Pair> = candidates
        .into_iter()
        .map(|(x, y)| Pair {
            x,
            y,
            project: can_project(cx, &shapes[x], &shapes[y]),
            x_lands: None,
            y_lands: None,
        })
        .collect();

    let ready = land_all(cx, shapes, pairs, out)?;

    // Round 2: does `y` still go onto main after `x` lands?
    let ask = |s: &Shape, lands: &(String, String)| MergeAsk {
        base: s.base_tree.clone(),
        ours: s.latest.tree.clone(),
        theirs: lands.0.clone(),
        attrs: lands.1.clone(),
    };
    let first: Vec<MergeAsk> = ready
        .iter()
        .map(|p| ask(&shapes[p.y], p.x_lands.as_ref().expect("ready")))
        .collect();
    let first = cx
        .store
        .merge_batched(&first, &mut out.batch, MergeNeed::Paths);

    // Round 3: the other order, where the order can matter: different
    // bases, met main, `.gitattributes` changed, or a merge driver of
    // one's own (it may not answer the same with the sides swapped).
    let rules_asymmetric = cx.policy.custom_driver || !cx.policy.clear;
    let mut second_of = vec![None; ready.len()];
    let mut second = vec![];
    for (k, (p, r)) in ready.iter().zip(&first).enumerate() {
        let asymmetric = !p.project
            || shapes[p.x].touches_attrs
            || shapes[p.y].touches_attrs
            || rules_asymmetric;
        if asymmetric && r.as_ref().is_ok_and(|m| m.clean()) {
            second_of[k] = Some(second.len());
            second.push(ask(&shapes[p.x], p.y_lands.as_ref().expect("ready")));
        }
    }
    let second = cx
        .store
        .merge_batched(&second, &mut out.batch, MergeNeed::Paths);
    cx.store.write(|db| out.batch.flush(db))?;

    record(shapes, &ready, &first, &second_of, &second, out);
    Ok(())
}

fn ids(p: &Pair, shapes: &[Shape]) -> (String, String) {
    (
        shapes[p.x].latest.change.clone(),
        shapes[p.y].latest.change.clone(),
    )
}

/// Round 1: what each of a pair lands as. Merges onto main the changes
/// that need it, all at once. Pairs one of which cannot be merged onto main
/// keep what was known; pairs one of which conflicts with main are left out.
fn land_all(
    cx: &mut Context<'_>,
    shapes: &mut [Shape],
    mut pairs: Vec<Pair>,
    out: &mut Computed,
) -> Result<Vec<Pair>> {
    let need: Vec<usize> = pairs
        .iter()
        .filter(|p| !p.project)
        .flat_map(|p| [p.x, p.y])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    cx.settle(shapes, &need, true, &mut out.batch)?;
    for p in &mut pairs {
        if p.project {
            p.x_lands = Some(projected(cx, &shapes[p.x]));
            p.y_lands = Some(projected(cx, &shapes[p.y]));
        } else {
            p.x_lands = cx.onto_tree(&shapes[p.x]);
            p.y_lands = cx.onto_tree(&shapes[p.y]);
        }
    }
    let failed = |s: &Shape| matches!(s.onto, Onto::Failed);
    let mut ready = vec![];
    for p in pairs {
        if p.x_lands.is_some() && p.y_lands.is_some() {
            ready.push(p);
        } else if failed(&shapes[p.x]) || failed(&shapes[p.y]) {
            out.skipped_pairs.insert(ids(&p, shapes));
        }
    }

    Ok(ready)
}

/// What the rounds found, into `out`: a conflict either way, or none; no
/// answer from git keeps what was known.
fn record(
    shapes: &[Shape],
    ready: &[Pair],
    first: &[Result<Merge>],
    second_of: &[Option<usize>],
    second: &[Result<Merge>],
    out: &mut Computed,
) {
    for (k, p) in ready.iter().enumerate() {
        let found = match (&first[k], second_of[k].map(|j| &second[j])) {
            (Err(_), _) | (Ok(_), Some(Err(_))) => None,
            (Ok(m), _) if !m.clean() => Some(m.conflicts.clone()),
            (Ok(_), Some(Ok(m))) => Some(m.conflicts.clone()),
            (Ok(_), None) => Some(vec![]),
        };
        let (x_id, y_id) = ids(p, shapes);
        match found {
            Some(paths) if !paths.is_empty() => {
                let found = Found {
                    a: x_id.clone(),
                    b: y_id.clone(),
                    a_version: shapes[p.x].latest.version.clone(),
                    b_version: shapes[p.y].latest.version.clone(),
                    paths,
                };
                out.active.insert((x_id, y_id), found);
            }
            Some(_) => {}
            // No advice; what was known stays.
            None => {
                out.skipped_pairs.insert((x_id, y_id));
            }
        }
    }
}
