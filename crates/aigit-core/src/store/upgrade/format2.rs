//! Format 2 -> current format (`store/upgrade/`).
//!
//! Format 2 kept the old `landings`/`reverted` tables next to `trunk_landings`,
//! row-count triggers with `rows_*` meta, a `trunk_guard` mark, and
//! `queue.intent`. The upgrade keeps every version, change, queue entry,
//! verdict and event; it rebuilds the trunk facts from git up to `main` and
//! carries each landing's time over from the old `landings` table.
//!
//! Format 1 needed the whole first-parent history checked against its own
//! tables because those tables were the facts. In format 2 the facts were
//! already recomputed from git on every open, so the rebuild runs at the
//! `main` the center last saw (`last_main`). If main moved after that (a
//! crash between the ref and the database, a ref moved by hand), the
//! ordinary reconcile follows main from there (the one recovery path): `aigit
//! init --upgrade` runs it as it finishes, which may land queued entries as
//! any command does. A `last_main` git no longer has (main rewritten and
//! collected) is rebuilt from at `refs/aigit/main` instead
//! (我推的，负责人没有逐条看).
use super::super::MAIN;
use super::super::db::{column, meta_get};
use super::super::history::OldRecords;
use super::inspect::{table_columns, table_counts, user_tables};
use crate::error::{Result, err};
use crate::git::Git;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const REQUIRED: &str =
    "changes conflicts diffs events landings merges meta queue reverted stale verdicts versions";
/// Tables only some format-2 layouts had; rebuilt from git.
const OPTIONAL: &str = "trunk_landings trunk_positions";

fn has_word(list: &str, word: &str) -> bool {
    list.split_ascii_whitespace().any(|w| w == word)
}

pub(super) struct Plan {
    /// The `main` the old tables describe: `last_main`, or `refs/aigit/main`
    /// when the center never recorded one or git no longer has it.
    pub(super) recorded: String,
    before_counts: BTreeMap<String, i64>,
    meta_remove: Vec<String>,
    triggers: Vec<String>,
    drop_intent: bool,
}

/// Read-only: everything the upgrade will do, refusing what it cannot place.
pub(super) fn inspect(git: &Git, db: &Connection) -> Result<Plan> {
    let tables = user_tables(db)?;
    let unknown: Vec<&str> = tables
        .iter()
        .map(String::as_str)
        .filter(|t| !has_word(REQUIRED, t) && !has_word(OPTIONAL, t))
        .collect();
    if !unknown.is_empty() {
        return err(
            "upgrade",
            format!("库里存在未识别的表，拒绝静默丢弃：{}", unknown.join("、")),
        );
    }
    let missing: Vec<&str> = REQUIRED
        .split_ascii_whitespace()
        .filter(|t| !tables.iter().any(|have| have == t))
        .collect();
    if !missing.is_empty() {
        return err(
            "upgrade",
            format!("格式 2 的库缺少这些表：{}", missing.join("、")),
        );
    }
    let recorded = recorded_main(git, db)?;
    let meta_remove = column(
        db,
        "SELECT key FROM meta WHERE key LIKE 'rows\\_%' ESCAPE '\\'
            OR key IN ('trunk_guard', 'trunk_main', 'trunk_step') ORDER BY key",
        [],
    )?;
    // Format 2's own row counters, and whatever hangs on a table that goes;
    // any other trigger is someone else's and stays.
    let triggers = column(
        db,
        "SELECT name FROM sqlite_master WHERE type='trigger' AND (name LIKE 'rows\\_%' ESCAPE '\\'
            OR tbl_name IN ('landings', 'reverted', 'trunk_landings', 'trunk_positions'))
         ORDER BY name",
        [],
    )?;
    let drop_intent = table_columns(db, "queue")?.iter().any(|c| c == "intent");
    Ok(Plan {
        recorded,
        before_counts: table_counts(db, &tables)?,
        meta_remove,
        triggers,
        drop_intent,
    })
}

/// Where format 2 last saw main. A `last_main` git has since pruned (main was
/// rewritten and collected) cannot be rebuilt at; the rebuild then starts at
/// the main reference, as a center that never recorded one would.
fn recorded_main(git: &Git, db: &Connection) -> Result<String> {
    if let Some(last) = meta_get(db, "last_main")?
        && git.rev(&last)?.as_deref() == Some(last.as_str())
    {
        return Ok(last);
    }
    match git.ref_commit(MAIN)? {
        Some(main) => Ok(main),
        None => err("reconcile", format!("主干引用 {MAIN} 不存在，无法核对主干")),
    }
}

/// Drop what format 2 kept beside the facts; return the landing times by
/// landing commit for the rebuild. The caller then runs the shared finish.
pub(super) fn apply(tx: &Connection, plan: &Plan) -> Result<OldRecords> {
    for name in &plan.triggers {
        let quoted = name.replace('"', "\"\"");
        tx.execute_batch(&format!("DROP TRIGGER \"{quoted}\";"))?;
    }
    for key in &plan.meta_remove {
        tx.execute("DELETE FROM meta WHERE key=?1", [key])?;
    }
    if plan.drop_intent {
        tx.execute_batch("ALTER TABLE queue DROP COLUMN intent;")?;
    }
    // Late format 2 kept landings it had not yet matched only here: keep
    // their times too, the old landing records win where both have one.
    let pending: Vec<(String, i64)> = if table_columns(tx, "trunk_landings")?
        .iter()
        .any(|c| c == "created")
    {
        crate::store::db::rows(tx, "SELECT main_commit, created FROM trunk_landings", [])?
    } else {
        Vec::new()
    };
    tx.execute_batch("DROP TABLE IF EXISTS trunk_landings; DROP TABLE IF EXISTS trunk_positions;")?;
    let mut old = super::take_landing_records(tx)?;
    for (commit, created) in pending {
        old.created.entry(commit).or_insert(created);
    }
    Ok(old)
}

pub(super) fn report(plan: &Plan, dry_run: bool, after_counts: BTreeMap<String, i64>) -> Value {
    let old = |t: &str| plan.before_counts.get(t).copied().unwrap_or(0);
    json!({
        "from": 2, "dry_run": dry_run,
        "before_counts": plan.before_counts, "after_counts": after_counts,
        "queue_entries": old("queue"), "meta_removed": plan.meta_remove,
        "dropped_tables": ["landings", "reverted"], "dropped_triggers": plan.triggers,
        "reconcile": {"main": plan.recorded, "landings": old("landings"), "reverted": old("reverted")},
    })
}
