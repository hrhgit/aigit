//! Transitional format 1 -> format 2 kernel database upgrade.
//!
//! Deletion condition: delete this directory (together with `crates/aigit/src/upgrade/`,
//! `crates/aigit/tests/upgrade/`, `crates/aigit/tests/fixtures/format1/`, and
//! `aigit_core::upgrade`) once `/srv/aigit` has switched to format 2 and one
//! stable release has been cut afterward.
mod inspect;

use super::db::{mark_stale, meta_set};
use super::reconcile::{MainCheck, rebuild_trunk_in_tx, verify_format1_main_history};
use super::schema::{FORMAT, SCHEMA, connect, schema_mark};
use crate::error::{Result, err};
use crate::git::Git;
use inspect::{
    DROPPED_F1_TABLES, F2_TABLES, QueueEntry, UpgradePlan, inspect_plan, open_readonly,
    table_columns, table_counts, user_tables,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn ensure_column(tx: &Connection, table: &str, col: &str, decl: &str) -> Result<()> {
    if !table_columns(tx, table)?.iter().any(|c| c == col) {
        tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])?;
    }
    Ok(())
}

fn merge_origins_into_changes(tx: &Connection, has_origins: bool) -> Result<usize> {
    for (col, decl) in [
        ("time", "INTEGER"),
        ("machine", "TEXT"),
        ("path", "TEXT"),
        ("dir_id", "TEXT"),
        ("git_dir", "TEXT"),
        ("attached", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        ensure_column(tx, "changes", col, decl)?;
    }
    if !has_origins {
        return Ok(0);
    }
    let o_cols: BTreeSet<String> = table_columns(tx, "origins")?.into_iter().collect();
    let col_or_json = |col: &str, key: &str| -> String {
        let fb = if o_cols.contains("dir") {
            format!(
                "CASE WHEN json_valid(o.dir) AND json_type(o.dir,'$.{key}')='text' THEN json_extract(o.dir,'$.{key}') END"
            )
        } else {
            "NULL".to_string()
        };
        if o_cols.contains(col) {
            format!("COALESCE(o.{col}, {fb})")
        } else {
            fb
        }
    };
    let time_expr = if o_cols.contains("time") {
        "o.time"
    } else {
        "NULL"
    };
    let att_expr = if o_cols.contains("attached") {
        "CASE WHEN changes.state='open' THEN COALESCE(o.attached, 0) ELSE 0 END"
    } else {
        "CASE WHEN changes.state='open' THEN 1 ELSE 0 END"
    };
    let sql = format!(
        "UPDATE changes
         SET time={time_expr}, machine={}, path={}, dir_id={}, git_dir={}, attached={att_expr}
         FROM origins o WHERE o.change_id = changes.id",
        col_or_json("machine", "machine"),
        col_or_json("path", "path"),
        col_or_json("dir_id", "id"),
        col_or_json("git_dir", "git_dir"),
    );
    let merged = tx.execute(&sql, [])?;
    tx.execute_batch("DROP INDEX IF EXISTS origins_attached; DROP TABLE IF EXISTS origins;")?;
    Ok(merged)
}

fn rebuild_queue(tx: &Connection, entries: &[QueueEntry], old_seq: i64) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE queue_v2(
           id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL DEFAULT 'land',
           change_id TEXT NOT NULL, version TEXT NOT NULL, reverts TEXT, target TEXT, upto TEXT,
           who TEXT, intent TEXT, message TEXT NOT NULL DEFAULT '', files INTEGER NOT NULL DEFAULT 0,
           enqueued INTEGER NOT NULL, candidate TEXT, main_at TEXT, attempts INTEGER NOT NULL DEFAULT 0,
           outcome TEXT, reason TEXT NOT NULL DEFAULT '', detail TEXT NOT NULL DEFAULT 'null', ended INTEGER);",
    )?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO queue_v2(id, kind, change_id, version, reverts, target, upto, who,
               message, files, enqueued, candidate, main_at, attempts, outcome, reason, detail, ended)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
        )?;
        for r in entries {
            let p = params![
                r.id,
                r.kind,
                r.change_id,
                r.version,
                r.reverts,
                r.target,
                r.upto,
                r.who,
                r.message,
                r.files,
                r.enqueued,
                r.candidate,
                r.main_at,
                r.attempts,
                r.outcome,
                r.reason,
                r.detail,
                r.ended,
            ];
            stmt.execute(p)?;
        }
    }
    tx.execute_batch("DROP TABLE IF EXISTS queue; ALTER TABLE queue_v2 RENAME TO queue;")?;
    if old_seq > 0 {
        tx.execute(
            "INSERT INTO sqlite_sequence(name, seq) SELECT 'queue', ?1 WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='queue')",
            [old_seq],
        )?;
        tx.execute(
            "UPDATE sqlite_sequence SET seq=?1 WHERE name='queue' AND seq < ?1",
            [old_seq],
        )?;
    }
    Ok(())
}

fn apply_in_tx(tx: &Connection, git: &Git, plan: &UpgradePlan) -> Result<(MainCheck, usize)> {
    let origins_merged = merge_origins_into_changes(tx, plan.has_origins)?;
    for col in ["machine", "machine_id", "agent", "head"] {
        ensure_column(tx, "versions", col, "TEXT")?;
    }
    for col in ["name", "email", "machine", "machine_id", "agent"] {
        ensure_column(tx, "landings", col, "TEXT")?;
    }
    tx.execute_batch("DROP INDEX IF EXISTS events_change;")?;
    rebuild_queue(tx, &plan.queue_rows, plan.old_queue_seq)?;
    for table in DROPPED_F1_TABLES.split_ascii_whitespace() {
        tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{table}\";"))?;
    }
    let mut conflicts_rebuilt = false;
    for cache in &plan.rebuilt_caches {
        conflicts_rebuilt |= cache == "conflicts";
        tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{cache}\";"))?;
    }
    for key in &plan.meta_remove {
        tx.execute("DELETE FROM meta WHERE key=?1", [key])?;
    }
    tx.execute_batch(SCHEMA)?;
    if conflicts_rebuilt {
        mark_stale(tx, "")?;
    }
    let final_tables = user_tables(tx)?;
    if !final_tables
        .iter()
        .map(String::as_str)
        .eq(F2_TABLES.split_ascii_whitespace())
    {
        return err(
            "upgrade",
            format!("升级后的表清单与格式 2 不一致：实际={final_tables:?}"),
        );
    }
    let checked = verify_format1_main_history(git, tx)?;
    rebuild_trunk_in_tx(git, tx, &checked.main)?;
    meta_set(tx, "format", FORMAT)?;
    tx.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
    Ok((checked, origins_merged))
}

fn report_json(
    dry_run: bool,
    plan: &UpgradePlan,
    checked: &MainCheck,
    origins_merged: usize,
    after_counts: Option<BTreeMap<String, i64>>,
) -> Value {
    json!({
        "dry_run": dry_run, "before_counts": plan.before_counts, "after_counts": after_counts,
        "queue_entries": plan.queue_rows.len(), "origins_merged": origins_merged,
        "meta_removed": plan.meta_remove, "dropped_tables": plan.dropped_tables,
        "kept_caches": plan.kept_caches, "rebuilt_caches": plan.rebuilt_caches,
        "unmapped": plan.unmapped,
        "reconcile": {
            "main": checked.main, "first_parent_commits": checked.commits,
            "landings": checked.landings, "reverted": checked.reverted,
        },
    })
}

/// Inspect (`dry_run = true`) or upgrade `<common>/aigit/state.db` from
/// format 1 to format 2 in one atomic transaction.
pub(crate) fn run(common: &Path, dry_run: bool) -> Result<Value> {
    let git = Git::new(common);
    let dir = common.join("aigit");
    if dry_run {
        let db = open_readonly(&dir)?;
        let plan = inspect_plan(&db)?;
        let checked = verify_format1_main_history(&git, &db)?;
        let origins = plan.before_counts.get("origins").copied().unwrap_or(0) as usize;
        return Ok(report_json(true, &plan, &checked, origins, None));
    }
    let db = connect(&dir)?;
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    let outcome: Result<Value> = (|| {
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let plan = inspect_plan(&tx)?;
        let (checked, origins_merged) = apply_in_tx(&tx, &git, &plan)?;
        let after_counts = table_counts(&tx, &user_tables(&tx)?)?;
        tx.commit()?;
        Ok(report_json(
            false,
            &plan,
            &checked,
            origins_merged,
            Some(after_counts),
        ))
    })();
    let _ = db.execute_batch("PRAGMA synchronous=NORMAL;");
    outcome
}
