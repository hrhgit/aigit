//! History verification and upgrade rebuild helpers split from `reconcile.rs`.

use super::history::{ReconcileMode, apply_reconcile};
use super::reconcile::{TRUNK_MAIN, TRUNK_STEP};
use super::trunk_step::TrunkState;
use super::{MAIN, meta_get, meta_set, rows};
use crate::error::{Result, err};
use crate::git::Git;
use crate::message::{CommitKind, CommitTrailers};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashSet};

type TrunkCheckRow = (String, String, Option<String>, bool, Option<String>);

/// Unified rebuild helper for format 1 -> 2 upgrade (`store/upgrade/`):
/// populates `trunk_landings`, projects `landings`/`reverted` preserving
/// existing timestamps, and writes `trunk_main`/`trunk_step` without events.
pub(super) fn rebuild_trunk_in_tx(git: &Git, db: &Connection, main: &str) -> Result<()> {
    let batches = git.step_batches(None, main)?;
    let outcome = apply_reconcile(
        db,
        &batches,
        ReconcileMode::FullRebuild {
            before_from_legacy: false,
            emit_events: false,
            preserve_created: true,
        },
        None,
        main,
    )?;
    meta_set(db, TRUNK_MAIN, main)?;
    meta_set(db, TRUNK_STEP, &outcome.final_step.to_string())?;
    Ok(())
}

/// Summary returned when `landings`, `reverted`, and `meta.last_main` agree
/// with `refs/aigit/main`.
pub(super) struct MainCheck {
    pub(super) main: String,
    pub(super) commits: usize,
    pub(super) landings: usize,
    pub(super) reverted: usize,
}

/// Verify a format-1 database against format-1's first-parent history rule
/// before upgrading it to format 2 (fixes K-16: valid format-1 repos with
/// side-branch landings are not blocked by format-2's reachable-history rule).
pub(super) fn verify_format1_main_history(git: &Git, db: &Connection) -> Result<MainCheck> {
    let main = check_last_main_ref(git, db)?;
    let versions: HashSet<(String, String)> =
        rows(db, "SELECT commit_sha, change_id FROM versions", [])?
            .into_iter()
            .collect();
    let commits = git.log_first_parent(None, &main)?;
    let mut exp_l: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut exp_r: BTreeMap<String, String> = BTreeMap::new();
    for c in &commits {
        match CommitTrailers::parse(&c.message).into_kind() {
            CommitKind::Landing { change, version }
                if versions.contains(&(version.clone(), change.clone())) =>
            {
                exp_l.insert(c.id.clone(), (change, version));
            }
            CommitKind::Revert { reverts } | CommitKind::Rollback { reverts, .. } => {
                for target in reverts {
                    if exp_l.contains_key(&target) && !exp_r.contains_key(&target) {
                        exp_r.insert(target, c.id.clone());
                    }
                }
            }
            _ => {}
        }
    }
    check_legacy_tables(db, &exp_l, &exp_r)?;
    Ok(MainCheck {
        main,
        commits: commits.len(),
        landings: exp_l.len(),
        reverted: exp_r.len(),
    })
}

/// Verify that `meta.last_main`, `trunk_landings`, `landings`, and `reverted`
/// match `refs/aigit/main`'s reachable trunk history under `trunk_step::eval_batch`.
#[allow(dead_code)]
pub(super) fn verify_main_history(git: &Git, db: &Connection) -> Result<MainCheck> {
    let main = check_last_main_ref(git, db)?;
    let versions: HashSet<(String, String)> =
        rows(db, "SELECT commit_sha, change_id FROM versions", [])?
            .into_iter()
            .collect();
    let batches = git.step_batches(None, &main)?;
    let expected = TrunkState::replay_all(&batches, versions)?;
    let (exp_l, exp_r) = expected.projected_tables();
    check_legacy_tables(db, &exp_l, &exp_r)?;
    check_trunk_table(db, &expected)?;
    Ok(MainCheck {
        main,
        commits: batches.len(),
        landings: exp_l.len(),
        reverted: exp_r.len(),
    })
}

fn check_last_main_ref(git: &Git, db: &Connection) -> Result<String> {
    let Some(main) = git.ref_commit(MAIN)? else {
        return err("reconcile", format!("主干引用 {MAIN} 不存在，无法核对主干"));
    };
    let last_main = meta_get(db, "last_main")?;
    if last_main.as_deref() != Some(main.as_str()) {
        let recorded = last_main.as_deref().unwrap_or("无");
        return err(
            "reconcile",
            format!(
                "核对主干未通过：库里记的 last_main（{recorded}）和当前主干 {MAIN}（{main}）不一致"
            ),
        );
    }
    Ok(main)
}

fn check_legacy_tables(
    db: &Connection,
    exp_l: &BTreeMap<String, (String, String)>,
    exp_r: &BTreeMap<String, String>,
) -> Result<()> {
    let db_l: BTreeMap<String, (String, String)> = rows::<(String, String, String)>(
        db,
        "SELECT main_commit, change_id, version FROM landings",
        [],
    )?
    .into_iter()
    .map(|(m, c, v)| (m, (c, v)))
    .collect();
    let db_r: BTreeMap<String, String> =
        rows::<(String, String)>(db, "SELECT landing, main_commit FROM reverted", [])?
            .into_iter()
            .collect();
    if let Some(msg) = diff_main_tables(exp_l, &db_l, exp_r, &db_r) {
        return err("reconcile", msg);
    }
    Ok(())
}

fn check_trunk_table(db: &Connection, expected: &TrunkState) -> Result<()> {
    type Raw = (String, String, String, Option<String>, i64, Option<String>);
    let actual: BTreeMap<String, TrunkCheckRow> = rows::<Raw>(
        db,
        "SELECT main_commit, change_id, version, reverted_by, spell_live, spell_reverted_by
         FROM trunk_landings",
        [],
    )?
    .into_iter()
    .map(|(mc, ch, v, rb, sl, srb)| (mc, (ch, v, rb, sl != 0, srb)))
    .collect();
    let exp: BTreeMap<String, TrunkCheckRow> = expected
        .rows
        .iter()
        .map(|(mc, r)| {
            (
                mc.clone(),
                (
                    r.change_id.clone(),
                    r.version.clone(),
                    r.reverted_by.clone(),
                    r.spell_live,
                    r.spell_reverted_by.clone(),
                ),
            )
        })
        .collect();
    if actual != exp {
        return err(
            "reconcile",
            format!(
                "核对主干未通过：trunk_landings 应有 {} 条，库里有 {} 条",
                exp.len(),
                actual.len()
            ),
        );
    }
    Ok(())
}

fn diff_main_tables(
    exp_l: &BTreeMap<String, (String, String)>,
    db_l: &BTreeMap<String, (String, String)>,
    exp_r: &BTreeMap<String, String>,
    db_r: &BTreeMap<String, String>,
) -> Option<String> {
    let mut parts = Vec::new();
    for (name, exp_keys, db_keys, mismatch) in [
        (
            "landings",
            exp_l
                .keys()
                .filter(|k| !db_l.contains_key(*k))
                .collect::<Vec<_>>(),
            db_l.keys()
                .filter(|k| !exp_l.contains_key(*k))
                .collect::<Vec<_>>(),
            exp_l
                .iter()
                .filter(|(k, v)| db_l.get(*k).is_some_and(|dv| dv != *v))
                .map(|(k, _)| k)
                .collect::<Vec<_>>(),
        ),
        (
            "reverted",
            exp_r
                .keys()
                .filter(|k| !db_r.contains_key(*k))
                .collect::<Vec<_>>(),
            db_r.keys()
                .filter(|k| !exp_r.contains_key(*k))
                .collect::<Vec<_>>(),
            exp_r
                .iter()
                .filter(|(k, v)| db_r.get(*k).is_some_and(|dv| dv != *v))
                .map(|(k, _)| k)
                .collect::<Vec<_>>(),
        ),
    ] {
        if !exp_keys.is_empty() {
            parts.push(format!(
                "{name} 缺少 {} 条（如 {}）",
                exp_keys.len(),
                exp_keys[0]
            ));
        }
        if !db_keys.is_empty() {
            parts.push(format!(
                "{name} 多出 {} 条（如 {}）",
                db_keys.len(),
                db_keys[0]
            ));
        }
        if !mismatch.is_empty() {
            parts.push(format!(
                "{name} 记录与主干提交不符 {} 条（如 {}）",
                mismatch.len(),
                mismatch[0]
            ));
        }
    }
    (!parts.is_empty()).then(|| format!("核对主干未通过：{}", parts.join("；")))
}
