//! What counts as a landing on main.
//!
//! A commit on main's first-parent line is a landing when its trailers name
//! a change and a version (`Aigit-Change`, `Aigit-Version`) and this center
//! has that version of that change. Trailers written by hand, or copied from
//! elsewhere, name a version the center does not have: such a commit is a
//! commit from outside, like any other (`main_advanced.external`). Only the
//! center that lands produces landings (`docs/core/README.md`).
//!
//! A version may come to the center after its landing was read: a center
//! that follows another one (multi-machine sync) reads main first and
//! fetches the versions after. So a commit that names a version not known
//! yet is kept as a claim (`claims`); when that version is recorded
//! (`settle`), the claim becomes the landing it is. Claims are worked out
//! from main like landings: read anew with them when main is.
use crate::error::Result;
use crate::names::Who;
use crate::queue;
use crate::store::{column, event, now, one, row};
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::HashSet;

/// Inside the write that records main: the commit `commit` names `change`
/// and `version`, written by `who`. A landing when the center has that
/// version; else a claim, kept for when it comes. Returns whether it is a
/// landing. `announce`: say `landed` (not when main is read anew and it was
/// said before); `taken`: the landings taken back by a commit read in the
/// same go, whose requests are not landed by it.
pub(crate) fn record(
    db: &Connection,
    commit: &str,
    change: &str,
    version: &str,
    who: &Who,
    announce: &dyn Fn(&str, &str) -> bool,
    taken: &HashSet<String>,
) -> Result<bool> {
    let sql = "SELECT 1 FROM versions WHERE commit_sha=?1 AND change_id=?2";
    if one::<i64>(db, sql, [version, change])?.is_none() {
        db.execute(
            "INSERT OR IGNORE INTO claims(main_commit, change_id, version, name, email, machine, machine_id, agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![commit, change, version, who.name, who.email, who.machine, who.machine_id, who.agent],
        )?;
        return Ok(false);
    }
    add(
        db,
        commit,
        change,
        version,
        who,
        announce(change, version),
        taken,
    )?;
    Ok(true)
}

/// Record a landing and what follows from it.
fn add(
    db: &Connection,
    commit: &str,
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
    // Back in main: no longer one it was put back from.
    db.execute("DELETE FROM dropped WHERE landing=?1", [commit])?;
    let mut entry = None;
    // A landing taken back in the same batch does not advance any request:
    // neither the one that made this candidate nor one asking for the same version.
    if !taken.contains(commit) {
        let made = crate::store::landed_candidate(db, commit)?;
        entry = made.last().copied();
        let asked = column(
            db,
            "SELECT id FROM queue WHERE change_id=?1 AND version=?2 AND kind='land' ORDER BY id",
            [change, version],
        )?;
        let shifted = queue::shift_all(db, &asked, queue::IN_LINE, queue::To::Landed)?;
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

/// Inside the write that records `version` of `change`: a commit on main
/// that named it before it was known is its landing now.
pub(crate) fn settle(db: &Connection, change: &str, version: &str) -> Result<()> {
    type Claim = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let sql = "SELECT main_commit, name, email, machine, machine_id, agent FROM claims
               WHERE change_id=?1 AND version=?2";
    let Some((commit, name, email, machine, machine_id, agent)) =
        row::<Claim>(db, sql, [change, version])?
    else {
        return Ok(());
    };
    db.execute("DELETE FROM claims WHERE main_commit=?1", [&commit])?;
    // A claim already taken back while waiting for its version must never
    // become a landing or emit `landed`.
    if one::<i64>(db, "SELECT 1 FROM reverted WHERE landing=?1", [&commit])?.is_some() {
        return Ok(());
    }
    let who = Who {
        name,
        email,
        machine,
        machine_id,
        agent,
    };
    add(db, &commit, change, version, &who, true, &HashSet::new())
}

/// Main is read anew: what it claims is worked out again with it.
pub(crate) fn forget_claims(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM claims", [])?;
    Ok(())
}
