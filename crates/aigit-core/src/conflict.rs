//! Duty 2: find conflicts and tell the authors.
//!
//! Everything here is advice. The check that counts is made again when a
//! candidate is formed in the queue.
use crate::error::{Error, Result};
use crate::git::Merge;
use crate::store::{Store, event, meta_get, now};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::File;
use std::time::{Duration, Instant};

/// What a merge needs to know about one version.
#[derive(Clone, Debug)]
pub struct Latest {
    pub change: String,
    pub version: String,
    pub seq: i64,
    pub tree: String,
    pub base: String,
}

const LATEST: &str = "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v";

fn latest_row(r: &rusqlite::Row) -> rusqlite::Result<Latest> {
    Ok(Latest {
        change: r.get(0)?,
        version: r.get(1)?,
        seq: r.get(2)?,
        tree: r.get(3)?,
        base: r.get(4)?,
    })
}

/// The newest version of one change.
pub fn latest(db: &Connection, change: &str) -> Result<Option<Latest>> {
    let sql = format!("{LATEST} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    Ok(db.query_row(&sql, [change], latest_row).optional()?)
}

/// The newest version of every open change.
pub fn latest_open(db: &Connection) -> Result<Vec<Latest>> {
    let sql = format!(
        "{LATEST} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=v.change_id) ORDER BY v.change_id"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map([], latest_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The base tree to merge a version from.
///
/// Normally the tree of its base commit. But when an earlier version of the
/// same change has landed and this version's base does not contain that
/// landing yet, the landed version's tree is the right base: what is new in
/// this version is its difference from what already landed. A landing that
/// was taken back out of main is not in it any more, and does not count.
pub fn effective_base(store: &Store, v: &Latest) -> Result<String> {
    // Landings are the commits on main's first-parent line, recorded in the
    // order they have there. A base that is a landing itself is placed by
    // that order, without asking git. Both rows come from one statement, so
    // they are of one reading of main.
    let landed: Option<(String, String, i64, Option<i64>)> = store
        .db
        .query_row(
            "SELECT l.main_commit, lv.tree, l.rowid, (SELECT rowid FROM landings WHERE main_commit=?3)
             FROM landings l JOIN versions lv ON lv.commit_sha=l.version
             WHERE l.change_id=?1 AND lv.seq<=?2
               AND l.main_commit NOT IN (SELECT landing FROM reverted)
             ORDER BY l.rowid DESC LIMIT 1",
            params![v.change, v.seq, v.base],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((main_commit, landed_tree, row, base_row)) = landed {
        let contained = match base_row {
            Some(base_row) => row <= base_row,
            None => store.git.is_ancestor(&main_commit, &v.base)?,
        };
        if !contained {
            return Ok(landed_tree);
        }
    }
    store.git.tree_of(&v.base)
}

/// Merge one version onto a tree (usually the tree of main).
pub fn merge_onto(store: &Store, v: &Latest, onto_tree: &str) -> Result<Merge> {
    let base_tree = effective_base(store, v)?;
    store.merge3(&base_tree, &v.tree, onto_tree)
}

struct Shape {
    latest: Latest,
    base_tree: String,
    paths: Vec<String>,
    onto_main: Merge,
}

struct Found {
    a: String,
    b: String, // empty: main
    a_version: String,
    b_version: String,
    paths: Vec<String>,
}

/// Recompute conflicts for one change (`scope`) or for all open changes.
///
/// Whoever makes them out of date leaves a note (`mark_stale`) in the same
/// transaction. The notes that were there when we started are removed when
/// our result is written: what they asked for is in it.
pub fn refresh(store: &Store, scope: Option<&str>) -> Result<()> {
    // One at a time: the next finds the merges of the one before already
    // worked out, where two at once would each work them all out. It is
    // advice, so nobody waits long for it: after a while, go ahead regardless.
    let lock = refresh_lock(store)?;
    let until = Instant::now() + Duration::from_secs(2);
    while lock.try_lock().is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    refresh_locked(store, scope)
}

fn refresh_lock(store: &Store) -> Result<File> {
    Ok(File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(store.dir.join("refresh.lock"))?)
}

fn refresh_locked(store: &Store, scope: Option<&str>) -> Result<()> {
    if std::env::var("AIGIT_TEST_ERRORPOINT").is_ok_and(|point| point == "conflict_refresh") {
        return Err(Error::new("test_refresh", "测试用冲突重算错误"));
    }
    let owed: i64 = store
        .db
        .query_row("SELECT COALESCE(MAX(id), 0) FROM stale", [], |r| r.get(0))?;
    let Some(main) = store.meta("last_main")? else {
        return Ok(());
    };
    let main_tree = store.git.tree_of(&main)?;
    let shape = |latest: Latest| -> Result<Shape> {
        let base_tree = effective_base(store, &latest)?;
        let paths = store.changed_paths(&base_tree, &latest.tree)?;
        let onto_main = store.merge3(&base_tree, &latest.tree, &main_tree)?;
        Ok(Shape {
            latest,
            base_tree,
            paths,
            onto_main,
        })
    };
    // A change whose version cannot be read gets no advice, and must not take
    // everyone else's away. Asking to land it says what is wrong with it.
    let shapes: Vec<Shape> = latest_open(&store.db)?
        .into_iter()
        .filter_map(|latest| shape(latest).ok())
        .collect();
    let mut found = vec![];
    for (i, a) in shapes.iter().enumerate() {
        if scope.is_some_and(|s| s != a.latest.change) {
            continue;
        }
        found.push(Found {
            a: a.latest.change.clone(),
            b: String::new(),
            a_version: a.latest.version.clone(),
            b_version: main.clone(),
            paths: a.onto_main.conflicts.clone(),
        });
        for (j, b) in shapes.iter().enumerate() {
            if i == j || (scope.is_none() && j < i) {
                continue;
            }
            // Always ask the same question for a pair: does the second still
            // merge once the first has landed?
            let (x, y) = if a.latest.change < b.latest.change {
                (a, b)
            } else {
                (b, a)
            };
            let paths = if x.onto_main.clean() && y.onto_main.clean() && overlap(&x.paths, &y.paths)
            {
                match store.merge3(&y.base_tree, &y.latest.tree, &x.onto_main.tree) {
                    Ok(merged) => merged.conflicts,
                    Err(_) => continue, // no advice for this pair; what was known stays
                }
            } else {
                vec![]
            };
            found.push(Found {
                a: x.latest.change.clone(),
                b: y.latest.change.clone(),
                a_version: x.latest.version.clone(),
                b_version: y.latest.version.clone(),
                paths,
            });
        }
    }
    store.write(|db| {
        if meta_get(db, "last_main")?.as_deref() != Some(main.as_str()) {
            return Ok(()); // main moved while we computed; the mover refreshes
        }
        for f in &found {
            apply(db, f)?;
        }
        match scope {
            None => db.execute("DELETE FROM stale WHERE id<=?1", [owed])?,
            Some(change) => db.execute(
                "DELETE FROM stale WHERE id<=?1 AND change_id=?2",
                params![owed, change],
            )?,
        };
        purge(db)
    })
}

/// Do the refreshes that were asked for and never finished: whoever asked died
/// before doing them, or is about to. Advice only, so a failure here is not
/// the caller's failure; the note stays and the next command tries again.
pub fn catch_up(store: &Store) {
    let owed = || -> Result<Vec<String>> {
        let mut stmt = store.db.prepare("SELECT DISTINCT change_id FROM stale")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let Ok(owed) = owed() else { return };
    if owed.is_empty() {
        return;
    }
    // Someone is refreshing right now, so they are alive. What they do not
    // cover keeps its note, and the next command looks again.
    let Ok(lock) = refresh_lock(store) else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    if owed.iter().any(String::is_empty) {
        let _ = refresh_locked(store, None);
    } else {
        for change in owed {
            let _ = refresh_locked(store, Some(&change));
        }
    }
}

fn still_latest(db: &Connection, change: &str, version: &str) -> Result<bool> {
    let open: Option<String> = db
        .query_row("SELECT state FROM changes WHERE id=?1", [change], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(
        open.as_deref() == Some("open")
            && latest(db, change)?.is_some_and(|l| l.version == version),
    )
}

fn apply(db: &Connection, f: &Found) -> Result<()> {
    if !still_latest(db, &f.a, &f.a_version)?
        || (!f.b.is_empty() && !still_latest(db, &f.b, &f.b_version)?)
    {
        return Ok(()); // computed from a version that has been replaced since
    }
    let old: Option<String> = db
        .query_row(
            "SELECT paths FROM conflicts WHERE a=?1 AND b=?2",
            [&f.a, &f.b],
            |r| r.get(0),
        )
        .optional()?;
    let paths = serde_json::to_string(&f.paths)?;
    match (old, f.paths.is_empty()) {
        (None, true) => {}
        (None, false) => {
            db.execute(
                "INSERT INTO conflicts(a, b, a_version, b_version, paths, since) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![f.a, f.b, f.a_version, f.b_version, paths, now()],
            )?;
            announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
        }
        (Some(_), true) => {
            db.execute("DELETE FROM conflicts WHERE a=?1 AND b=?2", [&f.a, &f.b])?;
            announce(db, "conflict_cleared", &f.a, &f.b, &[])?;
        }
        (Some(old), false) => {
            db.execute(
                "UPDATE conflicts SET a_version=?3, b_version=?4, paths=?5 WHERE a=?1 AND b=?2",
                params![f.a, f.b, f.a_version, f.b_version, paths],
            )?;
            if old != paths {
                announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
            }
        }
    }
    Ok(())
}

/// One event per change involved, so each author's event stream is complete.
fn announce(db: &Connection, kind: &str, a: &str, b: &str, paths: &[String]) -> Result<()> {
    if b.is_empty() {
        event(
            db,
            kind,
            Some(a),
            json!({"with": Value::Null, "paths": paths}),
        )?;
    } else {
        event(db, kind, Some(a), json!({"with": b, "paths": paths}))?;
        event(db, kind, Some(b), json!({"with": a, "paths": paths}))?;
    }
    Ok(())
}

/// Drop conflicts that involve a change which is no longer open.
pub fn purge(db: &Connection) -> Result<()> {
    let open = "(SELECT id FROM changes WHERE state='open')";
    let sql =
        format!("SELECT a, b FROM conflicts WHERE a NOT IN {open} OR (b<>'' AND b NOT IN {open})");
    let stale: Vec<(String, String)> = db
        .prepare(&sql)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (a, b) in stale {
        db.execute("DELETE FROM conflicts WHERE a=?1 AND b=?2", [&a, &b])?;
        announce(db, "conflict_cleared", &a, &b, &[])?;
    }
    Ok(())
}

/// Current conflicts of one change, for display.
pub fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT CASE WHEN a=?1 THEN b ELSE a END, paths, since FROM conflicts WHERE a=?1 OR b=?1 ORDER BY since",
    )?;
    let rows: Vec<(String, String, i64)> = stmt
        .query_map([change], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (other, paths, since) in rows {
        let paths: Value = serde_json::from_str(&paths)?;
        if other.is_empty() {
            out.push(json!({"with": Value::Null, "paths": paths, "since": since}));
        } else {
            let who: Option<(String, String)> = db
                .query_row(
                    "SELECT title, name FROM changes WHERE id=?1",
                    [&other],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (title, name) = who.unwrap_or_default();
            out.push(json!({"with": other, "title": title, "name": name, "paths": paths, "since": since}));
        }
    }
    Ok(out)
}

/// Could two sets of changed paths touch the same thing? A cheap filter
/// before the real merge: same file, or a file on one side where the other
/// side has a directory.
fn overlap(a: &[String], b: &[String]) -> bool {
    let set_a: HashSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: HashSet<&str> = b.iter().map(String::as_str).collect();
    let parents = |p: &str| -> Vec<String> {
        p.match_indices('/')
            .map(|(i, _)| p[..i].to_string())
            .collect()
    };
    b.iter().any(|p| {
        set_a.contains(p.as_str()) || parents(p).iter().any(|d| set_a.contains(d.as_str()))
    }) || a
        .iter()
        .any(|p| parents(p).iter().any(|d| set_b.contains(d.as_str())))
}

#[cfg(test)]
mod tests {
    use super::overlap;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn overlap_same_file_or_file_against_directory() {
        assert!(overlap(&v(&["a/b.rs"]), &v(&["x", "a/b.rs"])));
        assert!(overlap(&v(&["a"]), &v(&["a/b.rs"])));
        assert!(overlap(&v(&["a/b/c"]), &v(&["a/b"])));
        assert!(!overlap(&v(&["a/b.rs"]), &v(&["a/c.rs"])));
        assert!(!overlap(&v(&["ab"]), &v(&["a/b"])));
        assert!(!overlap(&v(&[]), &v(&["a"])));
    }
}
