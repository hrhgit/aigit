//! What counts as a landing on main.
//!
//! A commit on main's first-parent line is a landing when its trailers name
//! a change and a version (`Aigit-Change`, `Aigit-Version`) and this center
//! has that version of that change. Trailers written by hand, or copied from
//! elsewhere, name a version the center does not have: such a commit is a
//! commit from outside, like any other (`main_advanced.external`). Only the
//! center that lands produces landings (`docs/core/README.md`).
use crate::error::Result;
use crate::names::Who;
use crate::queue;
use crate::store::{column, event, now, one};
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::HashSet;

/// Inside the write that records main: the commit `commit` names `change`
/// and `version`, written by `who`. A landing when the center has that
/// version; else an outside commit. Returns whether it is a landing.
/// `announce`: say `landed` (not when main is read anew and it was said
/// before); `taken`: the landings taken back by a commit read in the same
/// go, whose requests are not landed by it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    change: &str,
    version: &str,
    who: &Who,
    announce: &dyn Fn(&str, &str) -> bool,
    taken: &HashSet<String>,
) -> Result<bool> {
    let sql = "SELECT 1 FROM versions WHERE commit_sha=?1 AND change_id=?2";
    if one::<i64>(db, sql, [version, change])?.is_none() {
        return Ok(false);
    }
    add(
        db,
        commit,
        prev_main,
        change,
        version,
        who,
        announce(change, version),
        taken,
    )?;
    Ok(true)
}

/// Record a landing and what follows from it.
#[allow(clippy::too_many_arguments)]
fn add(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    change: &str,
    version: &str,
    who: &Who,
    announce: bool,
    taken: &HashSet<String>,
) -> Result<()> {
    let added = db.execute(
        "INSERT OR IGNORE INTO landings(main_commit, change_id, version, created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![commit, change, version, now(), who.name, who.email, who.machine, who.machine_id, who.agent],
    )?;
    if added == 0 {
        return Ok(());
    }
    let mut entry = None;
    // A landing taken back in the same batch does not advance any request:
    // neither the one that made this candidate nor one asking for the same version.
    if !taken.contains(commit) {
        let made = crate::store::landed_candidate(db, commit, prev_main)?;
        entry = made.last().copied();
        let asked = column::<i64>(
            db,
            "SELECT id FROM queue
             WHERE change_id=?1 AND version=?2 AND kind='land' AND outcome IS NULL
             ORDER BY id",
            [change, version],
        )?;
        let mut shifted = Vec::new();
        for &id in &asked {
            if queue::settle_landed_in(db, id, commit, prev_main, true)? {
                shifted.push(id);
            }
        }
        if entry.is_none() {
            entry = shifted.last().copied();
        }
    }
    if announce {
        let data =
            json!({"entry": entry, "version": version, "main": commit, "who": who.to_json()});
        event(db, "landed", Some(change), data)?;
    }
    Ok(())
}
