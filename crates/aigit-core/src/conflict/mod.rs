//! Duty 2: find conflicts and tell the authors.
//!
//! Everything here is advice. The check that counts is made again when a
//! candidate is formed in the queue.
mod apply;
pub(crate) mod filter;
mod refresh;
pub(crate) mod text;

pub(crate) use refresh::{catch_up, refresh};
pub use text::disjoint_text_edits;

use crate::error::Result;
use crate::git::Merge;
use crate::store::{Store, event, row, rows};
use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};

/// What a merge needs to know about one version.
#[derive(Clone, Debug)]
pub(crate) struct Latest {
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
pub(crate) fn latest(db: &Connection, change: &str) -> Result<Option<Latest>> {
    let sql = format!("{LATEST} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    row(db, &sql, [change])
}

/// The newest version of every open change.
pub(crate) fn latest_open(db: &Connection) -> Result<Vec<Latest>> {
    let sql = format!(
        "{LATEST} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id"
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
pub(crate) fn effective_base(store: &Store, v: &Latest) -> Result<String> {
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
pub(crate) fn merge_onto(store: &Store, v: &Latest, onto_tree: &str) -> Result<Merge> {
    let base_tree = effective_base(store, v)?;
    store.merge3(&base_tree, &v.tree, onto_tree)
}

/// One event per change involved, so each author's event stream is complete.
pub(super) fn announce(
    db: &Connection,
    kind: &str,
    a: &str,
    b: &str,
    paths: &[String],
) -> Result<()> {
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
pub(crate) fn purge(db: &Connection) -> Result<()> {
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
pub(crate) fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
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
            });
            let shown_name = who
                .as_ref()
                .map(|w| w.name.clone())
                .or(name)
                .unwrap_or_default();
            let who_json = who.map(|w| w.to_json());
            // `who` is the other change's author, as it has always been
            // here; `with_who` is the same, under the name events give it.
            out.push(json!({
                "with": other, "title": title.unwrap_or_default(), "name": shown_name,
                "who": who_json.clone(), "with_who": who_json, "paths": paths, "since": since,
            }));
        }
    }
    Ok(out)
}
