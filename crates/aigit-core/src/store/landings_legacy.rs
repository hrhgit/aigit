//! Transitional projection from `trunk_landings` into legacy format-2 tables
//! (`landings`, `reverted`) and late-`publish` promotion.
//!
//! Deletion condition: remove once data directory format bumps to 3 (or legacy
//! format-2 readers prior to `trunk_landings` are no longer supported).
use super::db::{event, one, rows};
use super::landings::has_version;
use super::now;
use super::trunk_step::BatchPlan;
use crate::error::Result;
use crate::names::opt_who;
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::HashMap;

/// Rebuild `landings` and `reverted` completely from `trunk_landings` JOIN
/// `versions` in trunk `(step_no, batch_ord)` order. Optional `old_rev_created`
/// preserves original `reverted.created` timestamps during format-1 upgrade.
pub(crate) fn project_full(
    db: &Connection,
    old_rev_created: Option<&HashMap<String, i64>>,
) -> Result<()> {
    db.execute("DELETE FROM reverted", [])?;
    db.execute("DELETE FROM landings", [])?;
    db.execute(
        "INSERT INTO landings(
           main_commit, change_id, version, created, name, email, machine, machine_id, agent)
         SELECT tl.main_commit, tl.change_id, tl.version, tl.created,
                tl.name, tl.email, tl.machine, tl.machine_id, tl.agent
         FROM trunk_landings tl
         JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
         ORDER BY tl.step_no, tl.batch_ord",
        [],
    )?;
    let rev_rows = rows::<(String, String)>(
        db,
        "SELECT tl.main_commit, tl.reverted_by
         FROM trunk_landings tl
         JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
         WHERE tl.reverted_step IS NOT NULL
         ORDER BY tl.reverted_step, tl.reverted_ord, tl.step_no, tl.batch_ord",
        [],
    )?;
    let ts = now();
    let mut stmt = db.prepare_cached(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
    )?;
    for (landing, rev_mc) in rev_rows {
        let created = old_rev_created
            .and_then(|m| m.get(&landing).copied())
            .unwrap_or(ts);
        stmt.execute(params![landing, rev_mc, created])?;
    }
    Ok(())
}

/// Remove legacy `landings` and `reverted` rows originating after `fork_step`
/// (must run BEFORE `trunk_landings` rows above `fork_step` are undone).
pub(crate) fn project_undo_above_step(db: &Connection, fork_step: i64) -> Result<()> {
    db.prepare_cached(
        "DELETE FROM reverted
         WHERE landing IN (SELECT main_commit FROM trunk_landings WHERE step_no>?1)",
    )?
    .execute([fork_step])?;
    db.prepare_cached(
        "DELETE FROM reverted
         WHERE landing IN (SELECT main_commit FROM trunk_landings WHERE reverted_step>?1)",
    )?
    .execute([fork_step])?;
    db.prepare_cached(
        "DELETE FROM landings
         WHERE main_commit IN (SELECT main_commit FROM trunk_landings WHERE step_no>?1)",
    )?
    .execute([fork_step])?;
    Ok(())
}

/// Incrementally project one `BatchPlan` into legacy `landings` and `reverted`.
pub(crate) fn project_batch_delta(db: &Connection, plan: &BatchPlan, ts: i64) -> Result<()> {
    for ins in &plan.inserts {
        if !has_version(db, &ins.change_id, &ins.version)? {
            continue;
        }
        db.prepare_cached(
            "INSERT OR IGNORE INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            ins.main_commit,
            ins.change_id,
            ins.version,
            ts,
            ins.who.name,
            ins.who.email,
            ins.who.machine,
            ins.who.machine_id,
            ins.who.agent,
        ])?;
        if let Some(rev) = &ins.reverted_by {
            db.prepare_cached(
                "INSERT OR IGNORE INTO reverted(landing, main_commit, created)
                 VALUES(?1, ?2, ?3)",
            )?
            .execute(params![ins.main_commit, rev, ts])?;
        }
    }
    for cr in &plan.prior_commit_reverts {
        let in_landings = one::<i64>(
            db,
            "SELECT 1 FROM landings WHERE main_commit=?1",
            [&cr.target],
        )?
        .is_some();
        if in_landings {
            db.prepare_cached(
                "INSERT OR IGNORE INTO reverted(landing, main_commit, created)
                 VALUES(?1, ?2, ?3)",
            )?
            .execute(params![cr.target, cr.reverted_by, ts])?;
        }
    }
    Ok(())
}

/// Called inside `publish`'s write transaction when a new `(change, version)`
/// is inserted: project any pre-existing `trunk_landings` rows for that
/// version into legacy `landings`/`reverted` and emit `landed` for each
/// currently live landing commit in trunk order. Returns `true` if any pending
/// rows were promoted.
pub(crate) fn promote_on_publish(db: &Connection, change: &str, version: &str) -> Result<bool> {
    type PendingRow = (
        String,
        i64,
        i64,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let pending = rows::<PendingRow>(
        db,
        "SELECT main_commit, step_no, batch_ord, reverted_by, created,
                name, email, machine, machine_id, agent
         FROM trunk_landings
         WHERE change_id=?1 AND version=?2
         ORDER BY step_no, batch_ord",
        [change, version],
    )?;
    if pending.is_empty() {
        return Ok(false);
    }
    let (min_step, min_ord) = (pending[0].1, pending[0].2);
    let out_of_order = one::<i64>(
        db,
        "SELECT 1 FROM landings l
         JOIN trunk_landings tl ON tl.main_commit=l.main_commit
         WHERE l.change_id=?1 AND (tl.step_no>?2 OR (tl.step_no=?2 AND tl.batch_ord>?3))
         LIMIT 1",
        params![change, min_step, min_ord],
    )?
    .is_some();
    let ts = now();
    if out_of_order {
        db.prepare_cached("DELETE FROM landings WHERE change_id=?1")?
            .execute([change])?;
        db.prepare_cached(
            "INSERT INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             SELECT tl.main_commit, tl.change_id, tl.version, tl.created,
                    tl.name, tl.email, tl.machine, tl.machine_id, tl.agent
             FROM trunk_landings tl
             JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
             WHERE tl.change_id=?1
             ORDER BY tl.step_no, tl.batch_ord",
        )?
        .execute([change])?;
    } else {
        let mut ins = db.prepare_cached(
            "INSERT OR IGNORE INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for (mc, _, _, _, created, n, e, m, mid, a) in &pending {
            ins.execute(params![mc, change, version, created, n, e, m, mid, a])?;
        }
    }
    let mut rev_stmt = db.prepare_cached(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
    )?;
    for (mc, _, _, rev_by, _, n, e, m, mid, a) in pending {
        if let Some(rev) = rev_by {
            rev_stmt.execute(params![mc, rev, ts])?;
        } else {
            let mut data = json!({
                "entry": serde_json::Value::Null,
                "version": version,
                "main": mc,
            });
            if let Some(who) = opt_who((n, e, m, mid, a)) {
                data["who"] = who.to_json();
            }
            event(db, "landed", Some(change), data)?;
        }
    }
    Ok(true)
}
