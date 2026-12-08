//! Duty 2: find conflicts and tell the authors.
//!
//! Everything here is advice. The check that counts is made again when a
//! candidate is formed in the queue.
use crate::error::{Error, Result, err};
use crate::git::Merge;
use crate::store::{Store, column, event, meta_get, now, one, row, rows};
use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};
use std::collections::HashSet;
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

impl TryFrom<&Row<'_>> for Latest {
    type Error = rusqlite::Error;
    fn try_from(r: &Row) -> rusqlite::Result<Latest> {
        let (change, version, seq, tree, base) = r.try_into()?;
        Ok(Latest {
            change,
            version,
            seq,
            tree,
            base,
        })
    }
}

/// The newest version of one change.
pub fn latest(db: &Connection, change: &str) -> Result<Option<Latest>> {
    let sql = format!("{LATEST} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    row(db, &sql, [change])
}

/// The newest version of every open change.
pub fn latest_open(db: &Connection) -> Result<Vec<Latest>> {
    let sql = format!(
        "{LATEST} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=v.change_id) ORDER BY v.change_id"
    );
    rows(db, &sql, [])
}

/// The base tree to merge a version from.
///
/// Normally the tree of its base commit. But when an earlier version of the
/// same change has landed and this version's base does not contain that
/// landing yet, the base is this version's base with the landed version on
/// it: what is new in this version is its difference from what already
/// landed. A landing that was taken back out of main is not in it any more,
/// and does not count.
pub fn effective_base(store: &Store, v: &Latest) -> Result<String> {
    // Landings are the commits on main's first-parent line, recorded in the
    // order they have there. A base that is a landing itself is placed by
    // that order, without asking git. Both rows come from one statement, so
    // they are of one reading of main.
    let landed: Option<(String, String, String, i64, Option<i64>)> = row(
        &store.db,
        "SELECT l.main_commit, lv.tree, lv.base, l.rowid,
                (SELECT rowid FROM landings WHERE main_commit=?3)
         FROM landings l JOIN versions lv ON lv.commit_sha=l.version
         WHERE l.change_id=?1 AND lv.seq<=?2
           AND l.main_commit NOT IN (SELECT landing FROM reverted)
         ORDER BY l.rowid DESC LIMIT 1",
        params![v.change, v.seq, v.base],
    )?;
    let Some((main_commit, landed_tree, landed_base, row, base_row)) = landed else {
        return store.git.tree_of(&v.base);
    };
    let contained = match base_row {
        Some(base_row) => row <= base_row,
        None => store.git.is_ancestor(&main_commit, &v.base)?,
    };
    if contained {
        return store.git.tree_of(&v.base);
    }
    if landed_base == v.base {
        return Ok(landed_tree);
    }
    // Based elsewhere (the directory caught up with main after the landed
    // version was made, say): what landed, moved onto this version's base,
    // by the same merge as everything else. Merges are remembered, so this
    // is worked out once. If it does not go, the landing is not counted.
    let base_tree = store.git.tree_of(&v.base)?;
    let landed_from = store.git.tree_of(&landed_base)?;
    let moved = store.merge3(&landed_from, &landed_tree, &base_tree)?;
    Ok(if moved.clean() { moved.tree } else { base_tree })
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
    let lock = store.lock_file("refresh.lock")?;
    let until = Instant::now() + Duration::from_secs(2);
    while lock.try_lock().is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    refresh_locked(store, scope)
}

fn refresh_locked(store: &Store, scope: Option<&str>) -> Result<()> {
    if std::env::var("AIGIT_TEST_ERRORPOINT").is_ok_and(|point| point == "conflict_refresh") {
        return err("test_refresh", "测试用冲突重算错误");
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
        let done = "DELETE FROM stale WHERE id<=?1 AND (?2 IS NULL OR change_id=?2)";
        db.execute(done, params![owed, scope])?;
        purge(db)
    })
}

/// Do the refreshes that were asked for and never finished: whoever asked died
/// before doing them, or is about to. Advice only, so a failure here is not
/// the caller's failure; the note stays and the next command tries again.
pub fn catch_up(store: &Store) {
    // Merge rules changed since the conflicts were worked out: they are
    // owed again (`merges.rs`).
    let _ = store.same_rules(false);
    let owed = column::<String>(&store.db, "SELECT DISTINCT change_id FROM stale", []);
    let Ok(owed) = owed else { return };
    if owed.is_empty() {
        return;
    }
    // Someone is refreshing right now, so they are alive. What they do not
    // cover keeps its note, and the next command looks again.
    let lock = store.lock_file("refresh.lock");
    if !lock.as_ref().is_ok_and(|lock| lock.try_lock().is_ok()) {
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
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    let latest = || Ok::<_, Error>(latest(db, change)?.is_some_and(|l| l.version == version));
    Ok(state.as_deref() == Some("open") && latest()?)
}

fn apply(db: &Connection, f: &Found) -> Result<()> {
    if !still_latest(db, &f.a, &f.a_version)?
        || (!f.b.is_empty() && !still_latest(db, &f.b, &f.b_version)?)
    {
        return Ok(()); // computed from a version that has been replaced since
    }
    let old: Option<String> = one(
        db,
        "SELECT paths FROM conflicts WHERE a=?1 AND b=?2",
        [&f.a, &f.b],
    )?;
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
        event(db, kind, Some(a), json!({"with": null, "paths": paths}))?;
    } else {
        let who_a = crate::names::change_who(db, a)?.map(|w| w.to_json());
        let who_b = crate::names::change_who(db, b)?.map(|w| w.to_json());
        event(
            db,
            kind,
            Some(a),
            json!({"with": b, "paths": paths, "who": who_a, "with_who": who_b}),
        )?;
        event(
            db,
            kind,
            Some(b),
            json!({"with": a, "paths": paths, "who": who_b, "with_who": who_a}),
        )?;
    }
    Ok(())
}

/// Drop conflicts that involve a change which is no longer open.
pub fn purge(db: &Connection) -> Result<()> {
    let open = "(SELECT id FROM changes WHERE state='open')";
    let sql =
        format!("SELECT a, b FROM conflicts WHERE a NOT IN {open} OR (b<>'' AND b NOT IN {open})");
    for (a, b) in rows::<(String, String)>(db, &sql, [])? {
        db.execute("DELETE FROM conflicts WHERE a=?1 AND b=?2", [&a, &b])?;
        announce(db, "conflict_cleared", &a, &b, &[])?;
    }
    Ok(())
}

/// Current conflicts of one change, for display.
pub fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let sql = "SELECT CASE WHEN x.a=?1 THEN x.b ELSE x.a END, x.paths, x.since,
                      c.title, c.name, v.name, v.email, v.machine, v.machine_id, v.agent
               FROM conflicts x
               LEFT JOIN changes c ON c.id = CASE WHEN x.a=?1 THEN x.b ELSE x.a END
               LEFT JOIN versions v ON v.change_id = c.id
                 AND v.seq = (SELECT MAX(seq) FROM versions WHERE change_id = c.id)
               WHERE x.a=?1 OR x.b=?1
               ORDER BY x.since";
    type Row = (
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut out = vec![];
    for (other, paths, since, title, name, v_name, v_email, v_mach, v_mid, v_agent) in
        rows::<Row>(db, sql, [change])?
    {
        let paths: Value = serde_json::from_str(&paths)?;
        if other.is_empty() {
            out.push(json!({"with": null, "with_who": null, "paths": paths, "since": since}));
        } else {
            let who = name.as_ref().map(|fallback| {
                crate::names::who_or_name((v_name, v_email, v_mach, v_mid, v_agent), fallback)
                    .to_json()
            });
            // `who` is the other change's author, as it has always been
            // here; `with_who` is the same, under the name events give it.
            out.push(json!({
                "with": other, "title": title.unwrap_or_default(), "name": name.unwrap_or_default(),
                "who": who.clone(), "with_who": who, "paths": paths, "since": since,
            }));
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
    b.iter().any(|p| and_up(p).any(|d| set_a.contains(d)))
        || a.iter().any(|p| and_up(p).any(|d| set_b.contains(d)))
}

/// The directories a path is in, then the path itself.
fn and_up(path: &str) -> impl Iterator<Item = &str> {
    let dirs = path.match_indices('/').map(|(i, _)| &path[..i]);
    dirs.chain([path])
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
