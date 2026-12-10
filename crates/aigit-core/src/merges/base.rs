//! What a version is merged from: its base, with an earlier landing of the
//! same change on it (docs/core/merge.md).
use crate::error::Result;
use crate::git::Merge;
use crate::publish::VersionSnap;
use crate::store::{Store, column, row};
use rusqlite::params;

/// The base tree to merge a version (or worktree) of `change` from.
///
/// Normally the tree of `base`. When an earlier version of the same change
/// (with `seq <= max_seq`, or any version when `max_seq` is `None`) has landed
/// and `base` does not contain that landing yet, the base is `base` with the
/// landed version on it: what is new is its difference from what already
/// landed. A landing taken back out of main does not count.
pub(crate) fn effective_base(
    store: &Store,
    change: &str,
    max_seq: Option<i64>,
    base: &str,
) -> Result<String> {
    let ceiling = max_seq.unwrap_or(i64::MAX);
    let landed: Option<(String, String, String, String)> = row(
        &store.db,
        concat!(
            "SELECT l.main_commit, l.version, lv.tree, lv.base
             FROM landings l JOIN versions lv ON lv.commit_sha=l.version
             WHERE l.change_id=?1 AND lv.seq<=?2 AND ",
            crate::store::live_landing!(),
            " ORDER BY lv.seq DESC, l.rowid DESC LIMIT 1"
        ),
        params![change, ceiling],
    )?;
    let Some((main_commit, version, landed_tree, landed_base)) = landed else {
        return store.git.tree_of(base);
    };
    let mut contained = main_commit == base || store.git.is_ancestor(&main_commit, base)?;
    if !contained {
        let extras: Vec<String> = column(
            &store.db,
            "SELECT main_commit FROM trunk_landings
             WHERE change_id=?1 AND version=?2 AND main_commit<>?3",
            params![change, version, main_commit],
        )?;
        for extra in extras {
            if extra == base || store.git.is_ancestor(&extra, base)? {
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
    // Based elsewhere (the directory caught up with main after the landed
    // version was made, say): what landed, moved onto `base`, by the same
    // merge as everything else. Merges are remembered, so this is worked out
    // once. If it does not go, the landing is not counted.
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
