//! Transitional kernel database upgrade to the current format, from format 1
//! or format 2 (`aigit init --upgrade`).
//!
//! Deletion condition: delete this directory (together with `crates/aigit/src/upgrade/`,
//! `crates/aigit/tests/upgrade/`, `crates/aigit/tests/fixtures/format1/`, and
//! `aigit_core::upgrade`) once `/srv/aigit` has switched to format 3 and one
//! stable release has been cut afterward.
mod format2;
mod inspect;

use super::EVENTS_DURABLE;
use super::db::{meta_get, meta_set};
use super::history::OldRecords;
use super::landings::LiveLanding;
use super::reconcile::{MainCheck, rebuild_trunk_in_tx, verify_format1_main_history};
use super::schema::{FORMAT, SCHEMA, check_format, connect, schema_mark};
use crate::error::{Result, err};
use crate::git::Git;
use crate::names::opt_who;
use inspect::{
    DROPPED_F1_TABLES, QueueEntry, UpgradePlan, inspect_plan, open_readonly, table_columns,
    table_counts, user_tables,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

/// Tables of the current format, in name order.
const TABLES: &str = "changes conflicts diffs events merges meta queue stale trunk_landings trunk_positions verdicts versions";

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
           who TEXT, message TEXT NOT NULL DEFAULT '', files INTEGER NOT NULL DEFAULT 0,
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

fn apply_format1(
    tx: &Connection,
    git: &Git,
    plan: &UpgradePlan,
) -> Result<(MainCheck, usize, Vec<i64>)> {
    let origins_merged = merge_origins_into_changes(tx, plan.has_origins)?;
    for col in ["machine", "machine_id", "agent", "head"] {
        ensure_column(tx, "versions", col, "TEXT")?;
    }
    tx.execute_batch("DROP INDEX IF EXISTS events_change;")?;
    rebuild_queue(tx, &plan.queue_rows, plan.old_queue_seq)?;
    for table in DROPPED_F1_TABLES.split_ascii_whitespace() {
        tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{table}\";"))?;
    }
    for cache in &plan.rebuilt_caches {
        tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{cache}\";"))?;
    }
    for key in &plan.meta_remove {
        tx.execute("DELETE FROM meta WHERE key=?1", [key])?;
    }
    let checked = verify_format1_main_history(git, tx)?;
    let old = take_landing_records(tx)?;
    let settled = finish(tx, git, &checked.main, &old)?;
    Ok((checked, origins_merged, settled))
}

/// What the old `landings`/`reverted` tables told readers (formats 1 and 2
/// both had them; format 1's `landings` may lack the name columns); then drop them.
fn take_landing_records(tx: &Connection) -> Result<OldRecords> {
    type Who = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    type Row = (String, String, String, i64, Who, bool);
    let has_who = table_columns(tx, "landings")?
        .iter()
        .any(|c| c == "machine_id");
    let who = if has_who {
        "l.name, l.email, l.machine, l.machine_id, l.agent"
    } else {
        "NULL, NULL, NULL, NULL, NULL"
    };
    let sql = format!(
        "SELECT l.main_commit, l.change_id, l.version, l.created, {who},
                EXISTS(SELECT 1 FROM versions v
                       WHERE v.commit_sha=l.version AND v.change_id=l.change_id)
                AND NOT EXISTS(SELECT 1 FROM reverted r WHERE r.landing=l.main_commit)
         FROM landings l"
    );
    let mut stmt = tx.prepare(&sql)?;
    let found = stmt.query_map([], |r| {
        let who = (r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?);
        Ok::<Row, _>((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, who, r.get(9)?))
    })?;
    let mut old = OldRecords {
        created: HashMap::new(),
        live: Default::default(),
    };
    for row in found {
        let (main_commit, change_id, version, created, who, live) = row?;
        old.created.insert(main_commit.clone(), created);
        if live {
            let row = LiveLanding {
                main_commit: main_commit.clone(),
                change_id,
                version,
                created,
                step_no: 0,
                batch_ord: 0,
                who: opt_who(who),
            };
            old.live.insert(main_commit, row);
        }
    }
    drop(stmt);
    tx.execute_batch("DROP TABLE landings; DROP TABLE reverted;")?;
    Ok(old)
}

/// Shared last stretch of every upgrade: the current tables, the trunk facts
/// rebuilt from git up to `main` (events only where they differ from `old`),
/// the format mark.
/// Last stage shared by 1→3 and 2→3. The upgrade commits with
/// `synchronous=FULL`, so the events it writes are on disk at commit:
/// `events_durable` moves with them, or `on_disk` readers would not see them.
fn finish(tx: &Connection, git: &Git, main: &str, old: &OldRecords) -> Result<Vec<i64>> {
    tx.execute_batch(SCHEMA)?;
    let final_tables = user_tables(tx)?;
    if !final_tables
        .iter()
        .map(String::as_str)
        .eq(TABLES.split_ascii_whitespace())
    {
        return err(
            "upgrade",
            format!("升级后的表清单与格式 {FORMAT} 不一致：实际={final_tables:?}"),
        );
    }
    let settled = rebuild_trunk_in_tx(git, tx, main, old)?;
    let last: i64 = tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    meta_set(tx, EVENTS_DURABLE, &last.to_string())?;
    meta_set(tx, "format", FORMAT)?;
    tx.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
    Ok(settled)
}

fn report_json1(
    dry_run: bool,
    plan: &UpgradePlan,
    checked: &MainCheck,
    origins_merged: usize,
    after_counts: Option<BTreeMap<String, i64>>,
) -> Value {
    json!({
        "from": 1, "dry_run": dry_run, "before_counts": plan.before_counts, "after_counts": after_counts,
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

/// The dry run makes the real upgrade on a copy in memory and throws it
/// away: it fails wherever the real one would (an index, view or trigger
/// the old tables carry), before the caller changes anything on disk (M-12).
fn dry_run_report(git: &Git, db: &Connection, format: &str) -> Result<Value> {
    let mut copy = Connection::open_in_memory()?;
    rusqlite::backup::Backup::new(db, &mut copy)?.run_to_completion(1024, Duration::ZERO, None)?;
    let tx = Transaction::new_unchecked(&copy, TransactionBehavior::Immediate)?;
    let (report, _) = apply_report(git, &tx, format, true)?;
    Ok(report)
}

/// The report and the queue entries whose candidate refs go after commit.
fn apply_report(
    git: &Git,
    tx: &Connection,
    format: &str,
    dry_run: bool,
) -> Result<(Value, Vec<i64>)> {
    if format == "2" {
        let plan = format2::inspect(git, tx)?;
        let old = format2::apply(tx, &plan)?;
        let settled = finish(tx, git, &plan.recorded, &old)?;
        let after_counts = table_counts(tx, &user_tables(tx)?)?;
        return Ok((format2::report(&plan, dry_run, after_counts), settled));
    }
    let plan = inspect_plan(tx)?;
    let (checked, origins_merged, settled) = apply_format1(tx, git, &plan)?;
    let after_counts = table_counts(tx, &user_tables(tx)?)?;
    let report = report_json1(dry_run, &plan, &checked, origins_merged, Some(after_counts));
    Ok((report, settled))
}

/// The format recorded in `meta`, if it is one this upgrade starts from.
fn upgradable_format(db: &Connection) -> Result<String> {
    let format = meta_get(db, "format")?;
    match format.as_deref() {
        Some(f @ ("1" | "2")) => Ok(f.to_string()),
        Some(f) if f == FORMAT => err(
            "format",
            format!("这个中心已经是格式 {FORMAT}，不需要升级内核库"),
        ),
        other => check_format(other).and_then(|()| err("format", "无法升级")),
    }
}

/// Inspect (`dry_run = true`) or upgrade `<common>/aigit/state.db` from
/// format 1 or 2 to the current format in one atomic transaction.
pub(crate) fn run(common: &Path, dry_run: bool) -> Result<Value> {
    let git = Git::new(common);
    let dir = common.join("aigit");
    if dry_run {
        let db = open_readonly(&dir)?;
        let format = upgradable_format(&db)?;
        return dry_run_report(&git, &db, &format);
    }
    let db = connect(&dir)?;
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    let outcome: Result<Value> = (|| {
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let format = upgradable_format(&tx)?;
        let (report, settled) = apply_report(&git, &tx, &format, false)?;
        tx.commit()?;
        for id in settled {
            git.delete_ref(&format!("refs/aigit/cand/{id}"));
        }
        Ok(report)
    })();
    let _ = db.execute_batch("PRAGMA synchronous=NORMAL;");
    outcome
}
