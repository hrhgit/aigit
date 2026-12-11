//! What a version is merged from: its base, with an earlier landing of the
//! same change on it (docs/core/merge.md).
use crate::error::Result;
use crate::git::Merge;
use crate::publish::VersionSnap;
use crate::store::{Store, TRUNK_MAIN, TRUNK_STEP, landings};

/// Bounded first-parent window from `trunk_main` used to resolve recent
/// non-landing plain `base` commits in O(1) without walking deep history (R-28).
const BASE_FP_WINDOW: usize = 512;

fn resolve_base_pos(
    store: &Store,
    trunk_main: Option<&str>,
    base: &str,
) -> Result<Option<(i64, bool)>> {
    if let Some(cl) = landings::commit_landing(&store.db, base)? {
        return Ok(Some((cl.step_no, cl.on_first_parent)));
    }
    if let Some(tm) = trunk_main
        && let Some(ts) = store.meta(TRUNK_STEP)?.and_then(|s| s.parse::<i64>().ok())
        && ts >= 1
        && let Some(dist) = store.git.first_parent_dist_from(tm, base, BASE_FP_WINDOW)?
        && let Ok(dist_i) = i64::try_from(dist)
        && let Some(step) = ts.checked_sub(dist_i).filter(|&s| s >= 1)
    {
        return Ok(Some((step, true)));
    }
    Ok(None)
}

fn is_contained_in_base(
    store: &Store,
    landing_commit: &str,
    landing_step: i64,
    base: &str,
    base_pos: Option<(i64, bool)>,
) -> Result<bool> {
    if landing_commit == base {
        return Ok(true);
    }
    if let Some((base_step, base_on_fp)) = base_pos {
        if base_on_fp {
            // Exact iff: `base` lies on trunk's first-parent line at `base_step`.
            return Ok(landing_step <= base_step);
        }
        if landing_step > base_step {
            return Ok(false);
        }
    }
    store.git.is_ancestor(landing_commit, base)
}

/// The base tree to merge a version (or worktree) of `change` from.
///
/// Normally the tree of `base`. When an earlier version of the same change
/// (with `seq <= max_seq`, or any version when `max_seq` is `None`) has landed
/// and `base` does not contain an unreverted landing of it yet, the base is
/// `base` with the landed version on it.
pub(crate) fn effective_base(
    store: &Store,
    change: &str,
    max_seq: Option<i64>,
    base: &str,
) -> Result<String> {
    let ceiling = max_seq.unwrap_or(i64::MAX);
    let Some((main_commit, version, landed_tree, landed_base, step_no)) =
        landings::latest_live_landed_version(&store.db, change, ceiling)?
    else {
        return store.git.tree_of(base);
    };
    let trunk_main = store.meta(TRUNK_MAIN)?;
    let contained = if trunk_main.as_deref() == Some(base) {
        true
    } else {
        let base_pos = resolve_base_pos(store, trunk_main.as_deref(), base)?;
        let mut hit = is_contained_in_base(store, &main_commit, step_no, base, base_pos)?;
        if !hit {
            for (extra, extra_step, _) in
                landings::version_live_commits(&store.db, change, &version)?
            {
                if extra != main_commit
                    && is_contained_in_base(store, &extra, extra_step, base, base_pos)?
                {
                    hit = true;
                    break;
                }
            }
        }
        hit
    };
    if contained {
        return store.git.tree_of(base);
    }
    if landed_base == base {
        return Ok(landed_tree);
    }
    let base_tree = store.git.tree_of(base)?;
    let landed_from = store.git.tree_of(&landed_base)?;
    let moved = store.merge3(&landed_from, &landed_tree, &base_tree)?;
    Ok(if moved.clean() { moved.tree } else { base_tree })
}

/// Merge one version onto a tree (usually the tree of main).
pub(crate) fn merge_onto(store: &Store, v: &VersionSnap, onto_tree: &str) -> Result<Merge> {
    let base_tree = effective_base(store, &v.change, Some(v.seq), &v.base)?;
    store.merge3(&base_tree, &v.tree, onto_tree)
}
