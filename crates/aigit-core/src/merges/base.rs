//! What a version is merged from: its base, with an earlier landing of the
//! same change on it (docs/core/merge.md).
use crate::error::Result;
use crate::git::Merge;
use crate::publish::VersionSnap;
use crate::store::{Store, TRUNK_MAIN, landings};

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

/// The trunk step a merge onto `theirs` is judged at: the step of `theirs`
/// when it is a commit on trunk's first-parent line, otherwise "now".
pub(crate) fn step_of(store: &Store, theirs: Option<&str>) -> Result<i64> {
    let Some(theirs) = theirs else {
        return Ok(i64::MAX);
    };
    Ok(match landings::trunk_position(&store.db, theirs)? {
        Some((step, true)) => step,
        _ => i64::MAX,
    })
}

/// The base tree to merge a version (or worktree) of `change` from.
///
/// Normally the tree of `base`. When an earlier version of the same change
/// (with `seq <= max_seq`, or any version when `max_seq` is `None`) has landed
/// and `base` does not contain that landing yet, the base is `base` with the
/// landed version on it. Landings and reverts count as of trunk step `at`
/// (`i64::MAX`: now; see [`step_of`]).
pub(crate) fn effective_base(
    store: &Store,
    change: &str,
    max_seq: Option<i64>,
    base: &str,
    at: i64,
) -> Result<String> {
    let ceiling = max_seq.unwrap_or(i64::MAX);
    let Some((main_commit, version, landed_tree, landed_base, step_no, landed_seq)) =
        landings::latest_live_landed_version(&store.db, change, ceiling, at)?
    else {
        return store.git.tree_of(base);
    };
    if store.meta(TRUNK_MAIN)?.as_deref() == Some(base) {
        // Current main holds every landing live at any step.
        return store.git.tree_of(base);
    }
    let base_pos = landings::trunk_position(&store.db, base)?;
    let mut contained = is_contained_in_base(store, &main_commit, step_no, base, base_pos)?;
    if !contained {
        for (extra, extra_step, _) in
            landings::version_live_commits(&store.db, change, &version, at)?
        {
            if extra != main_commit
                && is_contained_in_base(store, &extra, extra_step, base, base_pos)?
            {
                contained = true;
                break;
            }
        }
    }
    if contained {
        return store.git.tree_of(base);
    }
    if landed_base == base {
        return Ok(landed_tree);
    }
    let base_tree = store.git.tree_of(base)?;
    // Move the landed version's own changes onto `base`. When `base` already
    // holds an earlier landed version published on the same base (landed and
    // not reverted as `base` stands), the landed version's own changes are
    // relative to that version, not to its base.
    let mut landed_from = None;
    for (earlier, earlier_step, earlier_tree, revert, revert_step) in
        landings::earlier_landings_on(&store.db, change, &landed_base, landed_seq, at)?
    {
        if !is_contained_in_base(store, &earlier, earlier_step, base, base_pos)? {
            continue;
        }
        if let (Some(revert), Some(revert_step)) = (revert, revert_step)
            && is_contained_in_base(store, &revert, revert_step, base, base_pos)?
        {
            continue;
        }
        landed_from = Some(earlier_tree);
        break;
    }
    let landed_from = match landed_from {
        Some(tree) => tree,
        None => store.git.tree_of(&landed_base)?,
    };
    // When the landed version cannot be put onto `base`, merge as if it had
    // not landed: the whole base tree. Taking only some files would leave the
    // other side of a rename or a directory split behind (docs/core/merge.md).
    let moved = store.merge3(&landed_from, &landed_tree, &base_tree)?;
    Ok(if moved.clean() { moved.tree } else { base_tree })
}

/// Merge one version onto a tree (usually the tree of main).
pub(crate) fn merge_onto(
    store: &Store,
    v: &VersionSnap,
    onto_tree: &str,
    verified: Option<&str>,
) -> Result<Merge> {
    let base_tree = effective_base(store, &v.change, Some(v.seq), &v.base, i64::MAX)?;
    store.merge_with_known_tree(&base_tree, &v.tree, onto_tree, verified)
}
