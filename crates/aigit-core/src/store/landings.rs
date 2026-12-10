//! Single source of truth for trunk landing and revert queries, plus the
//! transitional projection to legacy `landings` and `reverted` tables.
//!
//! Every kernel subsystem (`queue`, `merges`, `publish`, `names`, `store`)
//! asks landing/revert questions exclusively through this module (`trunk_landings`).
use super::db::{column, event, one, row, rows};
use super::now;
use super::trunk_step::BatchPlan;
use crate::error::Result;
use crate::names::{Who, opt_who};

type OptWhoRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::HashMap;

/// Commit-level row from `trunk_landings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommitLanding {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub reverted_by: Option<String>,
    pub step_no: i64,
    pub batch_ord: i64,
    pub on_first_parent: bool,
}

/// Active version-level spell from `trunk_landings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveSpell {
    pub main_commit: String,
    pub created: i64,
    pub step_no: i64,
    pub batch_ord: i64,
    pub who: Option<Who>,
}

/// Row returned for `changes[*].landings`.
pub(crate) type ChangeLandingRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Static SQL subqueries for `publish/changes.rs::base_select_sql`, querying
/// `trunk_landings` directly in trunk order (`step_no, batch_ord`) via indexed
/// lookups (`trunk_landings_change`, `trunk_landings_ver`).
macro_rules! change_landing_count_sql {
    () => {
        "(SELECT COUNT(*) FROM trunk_landings tl
          WHERE tl.change_id=c.id AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
            AND EXISTS(SELECT 1 FROM versions lv
                       WHERE lv.commit_sha=tl.version AND lv.change_id=tl.change_id))"
    };
}
macro_rules! latest_version_landed_sql {
    () => {
        "EXISTS(SELECT 1 FROM trunk_landings tl
                WHERE tl.version=v.commit_sha AND tl.change_id=c.id
                  AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL)"
    };
}
macro_rules! last_landing_join_sql {
    () => {
        "LEFT JOIN trunk_landings ll ON ll.main_commit=(
           SELECT tl.main_commit FROM trunk_landings tl
           WHERE tl.change_id=c.id AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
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

/// Current live spell of `(change, version)` purely from `trunk_landings`
/// (does not check `versions`; used by `PriorTrunk` and state-diff).
pub(crate) fn live_version_spell(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<LiveSpell>> {
    type Raw = (
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let sql = "SELECT main_commit, created, step_no, batch_ord,
                      name, email, machine, machine_id, agent
               FROM trunk_landings
               WHERE version=?1 AND change_id=?2
                 AND spell_live=1 AND spell_reverted_by IS NULL
               ORDER BY step_no DESC, batch_ord DESC LIMIT 1";
    Ok(row::<Raw>(db, sql, [version, change])?.map(
        |(main_commit, created, step_no, batch_ord, n, e, m, mid, a)| LiveSpell {
            main_commit,
            created,
            step_no,
            batch_ord,
            who: opt_who((n, e, m, mid, a)),
        },
    ))
}

/// Whether known `(change, version)` currently has a live landing on trunk.
pub(crate) fn known_live_version_spell(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<LiveSpell>> {
    if !has_version(db, change, version)? {
        return Ok(None);
    }
    live_version_spell(db, change, version)
}

/// All unreverted landing commits (`reverted_by IS NULL`) for `(change, version)`
/// with their trunk positions `(main_commit, step_no, on_first_parent)`.
pub(crate) fn version_live_commits(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Vec<(String, i64, bool)>> {
    let sql = "SELECT main_commit, step_no, on_first_parent
               FROM trunk_landings
               WHERE version=?1 AND change_id=?2 AND reverted_by IS NULL
               ORDER BY step_no, batch_ord";
    Ok(rows::<(String, i64, i64)>(db, sql, [version, change])?
        .into_iter()
        .map(|(mc, step, fp)| (mc, step, fp != 0))
        .collect())
}

/// Whether `change` currently has at least one known live landing on trunk.
pub(crate) fn change_has_live_landing(db: &Connection, change: &str) -> Result<bool> {
    let sql = "SELECT 1 FROM trunk_landings tl
               WHERE tl.change_id=?1 AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
                 AND EXISTS(SELECT 1 FROM versions v
                            WHERE v.commit_sha=tl.version AND v.change_id=tl.change_id)
               LIMIT 1";
    Ok(one::<i64>(db, sql, [change])?.is_some())
}

/// `(main_commit, version, tree, base, step_no)` for `merges/base.rs::effective_base`.
pub(crate) type LiveLandedVersionRow = (String, String, String, String, i64);

/// Latest known live landed version of `change` with `versions.seq <= ceiling`.
pub(crate) fn latest_live_landed_version(
    db: &Connection,
    change: &str,
    ceiling: i64,
) -> Result<Option<LiveLandedVersionRow>> {
    let sql = "SELECT tl.main_commit, tl.version, lv.tree, lv.base, tl.step_no
               FROM trunk_landings tl
               JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
               WHERE tl.change_id=?1 AND lv.seq<=?2
                 AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
               ORDER BY lv.seq DESC, tl.step_no DESC, tl.batch_ord DESC LIMIT 1";
    row(db, sql, params![change, ceiling])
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
               WHERE tl.change_id=?1 AND lv.seq<?2
                 AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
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
               WHERE tl.change_id=?1 AND tl.spell_live=1 AND tl.spell_reverted_by IS NULL
                 AND v.seq>?2
               ORDER BY v.seq DESC LIMIT 1";
    row(db, sql, params![change, seq])
}

/// All known spell landings (live and reverted) of `change`, in trunk order.
pub(crate) fn change_landings_list(db: &Connection, change: &str) -> Result<Vec<ChangeLandingRow>> {
    let sql = "SELECT tl.version, tl.main_commit, tl.spell_reverted_by,
                      tl.name, tl.email, tl.machine, tl.machine_id, tl.agent, v.head
               FROM trunk_landings tl
               JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
               WHERE tl.change_id=?1 AND tl.spell_live=1
               ORDER BY tl.step_no, tl.batch_ord";
    rows(db, sql, [change])
}

// ---------------------------------------------------------------------------
// Transitional projection to legacy format-2 tables (`landings`, `reverted`).
// Deletion condition: remove once data directory format bumps to 3 (or legacy
// format-2 readers prior to `trunk_landings` are no longer supported).
// ---------------------------------------------------------------------------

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
         WHERE tl.spell_live=1
         ORDER BY tl.step_no, tl.batch_ord",
        [],
    )?;
    let rev_rows = rows::<(String, String)>(
        db,
        "SELECT tl.main_commit, tl.spell_reverted_by
         FROM trunk_landings tl
         JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
         WHERE tl.spell_live=1 AND tl.spell_reverted_by IS NOT NULL
         ORDER BY tl.spell_reverted_step, tl.step_no, tl.batch_ord",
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
         WHERE landing IN (SELECT main_commit FROM trunk_landings WHERE spell_reverted_step>?1)",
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
        if !ins.spell_live || !has_version(db, &ins.change_id, &ins.version)? {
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
    }
    for sr in &plan.prior_spell_reverts {
        let in_landings = one::<i64>(
            db,
            "SELECT 1 FROM landings WHERE main_commit=?1",
            [&sr.spell_commit],
        )?
        .is_some();
        if in_landings {
            db.prepare_cached(
                "INSERT OR IGNORE INTO reverted(landing, main_commit, created)
                 VALUES(?1, ?2, ?3)",
            )?
            .execute(params![sr.spell_commit, sr.reverted_by, ts])?;
        }
    }
    Ok(())
}

/// Called inside `publish`'s write transaction when a new `(change, version)`
/// is inserted: project any pre-existing `trunk_landings` spells for that
/// version into legacy `landings`/`reverted` (keeping `landings` ordered by
/// trunk position even on out-of-order publish) and emit `landed` iff the
/// version transitioned from not-live to live.
pub(crate) fn promote_on_publish(db: &Connection, change: &str, version: &str) -> Result<()> {
    type SpellRow = (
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
    let spells = rows::<SpellRow>(
        db,
        "SELECT main_commit, step_no, batch_ord, spell_reverted_by, created,
                name, email, machine, machine_id, agent
         FROM trunk_landings
         WHERE version=?1 AND change_id=?2 AND spell_live=1
         ORDER BY step_no, batch_ord",
        [version, change],
    )?;
    if spells.is_empty() {
        return Ok(());
    }
    let (min_step, min_ord) = (spells[0].1, spells[0].2);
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
        // Out-of-order publish: re-insert this change's `landings` rows in
        // trunk `(step_no, batch_ord)` order so legacy rowid matches rebuild.
        db.prepare_cached("DELETE FROM landings WHERE change_id=?1")?
            .execute([change])?;
        db.prepare_cached(
            "INSERT INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             SELECT tl.main_commit, tl.change_id, tl.version, tl.created,
                    tl.name, tl.email, tl.machine, tl.machine_id, tl.agent
             FROM trunk_landings tl
             JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
             WHERE tl.change_id=?1 AND tl.spell_live=1
             ORDER BY tl.step_no, tl.batch_ord",
        )?
        .execute([change])?;
    } else {
        let mut ins = db.prepare_cached(
            "INSERT OR IGNORE INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for (mc, _, _, _, created, n, e, m, mid, a) in &spells {
            ins.execute(params![mc, change, version, created, n, e, m, mid, a])?;
        }
    }
    let mut rev_stmt = db.prepare_cached(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
    )?;
    for (mc, _, _, rev_by, ..) in &spells {
        if let Some(rev) = rev_by {
            rev_stmt.execute(params![mc, rev, ts])?;
        }
    }
    // State-diff rule: version was not live before `publish`; emit `landed`
    // iff it is NOW live (nothing emitted if already reverted on trunk).
    if let Some(live) = live_version_spell(db, change, version)? {
        let mut data = json!({
            "entry": serde_json::Value::Null,
            "version": version,
            "main": live.main_commit,
        });
        if let Some(who) = live.who {
            data["who"] = who.to_json();
        }
        event(db, "landed", Some(change), data)?;
    }
    Ok(())
}
