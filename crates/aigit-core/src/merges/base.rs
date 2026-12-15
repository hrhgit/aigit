//! What a version is merged from: its base, with an earlier landing of the
//! same change on it (docs/core/merge.md).
use crate::error::Result;
use crate::git::Merge;
use crate::publish::VersionSnap;
use crate::store::{Store, landings};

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

/// On the first-parent line one integer identifies the entire prefix.
/// Inside a shared merge step the integer is only an upper bound. A
/// sibling's landing or a descendant's revert need not be reachable yet.
struct At<'a> {
    step: i64,
    side: Option<&'a str>,
}

impl<'a> At<'a> {
    fn resolve(store: &Store, theirs: Option<&'a str>) -> Result<Self> {
        if let Some(id) = theirs
            && let Some((step, first_parent)) = landings::trunk_position(&store.db, id)?
        {
            return Ok(Self {
                step,
                side: (!first_parent).then_some(id),
            });
        }
        Ok(Self {
            step: i64::MAX,
            side: None,
        })
    }

    /// Latest live version not already included in the base. Repeated
    /// landings of that version count once, irrespective of commit id.
    fn missing(
        &self,
        store: &Store,
        change: &str,
        ceiling: i64,
        base: &str,
    ) -> Result<Option<landings::LiveLandedVersionRow>> {
        // Most published changes have no previous landing. Only look up
        // the base after finding one, and reuse it for repeated landings.
        let mut position = None;
        let mut contains = |commit: &str, step| {
            if position.is_none() {
                position = Some(landings::trunk_position(&store.db, base)?);
            }
            is_contained_in_base(store, commit, step, base, position.flatten())
        };
        if let Some(tip) = self.side {
            let mut found: Option<landings::LiveLandedVersionRow> = None;
            for (row, revert) in landings::side_candidates(&store.db, change, ceiling, self.step)? {
                if found.as_ref().is_some_and(|first| first.1 != row.1)
                    || !store.git.is_ancestor(&row.0, tip)?
                {
                    continue;
                }
                if let Some(id) = revert
                    && store.git.is_ancestor(&id, tip)?
                {
                    continue;
                }
                if contains(&row.0, row.4)? {
                    return Ok(None);
                }
                found.get_or_insert(row);
            }
            return Ok(found);
        }
        let Some(row) =
            landings::latest_live_landed_version(&store.db, change, ceiling, self.step)?
        else {
            return Ok(None);
        };
        if contains(&row.0, row.4)? {
            return Ok(None);
        }
        for (extra, step, _) in
            landings::version_live_commits(&store.db, change, &row.1, self.step)?
        {
            if extra != row.0 && contains(&extra, step)? {
                return Ok(None);
            }
        }
        Ok(Some(row))
    }
}

/// The base tree of a version or worktree, accounting for earlier versions
/// landed by the point of the merge. No target means the current trunk.
pub(crate) fn effective_base(
    store: &Store,
    change: &str,
    max_seq: Option<i64>,
    base: &str,
    theirs: Option<&str>,
) -> Result<String> {
    let at = At::resolve(store, theirs)?;
    let Some((_, _, landed_tree, landed_base, _, landed_seq)) =
        at.missing(store, change, max_seq.unwrap_or(i64::MAX), base)?
    else {
        return store.git.tree_of(base);
    };
    if landed_base == base {
        return Ok(landed_tree);
    }
    let base_tree = store.git.tree_of(base)?;
    // Move the landed version's own changes onto `base`. When `base` already
    // holds an earlier landed version published on the same base (landed and
    // not reverted as `base` stands), the landed version's own changes are
    // relative to that version, not to its base.
    let base_pos = landings::trunk_position(&store.db, base)?;
    let mut landed_from = None;
    for (earlier, earlier_step, earlier_tree, revert, revert_step) in
        landings::earlier_landings_on(&store.db, change, &landed_base, landed_seq, at.step)?
    {
        if let Some(tip) = at.side
            && !store.git.is_ancestor(&earlier, tip)?
        {
            continue;
        }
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

/// Merge one version onto a tree (usually the tree of main), accumulating
/// cache writes in `batch` so callers under `queue.lock` avoid an extra commit.
pub(crate) fn merge_onto(
    store: &Store,
    v: &VersionSnap,
    onto_tree: &str,
    verified: Option<&str>,
    batch: &mut super::MergeBatch,
) -> Result<Merge> {
    let base_tree = effective_base(store, &v.change, Some(v.seq), &v.base, None)?;
    store.merge_with_known_tree_batched(&base_tree, &v.tree, onto_tree, verified, batch)
}
