//! Reachable trunk history state machine (`formal/AigitFormal/Multi/History.lean`):
//! single-commit step handling, `trunk_landings` cache promotion on `publish`,
//! commit-level landing lookup, and undo/replay context for side-branch merges.
use super::db::{column, event, live_landing, one, row, rows};
use super::history_batch::apply_multi_commit_batch;
use super::{failpoint, now};
use crate::error::Result;
use crate::git::{StepBatch, StepCommit};
use crate::message::{CommitKind, CommitTrailers};
use crate::names::{Who, from_commit, opt_who};
use crate::queue::{self, LandMatch};
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Commit-level record of one recognized landing commit on main (used by
/// `enqueue_revert` and `make_revert`, independent of version-level liveness).
pub(crate) struct CommitLanding {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub reverted_by: Option<String>,
}

/// Snapshot of pre-existing SQLite landing/revert state used to avoid duplicate
/// events during full replays (rewritten main) or side-branch merge replays.
#[derive(Default)]
pub(crate) struct ReplayContext {
    prev_live_versions: HashSet<(String, String)>,
    prev_landings_commits: HashSet<String>,
    prev_reverted_targets: HashSet<String>,
    prev_reverted_commits: HashSet<String>,
    undone_set: HashSet<String>,
    has_active_land: bool,
}

impl ReplayContext {
    pub(crate) fn capture(
        db: &Connection,
        full_replay: bool,
        undone_commits: &[String],
    ) -> Result<Self> {
        let has_active_land = one::<i64>(
            db,
            "SELECT 1 FROM queue WHERE kind='land' AND outcome IS NULL LIMIT 1",
            [],
        )?
        .is_some();
        if !full_replay && undone_commits.is_empty() {
            return Ok(Self {
                has_active_land,
                ..Self::default()
            });
        }
        let live_sql = concat!(
            "SELECT l.change_id, l.version FROM landings l WHERE ",
            live_landing!()
        );
        let prev_live_versions: HashSet<(String, String)> =
            rows(db, live_sql, [])?.into_iter().collect();
        let prev_landings_commits: HashSet<String> =
            column(db, "SELECT main_commit FROM landings", [])?
                .into_iter()
                .collect();
        let rev_pairs: Vec<(String, String)> =
            rows(db, "SELECT landing, main_commit FROM reverted", [])?;
        let mut prev_reverted_targets = HashSet::with_capacity(rev_pairs.len());
        let mut prev_reverted_commits = HashSet::with_capacity(rev_pairs.len());
        for (target, rev_commit) in rev_pairs {
            prev_reverted_targets.insert(target);
            prev_reverted_commits.insert(rev_commit);
        }
        let undone_set: HashSet<String> = undone_commits.iter().cloned().collect();
        Ok(Self {
            prev_live_versions,
            prev_landings_commits,
            prev_reverted_targets,
            prev_reverted_commits,
            undone_set,
            has_active_land,
        })
    }

    pub(super) fn suppress_landed(&self, change: &str, version: &str, commit: &str) -> bool {
        self.prev_landings_commits.contains(commit)
            || self
                .prev_live_versions
                .contains(&(change.to_string(), version.to_string()))
    }

    pub(super) fn suppress_reverted(&self, live_landing: &str, rev_commit: &str) -> bool {
        self.prev_reverted_targets.contains(live_landing)
            || self.prev_reverted_commits.contains(rev_commit)
    }

    pub(super) fn is_new_commit(&self, commit: &str) -> bool {
        !self.undone_set.contains(commit)
    }
}

/// Undo all trunk landing/revert rows created by `commits` (`fork..last_main`)
/// before replaying the new first-parent steps `fork..main`.
pub(crate) fn undo_commits(db: &Connection, commits: &[String]) -> Result<()> {
    for sha in commits {
        db.prepare_cached("DELETE FROM reverted WHERE main_commit=?1 OR landing=?1")?
            .execute([sha])?;
        db.prepare_cached("DELETE FROM landings WHERE main_commit=?1")?
            .execute([sha])?;
        db.prepare_cached("DELETE FROM trunk_landings WHERE main_commit=?1")?
            .execute([sha])?;
        db.prepare_cached("UPDATE trunk_landings SET reverted_by=NULL WHERE reverted_by=?1")?
            .execute([sha])?;
        db.prepare_cached(
            "UPDATE trunk_landings SET pending_reverted_by=NULL WHERE pending_reverted_by=?1",
        )?
        .execute([sha])?;
    }
    Ok(())
}

/// Look up a recognized landing commit on main by SHA (commit-level: checks
/// whether this exact commit was directly named in an `Aigit-Revert` trailer).
pub(crate) fn lookup_commit_landing(
    db: &Connection,
    commit: &str,
) -> Result<Option<CommitLanding>> {
    let sql = "SELECT tl.main_commit, tl.change_id, tl.version, tl.reverted_by
               FROM trunk_landings tl
               WHERE tl.main_commit=?1
                 AND (EXISTS(SELECT 1 FROM versions v WHERE v.commit_sha=tl.version AND v.change_id=tl.change_id)
                      OR EXISTS(SELECT 1 FROM landings l WHERE l.main_commit=tl.main_commit))";
    if let Some((main_commit, change_id, version, reverted_by)) =
        row::<(String, String, String, Option<String>)>(db, sql, [commit])?
    {
        return Ok(Some(CommitLanding {
            main_commit,
            change_id,
            version,
            reverted_by,
        }));
    }
    let fb_sql = "SELECT l.main_commit, l.change_id, l.version, r.main_commit
                  FROM landings l LEFT JOIN reverted r ON r.landing=l.main_commit
                  WHERE l.main_commit=?1";
    Ok(
        row::<(String, String, String, Option<String>)>(db, fb_sql, [commit])?.map(
            |(main_commit, change_id, version, reverted_by)| CommitLanding {
                main_commit,
                change_id,
                version,
                reverted_by,
            },
        ),
    )
}

/// Promote any pending version-level landing spells for `(change, version)` from
/// `trunk_landings` into `landings` (and `reverted` if already reverted) when
/// `publish` records the version. Uses partial index `trunk_landings_pending`.
pub(crate) fn promote_pending_on_publish(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<()> {
    type PendingRow = (
        String,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let pending: Vec<PendingRow> = rows(
        db,
        "SELECT main_commit, pending_reverted_by, created,
                name, email, machine, machine_id, agent
         FROM trunk_landings
         WHERE pending=1 AND version=?1 AND change_id=?2
         ORDER BY rowid",
        [version, change],
    )?;
    if pending.is_empty() {
        return Ok(());
    }
    let ts = now();
    for (mc, rev_by, created, name, email, machine, machine_id, agent) in pending {
        let who = opt_who((name, email, machine, machine_id, agent));
        let who_json = who.as_ref().map(Who::to_json);
        let added = db
            .prepare_cached(
                "INSERT OR IGNORE INTO landings(
                   main_commit, change_id, version, created, name, email, machine, machine_id, agent)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![
                mc,
                change,
                version,
                created,
                who.as_ref().map(|w| w.name.as_str()),
                who.as_ref().map(|w| w.email.as_str()),
                who.as_ref().and_then(|w| w.machine.as_deref()),
                who.as_ref().and_then(|w| w.machine_id.as_deref()),
                who.as_ref().and_then(|w| w.agent.as_deref()),
            ])?;
        if added > 0 {
            event(
                db,
                "landed",
                Some(change),
                json!({"entry": null, "version": version, "main": mc, "who": who_json}),
            )?;
        }
        if let Some(rev_commit) = rev_by {
            let rev_added = db
                .prepare_cached(
                    "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
                )?
                .execute(params![mc, rev_commit, ts])?;
            if rev_added > 0 {
                let target = one::<String>(
                    db,
                    "SELECT main_commit FROM trunk_landings
                     WHERE reverted_by=?1 AND change_id=?2 AND version=?3
                     ORDER BY rowid LIMIT 1",
                    [rev_commit.as_str(), change, version],
                )?
                .unwrap_or_else(|| mc.clone());
                let rev_who = crate::names::landing_who(db, &target)?
                    .or(who)
                    .map(|w| w.to_json());
                event(
                    db,
                    "reverted",
                    Some(change),
                    json!({
                        "entry": null, "landing": target, "version": version,
                        "main": rev_commit, "reopened": false, "who": rev_who,
                    }),
                )?;
            }
        }
    }
    db.prepare_cached(
        "UPDATE trunk_landings SET pending=0, pending_reverted_by=NULL
         WHERE pending=1 AND version=?1 AND change_id=?2",
    )?
    .execute([version, change])?;
    Ok(())
}

/// Apply all `batches` (oldest first) inside the reconcile write transaction.
/// Returns the count of newly brought-in external (non-aigit) commits.
pub(crate) fn apply_batches(
    db: &Connection,
    batches: &[StepBatch],
    ctx: &ReplayContext,
) -> Result<usize> {
    let last_rev_batch = if ctx.has_active_land && batches.len() > 1 {
        compute_last_revert_batches(db, batches)?
    } else {
        HashMap::new()
    };
    let mut external = 0usize;
    for (idx, batch) in batches.iter().enumerate() {
        let survives = |ch: &str, ver: &str| {
            last_rev_batch
                .get(&(ch.to_string(), ver.to_string()))
                .is_none_or(|&j| j <= idx)
        };
        if batch.commits.len() == 1 {
            external += apply_single_commit(db, &batch.commits[0], ctx, &survives)?;
        } else if !batch.commits.is_empty() {
            external += apply_multi_commit_batch(db, batch, ctx, &survives)?;
        }
        if batches.len() > 1 && idx == 0 {
            failpoint("reconcile_mid_batch");
        }
    }
    Ok(external)
}

/// For each `(change, version)`, find the latest batch index `j` that contains a
/// revert targeting a landing commit from an earlier batch (`∉ batches[j]`).
fn compute_last_revert_batches(
    db: &Connection,
    batches: &[StepBatch],
) -> Result<HashMap<(String, String), usize>> {
    let mut seen_lands: HashMap<String, (String, String)> = HashMap::new();
    let mut last_rev: HashMap<(String, String), usize> = HashMap::new();
    for (j, batch) in batches.iter().enumerate() {
        let mut batch_ids: HashSet<&str> = HashSet::with_capacity(batch.commits.len());
        let mut parsed = Vec::with_capacity(batch.commits.len());
        for c in &batch.commits {
            batch_ids.insert(c.id.as_str());
            let kind = CommitTrailers::parse(&c.message).into_kind();
            if let CommitKind::Landing { change, version } = &kind {
                seen_lands.insert(c.id.clone(), (change.clone(), version.clone()));
            }
            parsed.push(kind);
        }
        for kind in parsed {
            let reverts = match kind {
                CommitKind::Revert { reverts } | CommitKind::Rollback { reverts, .. } => reverts,
                _ => continue,
            };
            for target in reverts {
                if batch_ids.contains(target.as_str()) {
                    continue;
                }
                let ver_key = match seen_lands.get(&target) {
                    Some(pair) => Some(pair.clone()),
                    None => row::<(String, String)>(
                        db,
                        "SELECT change_id, version FROM trunk_landings WHERE main_commit=?1",
                        [&target],
                    )?,
                };
                if let Some(pair) = ver_key {
                    last_rev.insert(pair, j);
                }
            }
        }
    }
    Ok(last_rev)
}

pub(super) fn has_version(db: &Connection, change: &str, version: &str) -> Result<bool> {
    Ok(one::<i64>(
        db,
        "SELECT 1 FROM versions WHERE commit_sha=?1 AND change_id=?2",
        [version, change],
    )?
    .is_some())
}

pub(super) fn insert_trunk_landing(
    db: &Connection,
    commit: &str,
    change: &str,
    version: &str,
    who: &Who,
) -> Result<()> {
    db.prepare_cached(
        "INSERT OR IGNORE INTO trunk_landings(
           main_commit, change_id, version, reverted_by, pending, pending_reverted_by,
           created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, NULL, 0, NULL, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        commit,
        change,
        version,
        now(),
        who.name,
        who.email,
        who.machine,
        who.machine_id,
        who.agent,
    ])?;
    Ok(())
}

pub(super) fn live_version_landing(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<String>> {
    let sql = concat!(
        "SELECT l.main_commit FROM landings l
         WHERE l.change_id=?1 AND l.version=?2 AND ",
        live_landing!(),
        " ORDER BY l.rowid DESC LIMIT 1"
    );
    one(db, sql, [change, version])
}

pub(super) fn live_pending_landing(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<String>> {
    one(
        db,
        "SELECT main_commit FROM trunk_landings
         WHERE pending=1 AND pending_reverted_by IS NULL AND change_id=?1 AND version=?2
         ORDER BY rowid DESC LIMIT 1",
        [change, version],
    )
}

/// Record a version-level transition to LIVE (known version) at `commit`.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_known_live_landing(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    change: &str,
    version: &str,
    who: &Who,
    ctx: &ReplayContext,
    survives: bool,
) -> Result<()> {
    let added = db
        .prepare_cached(
            "INSERT OR IGNORE INTO landings(
               main_commit, change_id, version, created, name, email, machine, machine_id, agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            commit,
            change,
            version,
            now(),
            who.name,
            who.email,
            who.machine,
            who.machine_id,
            who.agent,
        ])?;
    if added == 0 {
        return Ok(());
    }
    let entry = if survives {
        queue::settle_landed(db, commit, prev_main, LandMatch::Land { change, version })?
    } else {
        None
    };
    if !ctx.suppress_landed(change, version, commit) {
        let data =
            json!({"entry": entry, "version": version, "main": commit, "who": who.to_json()});
        event(db, "landed", Some(change), data)?;
    }
    Ok(())
}

/// Record a version-level transition from LIVE (`live_landing`) to REVERTED by
/// `rev_commit` (which named `target_landing` in `Aigit-Revert`).
#[allow(clippy::too_many_arguments)]
pub(super) fn record_known_version_revert(
    db: &Connection,
    live_landing: &str,
    target_landing: &str,
    rev_commit: &str,
    change: &str,
    version: &str,
    entry: Option<i64>,
    allow_reopen: bool,
    ctx: &ReplayContext,
) -> Result<()> {
    let added = db
        .prepare_cached(
            "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
        )?
        .execute(params![live_landing, rev_commit, now()])?;
    if added == 0 || ctx.suppress_reverted(live_landing, rev_commit) {
        return Ok(());
    }
    let reopened = if allow_reopen {
        db.execute(
            "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
             WHERE id=?1 AND state='closed' AND close_reason='landed'",
            [change],
        )? > 0
    } else {
        false
    };
    let who = match crate::names::landing_who(db, target_landing)? {
        Some(w) => Some(w),
        None => match crate::names::landing_who(db, live_landing)? {
            Some(w) => Some(w),
            None => crate::names::change_who(db, change)?,
        },
    };
    let data = json!({
        "entry": entry, "landing": target_landing, "version": version, "main": rev_commit,
        "reopened": reopened, "who": who.map(|w| w.to_json()),
    });
    event(db, "reverted", Some(change), data)?;
    Ok(())
}

/// Fast path for a single-commit first-parent step (non-merge commit).
fn apply_single_commit(
    db: &Connection,
    c: &StepCommit,
    ctx: &ReplayContext,
    survives: &dyn Fn(&str, &str) -> bool,
) -> Result<usize> {
    let prev_main = c.parents.first().map(String::as_str);
    let is_ext = match CommitTrailers::parse(&c.message).into_kind() {
        CommitKind::Outside => true,
        CommitKind::Landing { change, version } => {
            let who = from_commit(&c.author, &c.message);
            insert_trunk_landing(db, &c.id, &change, &version, &who)?;
            if has_version(db, &change, &version)? {
                if live_version_landing(db, &change, &version)?.is_none() {
                    record_known_live_landing(
                        db,
                        &c.id,
                        prev_main,
                        &change,
                        &version,
                        &who,
                        ctx,
                        survives(&change, &version),
                    )?;
                }
                false
            } else {
                if live_pending_landing(db, &change, &version)?.is_none() {
                    db.prepare_cached("UPDATE trunk_landings SET pending=1 WHERE main_commit=?1")?
                        .execute([&c.id])?;
                }
                true
            }
        }
        CommitKind::Rollback {
            target,
            upto,
            reverts,
        } => {
            let rb_entry = match (target.as_deref(), upto.as_deref()) {
                (Some(target), Some(upto)) => queue::settle_landed(
                    db,
                    &c.id,
                    prev_main,
                    LandMatch::Rollback { target, upto },
                )?,
                _ => None,
            };
            for landing in &reverts {
                let _ =
                    apply_single_revert_target(db, &c.id, prev_main, landing, rb_entry, true, ctx)?;
            }
            false
        }
        CommitKind::Revert { reverts } => {
            let mut any = false;
            for landing in &reverts {
                any |= apply_single_revert_target(db, &c.id, prev_main, landing, None, false, ctx)?;
            }
            !any
        }
    };
    Ok(usize::from(is_ext && ctx.is_new_commit(&c.id)))
}

#[allow(clippy::too_many_arguments)]
fn apply_single_revert_target(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    target: &str,
    rb_entry: Option<i64>,
    is_rollback: bool,
    ctx: &ReplayContext,
) -> Result<bool> {
    let found = row::<(String, String, Option<String>)>(
        db,
        "SELECT change_id, version, reverted_by FROM trunk_landings WHERE main_commit=?1",
        [target],
    )?;
    let Some((change, version, prev_rev_by)) = found else {
        return Ok(false);
    };
    if prev_rev_by.is_some() {
        return Ok(false);
    }
    db.prepare_cached(
        "UPDATE trunk_landings SET reverted_by=?2 WHERE main_commit=?1 AND reverted_by IS NULL",
    )?
    .execute([target, commit])?;
    let entry = if is_rollback {
        rb_entry
    } else {
        queue::settle_landed(db, commit, prev_main, LandMatch::Revert { landing: target })?
    };
    if has_version(db, &change, &version)? {
        if let Some(live_l) = live_version_landing(db, &change, &version)? {
            record_known_version_revert(
                db, &live_l, target, commit, &change, &version, entry, true, ctx,
            )?;
        }
        Ok(true)
    } else {
        if let Some(live_p) = live_pending_landing(db, &change, &version)? {
            db.prepare_cached(
                "UPDATE trunk_landings SET pending_reverted_by=?2 WHERE main_commit=?1",
            )?
            .execute([live_p.as_str(), commit])?;
        }
        Ok(false)
    }
}
