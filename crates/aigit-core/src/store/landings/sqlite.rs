use super::{
    ChangeLandingRow, CommitLanding, EarlierLandingRow, LiveLandedVersionRow, LiveLanding,
    RevertInfo,
};
use crate::error::Result;
use crate::git::StepBatch;
use crate::names::{Who, opt_who};
use crate::store::db::{column, event, one, row, rows};
use crate::store::trunk_step::BatchPlan;
use crate::store::Connection;
use rusqlite::{params, params_from_iter};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

type OptWhoRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Chunk size for `IN (...)` batch queries (well below SQLite's bind limit).
const BATCH_CHUNK: usize = 400;

/// Static SQL subqueries for `publish/changes.rs::base_select_sql`, querying
/// `trunk_landings` directly in trunk order (`step_no, batch_ord`) via indexed
/// lookups (`trunk_landings_change`).
macro_rules! change_landing_count_sql {
    () => {
        "(SELECT COUNT(*) FROM trunk_landings tl
          WHERE tl.change_id=c.id AND tl.reverted_by IS NULL
            AND EXISTS(SELECT 1 FROM versions lv
                       WHERE lv.commit_sha=tl.version AND lv.change_id=tl.change_id))"
    };
}
macro_rules! latest_version_landed_sql {
    () => {
        "EXISTS(SELECT 1 FROM trunk_landings tl
                WHERE tl.change_id=c.id AND tl.version=v.commit_sha
                  AND tl.reverted_by IS NULL)"
    };
}
macro_rules! last_landing_join_sql {
    () => {
        "LEFT JOIN trunk_landings ll ON ll.main_commit=(
           SELECT tl.main_commit FROM trunk_landings tl
           WHERE tl.change_id=c.id AND tl.reverted_by IS NULL
             AND EXISTS(SELECT 1 FROM versions lv
                        WHERE lv.commit_sha=tl.version AND lv.change_id=tl.change_id)
           ORDER BY tl.step_no DESC, tl.batch_ord DESC LIMIT 1
         )"
    };
}
pub(crate) use {change_landing_count_sql, last_landing_join_sql, latest_version_landed_sql};

/// Whether `(change, version)` exists in `versions`.
pub(crate) fn has_version(db: &Connection, change: &str, version: &str) -> Result<bool> {
    Ok(one::<i64>(
        db,
        "SELECT 1 FROM versions WHERE commit_sha=?1 AND change_id=?2",
        [version, change],
    )?
    .is_some())
}

/// Commit-level lookup in `trunk_landings` (primary key).
pub(crate) fn commit_landing(db: &Connection, commit: &str) -> Result<Option<CommitLanding>> {
    type Raw = (String, String, Option<String>, i64, i64, i64);
    let sql = "SELECT change_id, version, reverted_by, step_no, batch_ord, on_first_parent
               FROM trunk_landings WHERE main_commit=?1";
    Ok(row::<Raw>(db, sql, [commit])?.map(
        |(change_id, version, reverted_by, step_no, batch_ord, on_fp)| CommitLanding {
            main_commit: commit.to_string(),
            change_id,
            version,
            reverted_by,
            step_no,
            batch_ord,
            on_first_parent: on_fp != 0,
        },
    ))
}

/// Revert details for one landing commit, if reverted in `trunk_landings`.
pub(crate) fn commit_revert_info(db: &Connection, commit: &str) -> Result<Option<RevertInfo>> {
    type Raw = (Option<String>, Option<i64>, Option<i64>, i64, i64);
    let sql = "SELECT reverted_by, reverted_step, reverted_ord, step_no, batch_ord
               FROM trunk_landings WHERE main_commit=?1";
    let Some((Some(reverted_by), reverted_step, reverted_ord, step_no, batch_ord)) =
        row::<Raw>(db, sql, [commit])?
    else {
        return Ok(None);
    };
    Ok(Some(RevertInfo {
        reverted_by,
        reverted_step,
        reverted_ord,
        step_no,
        batch_ord,
    }))
}

/// Whether `commit` is a trunk landing commit not yet directly reverted.
pub(crate) fn is_commit_live(db: &Connection, commit: &str) -> Result<bool> {
    Ok(one::<i64>(
        db,
        "SELECT 1 FROM trunk_landings WHERE main_commit=?1 AND reverted_by IS NULL",
        [commit],
    )?
    .is_some())
}

/// Whether `commit` is any landing commit recorded on trunk (reverted or live).
pub(crate) fn commit_exists(db: &Connection, commit: &str) -> Result<bool> {
    Ok(one::<i64>(
        db,
        "SELECT 1 FROM trunk_landings WHERE main_commit=?1",
        [commit],
    )?
    .is_some())
}

/// Three-part author identity (`Who`) recorded on a trunk landing commit.
pub(crate) fn landing_who(db: &Connection, commit: &str) -> Result<Option<Who>> {
    let sql = "SELECT name, email, machine, machine_id, agent
               FROM trunk_landings WHERE main_commit=?1";
    Ok(row::<OptWhoRow>(db, sql, [commit])?.and_then(opt_who))
}

/// Latest live landing commit for known `(change, version)` in trunk order.
pub(crate) fn latest_known_live_for_version(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<(String, i64)>> {
    if !has_version(db, change, version)? {
        return Ok(None);
    }
    let sql = "SELECT main_commit, created
               FROM trunk_landings
               WHERE change_id=?1 AND version=?2 AND reverted_by IS NULL
               ORDER BY step_no DESC, batch_ord DESC LIMIT 1";
    row(db, sql, [change, version])
}

/// Live landing snapshot for one commit if present and unreverted (`known_only`
/// filters to rows whose `(change_id, version)` exists in `versions`).
pub(crate) fn live_commit_snapshot(
    db: &Connection,
    commit: &str,
) -> Result<Option<(LiveLanding, bool)>> {
    type Raw = (
        String,
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    );
    let sql = "SELECT tl.change_id, tl.version, tl.created, tl.step_no, tl.batch_ord,
                      tl.name, tl.email, tl.machine, tl.machine_id, tl.agent,
                      EXISTS(SELECT 1 FROM versions v
                             WHERE v.commit_sha=tl.version AND v.change_id=tl.change_id)
               FROM trunk_landings tl
               WHERE tl.main_commit=?1 AND tl.reverted_by IS NULL";
    Ok(row::<Raw>(db, sql, [commit])?.map(
        |(change_id, version, created, step_no, batch_ord, n, e, m, mid, a, known)| {
            (
                LiveLanding {
                    main_commit: commit.to_string(),
                    change_id,
                    version,
                    created,
                    step_no,
                    batch_ord,
                    who: opt_who((n, e, m, mid, a)),
                },
                known != 0,
            )
        },
    ))
}

/// All live rows currently in `trunk_landings`, returning `(known_live, all_live_changes)`.
pub(crate) fn all_live_from_trunk(
    db: &Connection,
) -> Result<(BTreeMap<String, LiveLanding>, BTreeMap<String, String>)> {
    type Raw = (
        String,
        String,
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    );
    let sql = "SELECT tl.main_commit, tl.change_id, tl.version, tl.created,
                      tl.step_no, tl.batch_ord,
                      tl.name, tl.email, tl.machine, tl.machine_id, tl.agent,
                      EXISTS(SELECT 1 FROM versions v
                             WHERE v.commit_sha=tl.version AND v.change_id=tl.change_id)
               FROM trunk_landings tl
               WHERE tl.reverted_by IS NULL
               ORDER BY tl.step_no, tl.batch_ord";
    let mut known_live = BTreeMap::new();
    let mut all_live = BTreeMap::new();
    for (mc, ch, ver, created, step_no, batch_ord, n, e, m, mid, a, known) in
        rows::<Raw>(db, sql, [])?
    {
        all_live.insert(mc.clone(), ch.clone());
        if known != 0 {
            known_live.insert(
                mc.clone(),
                LiveLanding {
                    main_commit: mc,
                    change_id: ch,
                    version: ver,
                    created,
                    step_no,
                    batch_ord,
                    who: opt_who((n, e, m, mid, a)),
                },
            );
        }
    }
    Ok((known_live, all_live))
}

/// Commit SHAs affected by undoing steps strictly above `fork_step`.
pub(crate) fn commits_above_step(db: &Connection, fork_step: i64) -> Result<Vec<String>> {
    let mut out = column::<String>(
        db,
        "SELECT main_commit FROM trunk_landings WHERE step_no>?1",
        [fork_step],
    )?;
    out.extend(column::<String>(
        db,
        "SELECT main_commit FROM trunk_landings WHERE reverted_step>?1",
        [fork_step],
    )?);
    Ok(out)
}

/// "Live at the trunk step bound to parameter `?n`": landed at or before that
/// step and not reverted by then. With the step `i64::MAX` this is "live now"
/// (`reverted_by IS NULL`).
fn live_at(n: u8) -> String {
    format!("tl.step_no<=?{n} AND (tl.reverted_by IS NULL OR tl.reverted_step>?{n})")
}

/// Landing commits of `(change, version)` live at trunk step `at`, with their
/// trunk positions `(main_commit, step_no, on_first_parent)`.
pub(crate) fn version_live_commits(
    db: &Connection,
    change: &str,
    version: &str,
    at: i64,
) -> Result<Vec<(String, i64, bool)>> {
    let sql = format!(
        "SELECT tl.main_commit, tl.step_no, tl.on_first_parent
         FROM trunk_landings tl
         WHERE tl.change_id=?1 AND tl.version=?2 AND {live}
         ORDER BY tl.step_no, tl.batch_ord",
        live = live_at(3)
    );
    Ok(
        rows::<(String, i64, i64)>(db, &sql, params![change, version, at])?
            .into_iter()
            .map(|(mc, step, fp)| (mc, step, fp != 0))
            .collect(),
    )
}

/// Latest landed version of `change` with `versions.seq <= ceiling` live at
/// trunk step `at`, ordered strictly by trunk position (`step_no DESC,
/// batch_ord DESC`, R-22).
pub(crate) fn latest_live_landed_version(
    db: &Connection,
    change: &str,
    ceiling: i64,
    at: i64,
) -> Result<Option<LiveLandedVersionRow>> {
    let sql = format!(
        "SELECT tl.main_commit, tl.version, lv.tree, lv.base, tl.step_no, lv.seq
         FROM trunk_landings tl
         JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
         WHERE tl.change_id=?1 AND lv.seq<=?2 AND {live}
         ORDER BY tl.step_no DESC, tl.batch_ord DESC LIMIT 1",
        live = live_at(3)
    );
    row(db, &sql, params![change, ceiling, at])
}

/// An ancestor reached through another parent can have a different history
/// than the first-parent step that introduced it. Supply only the candidate
/// rows of this change. Reachability decides which ones belong to that view.
pub(crate) fn side_candidates(
    db: &Connection,
    change: &str,
    ceiling: i64,
    at: i64,
) -> Result<Vec<(LiveLandedVersionRow, Option<String>)>> {
    let mut stmt = db.prepare_cached(
        "SELECT tl.main_commit, tl.version, lv.tree, lv.base, tl.step_no, lv.seq, tl.reverted_by
         FROM trunk_landings tl
         JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
         WHERE tl.change_id=?1 AND lv.seq<=?2 AND tl.step_no<=?3
         ORDER BY tl.step_no DESC, tl.batch_ord DESC",
    )?;
    let rows = stmt.query_map(params![change, ceiling, at], |r| {
        Ok((
            (
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ),
            r.get(6)?,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Landings made by trunk step `at` of the versions of `change` published on
/// `base` before `before_seq`, newest landing first, with their reverts
/// whenever made: whether one counts is judged against the base it is moved
/// onto, which may hold a landing that is reverted later.
pub(crate) fn earlier_landings_on(
    db: &Connection,
    change: &str,
    base: &str,
    before_seq: i64,
    at: i64,
) -> Result<Vec<EarlierLandingRow>> {
    rows(
        db,
        "SELECT tl.main_commit, tl.step_no, lv.tree, tl.reverted_by, tl.reverted_step
         FROM trunk_landings tl
         JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
         WHERE tl.change_id=?1 AND lv.base=?2 AND lv.seq<?3 AND tl.step_no<=?4
         ORDER BY tl.step_no DESC, tl.batch_ord DESC",
        params![change, base, before_seq, at],
    )
}

/// Distinct workdir `head` commits recorded on known live landed versions of
/// `change` with `versions.seq < before_seq`.
pub(crate) fn live_landed_heads_before(
    db: &Connection,
    change: &str,
    before_seq: i64,
) -> Result<Vec<String>> {
    let sql = "SELECT DISTINCT lv.head
               FROM trunk_landings tl
               JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
               WHERE tl.change_id=?1 AND lv.seq<?2 AND tl.reverted_by IS NULL
                 AND lv.head IS NOT NULL AND lv.head<>''";
    column(db, sql, params![change, before_seq])
}

/// Newest known live landed version of `change` with `versions.seq > seq`.
pub(crate) fn newer_live_landing(
    db: &Connection,
    change: &str,
    seq: i64,
) -> Result<Option<(String, String)>> {
    let sql = "SELECT tl.main_commit, tl.version
               FROM trunk_landings tl
               JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
               WHERE tl.change_id=?1 AND tl.reverted_by IS NULL AND v.seq>?2
               ORDER BY v.seq DESC, tl.step_no DESC, tl.batch_ord DESC LIMIT 1";
    row(db, sql, params![change, seq])
}

/// SQL condition on `tl`: the landing was made on this machine (its
/// `Aigit-Machine` is this center's). Each machine lands only its own
/// changes, so such a landing was live on this main before anything undid it.
const LANDED_HERE: &str = "tl.machine_id=(SELECT value FROM meta WHERE key='machine')";

/// Known landings of the selected changes in trunk order, reverted ones
/// included. A landing reverted in the step it arrived in was never live on a
/// main this center held, and is left out, unless it was landed here
/// (`LANDED_HERE`): a landing made here, undone here, then carried under a
/// shared-trunk merge sits in its revert's step once the steps are counted
/// again, yet readers here saw it live. Both rules read only trunk history and
/// this center's own machine id, so a rebuilt center lists the same.
pub(crate) fn batch_change_landings(
    db: &Connection,
    change_ids: &[&str],
) -> Result<HashMap<String, Vec<ChangeLandingRow>>> {
    let mut out: HashMap<String, Vec<ChangeLandingRow>> = HashMap::with_capacity(change_ids.len());
    for chunk in change_ids.chunks(BATCH_CHUNK) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT tl.change_id, tl.version, tl.main_commit, tl.reverted_by,
                    tl.name, tl.email, tl.machine, tl.machine_id, tl.agent, v.head
             FROM trunk_landings tl
             JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
             WHERE tl.change_id IN ({marks})
               AND (tl.reverted_step IS NOT tl.step_no OR {LANDED_HERE})
             ORDER BY tl.change_id, tl.step_no, tl.batch_ord"
        );
        let mut stmt = db.prepare(&sql)?;
        let iter = stmt.query_map(params_from_iter(chunk.iter().copied()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ),
            ))
        })?;
        for item in iter {
            let (cid, row) = item?;
            out.entry(cid).or_default().push(row);
        }
    }
    Ok(out)
}

/// First step reaching this commit, and whether the commit itself is on main's first-parent line.
pub(crate) fn trunk_position(db: &Connection, sha: &str) -> Result<Option<(i64, bool)>> {
    row(
        db,
        "SELECT step, first_parent FROM trunk_positions WHERE sha=?1",
        [sha],
    )
}

/// Both endpoints are on the indexed first-parent line. A side landing enters
/// the interval at the step of the merge that first brought it onto main.
pub(crate) fn live_between_steps(db: &Connection, from: i64, to: i64) -> Result<Vec<String>> {
    column(
        db,
        "SELECT main_commit FROM trunk_landings
                WHERE step_no>?1 AND step_no<=?2 AND reverted_by IS NULL
                ORDER BY step_no, batch_ord",
        [from, to],
    )
}

/// Inside `publish`'s write transaction, after a new `(change, version)` row:
/// landings of that version that reached trunk before the version reached this
/// center become known now. Emits `landed` for each one still live, in trunk
/// order. Returns whether there were any.
pub(crate) fn promote_on_publish(db: &Connection, change: &str, version: &str) -> Result<bool> {
    type Pending = (String, Option<String>, OptWhoRow);
    let sql = "SELECT main_commit, reverted_by, name, email, machine, machine_id, agent
               FROM trunk_landings
               WHERE change_id=?1 AND version=?2
               ORDER BY step_no, batch_ord";
    let mut stmt = db.prepare_cached(sql)?;
    let pending = stmt
        .query_map([change, version], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?),
            ))
        })?
        .collect::<rusqlite::Result<Vec<Pending>>>()?;
    for (main_commit, reverted_by, who) in &pending {
        if reverted_by.is_some() {
            continue;
        }
        let mut data = json!({"entry": null, "version": version, "main": main_commit});
        if let Some(who) = opt_who(who.clone()) {
            data["who"] = who.to_json();
        }
        event(db, "landed", Some(change), data)?;
    }
    Ok(!pending.is_empty())
}

pub(crate) fn positions_above(db: &Connection, step: i64) -> Result<Vec<String>> {
    column(db, "SELECT sha FROM trunk_positions WHERE step>?1", [step])
}

pub(crate) fn clear_trunk(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM trunk_landings", [])?;
    db.execute("DELETE FROM trunk_positions", [])?;
    Ok(())
}

pub(crate) fn insert_positions(db: &Connection, batch: &StepBatch, cur_step: i64) -> Result<()> {
    let mut position =
        db.prepare_cached("INSERT INTO trunk_positions(sha, step, first_parent) VALUES(?1,?2,?3)")?;
    for commit in &batch.commits {
        position.execute(params![commit.id, cur_step, commit.id == batch.tip_id])?;
    }
    Ok(())
}
pub(crate) fn undo_above_step(db: &Connection, fork_step: i64) -> Result<()> {
    db.execute("DELETE FROM trunk_positions WHERE step>?1", [fork_step])?;
    db.prepare_cached("DELETE FROM trunk_landings WHERE step_no>?1")?
        .execute([fork_step])?;
    db.prepare_cached(
        "UPDATE trunk_landings
         SET reverted_by=NULL, reverted_step=NULL, reverted_ord=NULL
         WHERE reverted_step>?1",
    )?
    .execute([fork_step])?;
    Ok(())
}

pub(crate) fn landing_times_above(db: &Connection, step: i64) -> Result<HashMap<String, i64>> {
    let mut stmt =
        db.prepare_cached("SELECT main_commit, created FROM trunk_landings WHERE step_no>?1")?;
    let rows = stmt.query_map([step], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn apply_plan_to_trunk(
    db: &Connection,
    plan: &BatchPlan,
    ts: i64,
    old_created: &HashMap<String, i64>,
) -> Result<()> {
    let mut ins_stmt = db.prepare_cached(
        "INSERT INTO trunk_landings(
           main_commit, change_id, version, step_no, batch_ord, on_first_parent,
           reverted_by, reverted_step, reverted_ord,
           created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )?;
    for ins in &plan.inserts {
        let created = old_created.get(&ins.main_commit).copied().unwrap_or(ts);
        ins_stmt.execute(params![
            ins.main_commit,
            ins.change_id,
            ins.version,
            ins.step_no,
            ins.batch_ord,
            i64::from(ins.on_first_parent),
            ins.reverted_by,
            ins.reverted_step,
            ins.reverted_ord,
            created,
            ins.who.name,
            ins.who.email,
            ins.who.machine,
            ins.who.machine_id,
            ins.who.agent,
        ])?;
    }
    let mut cr_stmt = db.prepare_cached(
        "UPDATE trunk_landings
         SET reverted_by=?2, reverted_step=?3, reverted_ord=?4
         WHERE main_commit=?1 AND reverted_by IS NULL",
    )?;
    for cr in &plan.prior_commit_reverts {
        cr_stmt.execute(params![
            cr.target,
            cr.reverted_by,
            cr.reverted_step,
            cr.reverted_ord,
        ])?;
    }
    Ok(())
}
