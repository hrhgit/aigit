//! Landings main no longer has because someone put it back or rewrote it
//! with git (docs/core/main-branch.md, "退回主干"). A directory that took
//! them in still has them in its files, and its next landing brings them
//! back. The kernel says so: an event when main is read anew, and for any
//! commit (a directory's HEAD) which of them it carries.
use crate::error::Result;
use crate::git::{Logged, trailers};
use crate::message::trailers as key;
use crate::publish;
use crate::store::{Store, event, now, parsed, rows};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

/// One landing main was put back from.
pub(crate) struct Lost {
    landing: String,
    change: String,
    version: String,
    paths: Vec<String>,
    who: Value,
}

/// The tree a commit was made on: its first parent's, or (the first commit
/// of main) nothing at all.
pub(crate) fn before(store: &Store, parents: &[String]) -> Result<String> {
    match parents.first() {
        Some(parent) => store.git.tree_of(parent),
        None => store.git.empty_tree(),
    }
}

/// Main was read anew and `commits` is its whole first-parent line: the
/// landings recorded so far, still in effect, that main no longer has.
/// One only moved off the first-parent line (to a merge's second parent)
/// is still in main's content, and is not lost.
pub(crate) fn find(store: &Store, commits: &[Logged], main: &str) -> Result<Vec<Lost>> {
    let on: HashSet<&str> = commits.iter().map(|c| c.id.as_str()).collect();
    let sql = concat!(
        "SELECT l.main_commit, l.change_id, l.version FROM landings l WHERE ",
        crate::store::live_landing!(),
        " ORDER BY l.rowid"
    );
    let mut lost = vec![];
    for (landing, change, version) in rows::<(String, String, String)>(&store.db, sql, [])? {
        if on.contains(landing.as_str()) || store.git.is_ancestor(&landing, main).unwrap_or(true) {
            continue;
        }
        let Ok(info) = store.git.commit_info(&landing) else {
            continue; // gone from the repository: nothing of it to bring back
        };
        let before = before(store, &info.parents)?;
        let paths = store.changed_paths(&before, &info.tree)?;
        let who = crate::names::from_commit(&info.author, &info.message).to_json();
        lost.push(Lost {
            landing,
            change,
            version,
            paths,
            who,
        });
    }
    Ok(lost)
}

/// The open changes whose newest version is based on a main that had some
/// of `lost`: the single kernel definition of carriers, returning
/// `(change_id, indices into lost)` for each carrying open change.
fn open_carriers(store: &Store, lost: &[&str], main: &str) -> Result<Vec<(String, Vec<usize>)>> {
    let mut out = vec![];
    if lost.is_empty() {
        return Ok(out);
    }
    for v in publish::latest_open(&store.db)? {
        if store.git.is_ancestor(&v.base, main).unwrap_or(true) {
            continue; // everything its base has, main has
        }
        let hits: Vec<usize> = lost
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                store
                    .git
                    .is_ancestor(l, &v.base)
                    .unwrap_or(false)
                    .then_some(i)
            })
            .collect();
        if !hits.is_empty() {
            out.push((v.change, hits));
        }
    }
    Ok(out)
}

/// The open changes whose newest version is based on a main that had some
/// of `lost`: the directories they are worked on in have those in their files.
pub(crate) fn carriers(store: &Store, lost: &[Lost], main: &str) -> Result<Vec<Value>> {
    let ids: Vec<&str> = lost.iter().map(|l| l.landing.as_str()).collect();
    let mut out = vec![];
    for (change, hits) in open_carriers(store, &ids, main)? {
        let mut landings = Vec::with_capacity(hits.len());
        let mut paths = BTreeSet::new();
        for i in hits {
            landings.push(lost[i].landing.clone());
            paths.extend(lost[i].paths.iter().cloned());
        }
        let who = crate::names::change_who(&store.db, &change)?.map(|w| w.to_json());
        out.push(json!({"change": change, "who": who, "landings": landings, "paths": paths}));
    }
    Ok(out)
}

/// Count of open changes carrying any landing in `lost` relative to `main`,
/// using the exact same kernel definition as `landings_dropped.carriers`.
pub fn carrier_count(store: &Store, lost: &[String], main: &str) -> Result<usize> {
    let ids: Vec<&str> = lost.iter().map(String::as_str).collect();
    Ok(open_carriers(store, &ids, main)?.len())
}

/// Inside the write that records main read anew: remember what was lost
/// and say so, once. Returns what was said.
pub(crate) fn record(
    db: &Connection,
    lost: &[Lost],
    carriers: &[Value],
    from: Option<&str>,
    main: &str,
    why: Option<&str>,
) -> Result<Option<Value>> {
    if lost.is_empty() {
        return Ok(None);
    }
    let mut landings = vec![];
    for l in lost {
        let paths = json!(l.paths).to_string();
        db.execute(
            "INSERT OR REPLACE INTO dropped(landing, change_id, version, paths, main, created)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![l.landing, l.change, l.version, paths, main, now()],
        )?;
        landings.push(json!({
            "landing": l.landing, "change": l.change, "version": l.version, "paths": l.paths,
            "who": l.who,
        }));
    }
    let mut data = json!({"from": from, "main": main, "landings": landings, "carriers": carriers});
    if let Some(why) = why {
        data["why"] = json!(why);
    }
    let seq = event(db, "landings_dropped", None, data.clone())?;
    let mut said = data;
    said["seq"] = json!(seq);
    Ok(Some(said))
}

/// Tree-entry fast path for `is_merge_noop(base, ours, target)` — whether
/// `merge3(base, ours, target)` succeeds cleanly with `tree == target`, where
/// `paths` is the exact diff of `base` vs `ours`.
///
/// Only returns `Some(answer)` when the answer follows from the tree
/// entries alone, as `git merge-tree` (`merge-ort`) would give it whatever
/// file contents are: file renames, directory renames and
/// `merge.renormalize` accounted for. Otherwise `None`, and git merges
/// (docs/core/merge-check.md).
fn quick_noop(
    store: &Store,
    base: &str,
    ours: &str,
    target: &str,
    paths: &[String],
) -> Option<bool> {
    if paths.is_empty() {
        return None;
    }
    let policy = store.git.merge_policy(false).ok()??;
    if !policy.clear || policy.renormalize {
        return None;
    }
    let dir_renames_true = policy.dir_renames;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let b = store.git.tree_entries_inside(base, &refs)?;
    let o = store.git.tree_entries_inside(ours, &refs)?;
    let t = store.git.tree_entries_inside(target, &refs)?;
    // 1. Some path unchanged on `target` (`t == b`) was changed by `ours` (`o != b`):
    //    - If `b[i]` exists, `target` kept it verbatim (no rename on `target`), so
    //      `ours` modifying, deleting, or renaming it cannot leave `target` unchanged.
    //    - If `b[i]` is absent (`ours` added `paths[i]` and `target` lacks it), result
    //      cannot cleanly equal `target` unless `merge.directoryRenames=true` silently
    //      relocates a nested path onto an identical file in a renamed directory.
    let changed_on_untouched = (0..refs.len()).any(|i| {
        b[i] != o[i]
            && t[i] == b[i]
            && (b[i].is_some() || !dir_renames_true || !refs[i].contains('/'))
    });
    if changed_on_untouched {
        return Some(false);
    }
    // 2. `base -> ours` has no deletions (`o[i].is_some()` for all `i`, so no renames
    //    or directory renames on `ours`) and `target` already has `ours`'s exact
    //    `(mode, oid)` at every changed path -> clean no-op.
    if (0..refs.len()).all(|i| o[i].is_some() && t[i] == o[i]) {
        return Some(true);
    }
    None
}

/// Does a directory's `head_tree` (a descendant of `landing`) still carry what
/// `landing` did (`before -> after`)? Taking it back changes something (or
/// conflicts) when it does. Never mutates SQLite.
fn carried_in(
    store: &Store,
    after: &str,
    before: &str,
    head_tree: &str,
    paths: &[String],
) -> Result<bool> {
    if before == after || head_tree == before {
        return Ok(false);
    }
    if head_tree == after {
        return Ok(true);
    }
    if let Some(noop) = quick_noop(store, after, before, head_tree, paths) {
        return Ok(!noop);
    }
    let undone = store.merge3_readonly(after, before, head_tree)?;
    Ok(!undone.clean() || undone.tree != head_tree)
}

/// Does `main_tree` (NOT a descendant of `landing`) already contain all of what
/// `landing` did (`before -> after`)? Tested by forward replay: replaying
/// `before -> after` onto `main_tree` must succeed cleanly with no change.
/// Using reverse merge here would misclassify an unrelated conflicting edit on
/// `main` as "main already has it".
fn on_main(
    store: &Store,
    before: &str,
    after: &str,
    main_tree: &str,
    paths: &[String],
    persist: bool,
) -> Result<bool> {
    if before == after || main_tree == after {
        return Ok(true);
    }
    if main_tree == before {
        return Ok(false);
    }
    if let Some(noop) = quick_noop(store, before, after, main_tree, paths) {
        return Ok(noop);
    }
    let replayed = if persist {
        store.merge3(before, after, main_tree)?
    } else {
        store.merge3_readonly(before, after, main_tree)?
    };
    Ok(replayed.clean() && replayed.tree == main_tree)
}

fn path_list(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

/// Recorded `dropped` landings that no longer need to be tracked because
/// `main` already has them (by commit ancestry or content) or the commit
/// object is gone from the repository. Checked outside the write transaction
/// during `Store::look(true)` only when `dropped` is non-empty.
pub(crate) fn resolved(store: &Store, main: &str) -> Result<Vec<String>> {
    let entries: Vec<(String, String)> = rows(&store.db, "SELECT landing, paths FROM dropped", [])?;
    if entries.is_empty() {
        return Ok(vec![]);
    }
    let main_tree = store.git.tree_of(main)?;
    let mut done = vec![];
    for (landing, raw_paths) in entries {
        if store.git.is_ancestor(&landing, main).unwrap_or(false) {
            done.push(landing);
            continue;
        }
        let Ok(info) = store.git.commit_info(&landing) else {
            done.push(landing); // GC'd: nothing left to bring back
            continue;
        };
        let Ok(prev) = before(store, &info.parents) else {
            continue;
        };
        let paths = path_list(&raw_paths);
        if on_main(store, &prev, &info.tree, &main_tree, &paths, true).unwrap_or(false) {
            done.push(landing); // content already back on main
        }
    }
    Ok(done)
}

/// The landings main was put back from that a directory carries: one of
/// `heads` (its HEAD, and a main it is part way through taking in) has it
/// in its history and still has what it did, and main has not got it back
/// (by the same commit, or its content by another). With main never put
/// back, this is one look at the database.
pub fn carried(store: &Store, heads: &[String], main: &str) -> Result<Vec<Value>> {
    let sql = "SELECT landing, change_id, paths FROM dropped ORDER BY created, landing";
    let rows: Vec<(String, String, String)> = rows(&store.db, sql, [])?;
    let mut out = vec![];
    if rows.is_empty() {
        return Ok(out);
    }
    let main_tree = store.git.tree_of(main)?;
    for (landing, change, raw_paths) in rows {
        let holds = |head: &&String| store.git.is_ancestor(&landing, head).unwrap_or(false);
        let Some(head) = heads.iter().find(holds) else {
            continue;
        };
        if store.git.is_ancestor(&landing, main).unwrap_or(true) {
            continue;
        }
        let Ok(info) = store.git.commit_info(&landing) else {
            continue;
        };
        let prev = before(store, &info.parents)?;
        let paths = path_list(&raw_paths);
        let head_tree = store.git.tree_of(head)?;
        if !carried_in(store, &info.tree, &prev, &head_tree, &paths)?
            || on_main(store, &prev, &info.tree, &main_tree, &paths, false)?
        {
            continue;
        }
        let who = crate::names::from_commit(&info.author, &info.message).to_json();
        out.push(json!({
            "landing": landing, "change": change, "who": who, "paths": parsed(raw_paths)
        }));
    }
    Ok(out)
}

/// Active (unreverted) landings on `to`'s first-parent line after `from`,
/// together with the sorted unique paths they touched. Reconciles main first
/// (without triggering conflict refresh) and handles root commits and cached
/// tree diffs identically to `dropped::find`.
pub fn lost_between(store: &Store, from: &str, to: &str) -> Result<(Vec<String>, Vec<String>)> {
    store.record_main()?;
    let mut lost = vec![];
    let mut files = BTreeSet::new();
    for c in store.git.log_first_parent(Some(from), to)? {
        if trailers(&c.message, key::VERSION).is_empty() {
            continue;
        }
        if store.is_live_landing(&c.id)? {
            let info = store.git.commit_info(&c.id)?;
            let prev = before(store, &info.parents)?;
            files.extend(store.changed_paths(&prev, &info.tree)?);
            lost.push(c.id);
        }
    }
    Ok((lost, files.into_iter().collect()))
}
