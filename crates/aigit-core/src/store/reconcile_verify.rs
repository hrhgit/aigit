//! Format-1 upgrade verification and rebuild helpers split from `reconcile.rs`.
use super::history::{ReconcileMode, apply_reconcile};
use super::reconcile::{TRUNK_MAIN, TRUNK_STEP, write_trunk_guard};
use super::{MAIN, meta_get, meta_set, rows};
use crate::error::{Result, err};
use crate::git::Git;
use crate::message::{CommitKind, CommitTrailers};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashSet};

/// Unified rebuild helper for format 1 -> 2 upgrade (`store/upgrade/`):
/// invokes the single `FullRebuild` path (preserving existing timestamps and
/// emitting state-diff events for newly discovered side-branch landings, R-18)
/// and records `trunk_main`, `trunk_step`, and `trunk_guard`.
pub(super) fn rebuild_trunk_in_tx(git: &Git, db: &Connection, main: &str) -> Result<()> {
    let batches = git.step_batches(None, main)?;
    let outcome = apply_reconcile(
        db,
        &batches,
        ReconcileMode::FullRebuild {
            preserve_created: true,
        },
        None,
        main,
    )?;
    meta_set(db, TRUNK_MAIN, main)?;
    meta_set(db, TRUNK_STEP, &outcome.final_step.to_string())?;
    write_trunk_guard(db, main, outcome.final_step)?;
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
/// before upgrading it to format 2 (K-16).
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
            CommitKind::Revert { reverts, .. } | CommitKind::Rollback { reverts, .. } => {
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
