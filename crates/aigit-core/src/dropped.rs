//! Landings main no longer has because someone put it back or rewrote it
//! with git (docs/core/main-branch.md, "退回主干"). A directory that took
//! them in still has them in its files, and its next landing brings them
//! back. The kernel says so: an event when main is read anew, and for any
//! commit (a directory's HEAD) which of them it carries.
use crate::conflict;
use crate::error::Result;
use crate::git::Logged;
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
        None => store.git.run_env(&["mktree"], &[], Some("")),
    }
}

/// Main was read anew and `commits` is its whole first-parent line: the
/// landings recorded so far, still in effect, that main no longer has.
/// One only moved off the first-parent line (to a merge's second parent)
/// is still in main's content, and is not lost.
pub(crate) fn find(store: &Store, commits: &[Logged], main: &str) -> Result<Vec<Lost>> {
    let on: HashSet<&str> = commits.iter().map(|c| c.id.as_str()).collect();
    let sql = "SELECT main_commit, change_id, version FROM landings
               WHERE main_commit NOT IN (SELECT landing FROM reverted) ORDER BY rowid";
    let mut lost = vec![];
    for (landing, change, version) in rows::<(String, String, String)>(&store.db, sql, [])? {
        if on.contains(landing.as_str()) || store.git.is_ancestor(&landing, main).unwrap_or(true) {
            continue;
        }
        let Ok(info) = store.git.commit_info(&landing) else {
            continue; // gone from the repository: nothing of it to bring back
        };
        let before = before(store, &info.parents)?;
        let paths = store.git.changed_paths(&before, &info.tree)?;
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
/// of `lost`: the directories they are worked on in have those in their files.
pub(crate) fn carriers(store: &Store, lost: &[Lost], main: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    if lost.is_empty() {
        return Ok(out);
    }
    for v in conflict::latest_open(&store.db)? {
        if store.git.is_ancestor(&v.base, main).unwrap_or(true) {
            continue; // everything its base has, main has
        }
        let mut landings = vec![];
        let mut paths = BTreeSet::new();
        for l in lost {
            if store.git.is_ancestor(&l.landing, &v.base).unwrap_or(false) {
                landings.push(l.landing.clone());
                paths.extend(l.paths.iter().cloned());
            }
        }
        if !landings.is_empty() {
            let who = crate::names::change_who(&store.db, &v.change)?.map(|w| w.to_json());
            out.push(json!({"change": v.change, "who": who, "landings": landings, "paths": paths}));
        }
    }
    Ok(out)
}

/// Inside the write that records main read anew: remember what was lost
/// and say so, once. Returns what was said.
pub(crate) fn record(
    db: &Connection,
    lost: &[Lost],
    carriers: &[Value],
    from: Option<&str>,
    main: &str,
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
    let data = json!({"from": from, "main": main, "landings": landings, "carriers": carriers});
    let seq = event(db, "landings_dropped", None, data.clone())?;
    let mut said = data;
    said["seq"] = json!(seq);
    Ok(Some(said))
}

/// Does the content at `tree` have what `landing` did? Taking it back from
/// `tree` changes something (or does not go cleanly) when it does.
/// Uses read-only merge lookup so `status` never mutates SQLite.
fn has(store: &Store, after: &str, before: &str, tree: &str) -> Result<bool> {
    let undone = store.merge3_readonly(after, before, tree)?;
    Ok(!undone.clean() || undone.tree != tree)
}

/// Recorded `dropped` landings that no longer need to be tracked because
/// `main` already has them (by commit ancestry or content) or the commit
/// object is gone from the repository. Checked outside the write transaction
/// during `Store::look()` only when `dropped` is non-empty.
pub(crate) fn resolved(store: &Store, main: &str) -> Result<Vec<String>> {
    let landings: Vec<String> = crate::store::column(&store.db, "SELECT landing FROM dropped", [])?;
    if landings.is_empty() {
        return Ok(vec![]);
    }
    let main_tree = store.git.tree_of(main)?;
    let mut done = vec![];
    for landing in landings {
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
        if has(store, &info.tree, &prev, &main_tree).unwrap_or(false) {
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
    for (landing, change, paths) in rows {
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
        let before = before(store, &info.parents)?;
        if !has(store, &info.tree, &before, &store.git.tree_of(head)?)?
            || has(store, &info.tree, &before, &main_tree)?
        {
            continue;
        }
        let who = crate::names::from_commit(&info.author, &info.message).to_json();
        out.push(json!({"landing": landing, "change": change, "who": who, "paths": parsed(paths)}));
    }
    Ok(out)
}
