//! Transitional format 1 -> format 2 kernel database upgrade.
//!
//! Deletion condition: delete this file (together with `crates/aigit/src/upgrade.rs`,
//! `crates/aigit/tests/upgrade.rs`, `crates/aigit/tests/fixtures/format1/`, and
//! `aigit_core::upgrade`) once `/srv/aigit` has switched to format 2 and one
//! stable release has been cut afterward.
use super::db::{column, mark_stale, meta_get, meta_set, one, rows};
use super::reconcile::{MainCheck, verify_main_history};
use super::schema::{FORMAT, SCHEMA, check_format, connect, open_raw, schema_mark};
use crate::error::{Error, Result, err};
use crate::git::Git;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

const F1_TABLES: &[&str] = &[
    "asked",
    "changes",
    "claims",
    "conflicts",
    "diffs",
    "dropped",
    "events",
    "landings",
    "merges",
    "meta",
    "origins",
    "queue",
    "queue_holders",
    "queue_hook_answers",
    "requests",
    "reverted",
    "reverts",
    "rollbacks",
    "stale",
    "versions",
    "withdrawn_requests",
];
const F2_TABLES: &[&str] = &[
    "changes",
    "conflicts",
    "diffs",
    "events",
    "landings",
    "merges",
    "meta",
    "queue",
    "reverted",
    "stale",
    "verdicts",
    "versions",
];
const DROPPED_F1_TABLES: &[&str] = &[
    "requests",
    "asked",
    "withdrawn_requests",
    "claims",
    "dropped",
    "queue_holders",
    "queue_hook_answers",
    "reverts",
    "rollbacks",
];
const KERNEL_META_KEYS: &[&str] = &[
    "format",
    "machine",
    "last_main",
    "merge_rules",
    "events_durable",
];
const RETIRED_META_KEYS: &[&str] = &[
    "dir_meta_migrated",
    "queue_durable",
    "spread_gen",
    "spread_owed",
    "told_dropped",
    "told_dropped_hook",
    "dropped_check",
];
const CACHE_SCHEMAS: &[(&str, &[&str])] = &[
    (
        "conflicts",
        &["a", "b", "a_version", "b_version", "paths", "since"],
    ),
    ("stale", &["id", "change_id"]),
    (
        "merges",
        &[
            "rules",
            "base",
            "ours",
            "theirs",
            "tree",
            "conflicts",
            "time",
        ],
    ),
    ("diffs", &["a", "b", "paths", "links", "kinds", "time"]),
];

type RevertsMap = BTreeMap<i64, (String, Option<String>)>;
type RollbacksMap = BTreeMap<i64, (String, String, Option<String>)>;
type OldQueueRow = (
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
);

fn is_cli_meta_key(key: &str) -> bool {
    matches!(key, "branch_note" | "spread_seen")
        || key.starts_with("branch_seen:")
        || key.starts_with("event_seen:")
        || key.starts_with("event_failed:")
        || key.starts_with("hook_health:")
}

fn is_known_f2_pair(outcome: &str, reason: &str) -> bool {
    matches!(
        (outcome, reason),
        ("landed", "")
            | ("rejected", "hook" | "conflict" | "missing" | "error")
            | ("canceled", "canceled" | "replaced")
            | ("noop", "empty")
    )
}

fn sqlite_uri(path: &Path, query: &str) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(raw.len() + query.len() + 8);
    out.push_str("file:");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out.push('?');
    out.push_str(query);
    out
}

/// Open `state.db` without mutating it or creating `-wal`/`-shm` files.
fn open_readonly(dir: &Path) -> Result<Connection> {
    let path = dir.join("state.db");
    let wal_nonempty = std::fs::metadata(dir.join("state.db-wal")).is_ok_and(|m| m.len() > 0);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if !wal_nonempty {
        let db = Connection::open_with_flags(sqlite_uri(&path, "immutable=1"), flags)?;
        db.busy_timeout(Duration::from_secs(60))?;
        return Ok(db);
    }
    if let Ok(db) = Connection::open_with_flags(sqlite_uri(&path, "mode=ro"), flags) {
        db.busy_timeout(Duration::from_secs(60))?;
        return Ok(db);
    }
    let db = open_raw(dir)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.execute_batch("PRAGMA query_only=ON;")?;
    Ok(db)
}

fn user_tables(db: &Connection) -> Result<Vec<String>> {
    column(
        db,
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        [],
    )
}

fn table_columns(db: &Connection, table: &str) -> Result<Vec<String>> {
    column(
        db,
        &format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"),
        [],
    )
}

fn table_counts(db: &Connection, tables: &[String]) -> Result<BTreeMap<String, i64>> {
    let mut map = BTreeMap::new();
    for table in tables {
        let n: i64 = db.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| {
            r.get(0)
        })?;
        map.insert(table.clone(), n);
    }
    Ok(map)
}

struct QueueEntry {
    id: i64,
    kind: String,
    change_id: String,
    version: String,
    reverts: Option<String>,
    target: Option<String>,
    upto: Option<String>,
    who: Option<String>,
    message: String,
    files: i64,
    enqueued: i64,
    candidate: Option<String>,
    main_at: Option<String>,
    attempts: i64,
    outcome: String,
    reason: String,
    detail: String,
    ended: i64,
}

struct UpgradePlan {
    before_counts: BTreeMap<String, i64>,
    meta_remove: Vec<String>,
    queue_rows: Vec<QueueEntry>,
    old_queue_seq: i64,
    unmapped: Vec<Value>,
    has_origins: bool,
    dropped_tables: Vec<String>,
    kept_caches: Vec<String>,
    rebuilt_caches: Vec<String>,
}

fn inspect_format_1(db: &Connection) -> Result<()> {
    let has_meta: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
        [],
        |r| r.get(0),
    )?;
    let fmt = if has_meta {
        meta_get(db, "format")?
    } else {
        None
    };
    if fmt.as_deref() != Some("1") {
        check_format(fmt.as_deref())?;
        return err("format", "这个中心已经是格式 2，不需要升级内核库");
    }
    Ok(())
}

fn inspect_meta_keys(db: &Connection) -> Result<Vec<String>> {
    let mut remove = Vec::new();
    let mut unknown = Vec::new();
    for key in column::<String>(db, "SELECT key FROM meta ORDER BY key", [])? {
        if KERNEL_META_KEYS.contains(&key.as_str()) {
            continue;
        }
        if is_cli_meta_key(&key) || RETIRED_META_KEYS.contains(&key.as_str()) {
            remove.push(key);
        } else {
            unknown.push(key);
        }
    }
    if !unknown.is_empty() {
        return err(
            "upgrade",
            format!(
                "meta 表里存在未识别的键，拒绝静默丢弃：{}",
                unknown.join("、")
            ),
        );
    }
    Ok(remove)
}

fn load_subtables(
    db: &Connection,
    tables: &BTreeSet<String>,
) -> Result<(RevertsMap, RollbacksMap)> {
    let mut rev = BTreeMap::new();
    if tables.contains("reverts") {
        let cols: BTreeSet<String> = table_columns(db, "reverts")?.into_iter().collect();
        let sql = if cols.contains("who") {
            "SELECT entry, landing, who FROM reverts"
        } else {
            "SELECT entry, landing, NULL FROM reverts"
        };
        for (e, l, w) in rows::<(i64, String, Option<String>)>(db, sql, [])? {
            rev.insert(e, (l, w));
        }
    }
    let mut rb = BTreeMap::new();
    if tables.contains("rollbacks") {
        let cols: BTreeSet<String> = table_columns(db, "rollbacks")?.into_iter().collect();
        let sql = if cols.contains("who") {
            "SELECT entry, target, upto, who FROM rollbacks"
        } else {
            "SELECT entry, target, upto, NULL FROM rollbacks"
        };
        for (e, t, u, w) in rows::<(i64, String, String, Option<String>)>(db, sql, [])? {
            rb.insert(e, (t, u, w));
        }
    }
    Ok((rev, rb))
}

fn check_no_active_queue(db: &Connection) -> Result<()> {
    let active: Vec<(i64, String)> = rows(
        db,
        "SELECT id, state FROM queue WHERE state NOT IN ('landed', 'rejected', 'canceled', 'noop') ORDER BY id",
        [],
    )?;
    if active.is_empty() {
        return Ok(());
    }
    if active
        .iter()
        .all(|(_, s)| matches!(s.as_str(), "queued" | "asking" | "landing" | "waiting"))
    {
        let ids: Vec<i64> = active.iter().map(|(id, _)| *id).collect();
        let msg = format!(
            "队列里还有 {} 条未结束的条目，先用旧版程序把队列排空或取消（aigit queue ls）",
            active.len()
        );
        return Err(Error::new("active_queue", msg)
            .with(json!({"active_count": active.len(), "entries": ids})));
    }
    let bad: Vec<String> = active
        .iter()
        .filter(|(_, s)| !matches!(s.as_str(), "queued" | "asking" | "landing" | "waiting"))
        .map(|(id, s)| format!("#{id}({s})"))
        .collect();
    err(
        "upgrade",
        format!(
            "队列记录里存在不认识的状态，拒绝静默丢弃：{}",
            bad.join("、")
        ),
    )
}

fn convert_queue_row(
    row: OldQueueRow,
    reverts_map: &RevertsMap,
    rollbacks_map: &RollbacksMap,
    unmapped: &mut Vec<Value>,
) -> Result<QueueEntry> {
    let (
        id,
        raw_kind,
        change_id,
        version,
        message,
        state,
        reason,
        detail,
        candidate,
        main_at,
        attempts,
        enqueued,
        updated,
        files,
    ) = row;
    let (rev, rb) = (reverts_map.get(&id), rollbacks_map.get(&id));
    if rev.is_some() && rb.is_some() {
        return err(
            "upgrade",
            format!("队列记录 #{id} 同时出现在 reverts 和 rollbacks 表里"),
        );
    }
    let kind = if rev.is_some() {
        "revert".to_string()
    } else if rb.is_some() {
        "rollback".to_string()
    } else {
        raw_kind
    };
    if !matches!(kind.as_str(), "land" | "revert" | "rollback") {
        return err("upgrade", format!("队列记录 #{id} 有不认识的种类 {kind:?}"));
    }
    if kind == "revert" && rev.is_none() {
        return err(
            "upgrade",
            format!("撤回队列记录 #{id} 在 reverts 表里缺少对应记录"),
        );
    }
    if kind == "rollback" && rb.is_none() {
        return err(
            "upgrade",
            format!("退回队列记录 #{id} 在 rollbacks 表里缺少对应记录"),
        );
    }
    if !is_known_f2_pair(&state, &reason) {
        let note = if state == "rejected" && reason == "main_moved" {
            "格式 1 排队重试上限原因，格式 2 不再产生，已原样保留历史"
        } else {
            "未在格式 2 队列原因表中，已原样保留历史"
        };
        unmapped.push(
            json!({"entry": id, "kind": kind, "state": state, "reason": reason, "note": note}),
        );
    }
    Ok(QueueEntry {
        id,
        kind,
        change_id,
        version,
        reverts: rev.map(|(l, _)| l.clone()),
        target: rb.map(|(t, _, _)| t.clone()),
        upto: rb.map(|(_, u, _)| u.clone()),
        who: rev
            .and_then(|(_, w)| w.clone())
            .or_else(|| rb.and_then(|(_, _, w)| w.clone())),
        message,
        files,
        enqueued,
        candidate,
        main_at,
        attempts,
        outcome: state,
        reason,
        detail,
        ended: updated,
    })
}

fn inspect_queue(
    db: &Connection,
    tables: &BTreeSet<String>,
) -> Result<(Vec<QueueEntry>, i64, Vec<Value>)> {
    if !tables.contains("queue") {
        return Ok((Vec::new(), 0, Vec::new()));
    }
    check_no_active_queue(db)?;
    let (reverts_map, rollbacks_map) = load_subtables(db, tables)?;
    let q_cols: BTreeSet<String> = table_columns(db, "queue")?.into_iter().collect();
    let kind_expr = if q_cols.contains("kind") {
        "kind"
    } else {
        "'land'"
    };
    let files_expr = if q_cols.contains("files") {
        "COALESCE(files, 0)"
    } else {
        "0"
    };
    let sql = format!(
        "SELECT id, {kind_expr}, change_id, version, message, state, reason, detail,
                candidate, main_at, attempts, enqueued, updated, {files_expr}
         FROM queue ORDER BY id"
    );
    let raw_rows: Vec<OldQueueRow> = rows(db, &sql, [])?;
    let mut seen_ids = BTreeSet::new();
    let mut converted = Vec::with_capacity(raw_rows.len());
    let mut unmapped = Vec::new();
    for raw in raw_rows {
        seen_ids.insert(raw.0);
        converted.push(convert_queue_row(
            raw,
            &reverts_map,
            &rollbacks_map,
            &mut unmapped,
        )?);
    }
    let orphan_rev: Vec<i64> = reverts_map
        .keys()
        .copied()
        .filter(|id| !seen_ids.contains(id))
        .collect();
    if !orphan_rev.is_empty() {
        return err(
            "upgrade",
            format!("reverts 表里有找不到对应队列记录的条目：{orphan_rev:?}"),
        );
    }
    let orphan_rb: Vec<i64> = rollbacks_map
        .keys()
        .copied()
        .filter(|id| !seen_ids.contains(id))
        .collect();
    if !orphan_rb.is_empty() {
        return err(
            "upgrade",
            format!("rollbacks 表里有找不到对应队列记录的条目：{orphan_rb:?}"),
        );
    }
    let old_seq = one::<i64>(db, "SELECT seq FROM sqlite_sequence WHERE name='queue'", [])
        .ok()
        .flatten()
        .unwrap_or(0);
    Ok((converted, old_seq, unmapped))
}

fn inspect_plan(db: &Connection) -> Result<UpgradePlan> {
    inspect_format_1(db)?;
    let tables = user_tables(db)?;
    let known: BTreeSet<&str> = F1_TABLES.iter().copied().collect();
    let unknown: Vec<&str> = tables
        .iter()
        .map(String::as_str)
        .filter(|t| !known.contains(*t))
        .collect();
    if !unknown.is_empty() {
        return err(
            "upgrade",
            format!("库里存在未识别的表，拒绝静默丢弃：{}", unknown.join("、")),
        );
    }
    let table_set: BTreeSet<String> = tables.iter().cloned().collect();
    let before_counts = table_counts(db, &tables)?;
    let meta_remove = inspect_meta_keys(db)?;
    let (queue_rows, old_queue_seq, unmapped) = inspect_queue(db, &table_set)?;
    let (mut kept_caches, mut rebuilt_caches) = (Vec::new(), Vec::new());
    for &(name, expected) in CACHE_SCHEMAS {
        let same = table_set.contains(name)
            && table_columns(db, name)?
                .iter()
                .map(String::as_str)
                .eq(expected.iter().copied());
        if same {
            kept_caches.push(name.to_string());
        } else {
            rebuilt_caches.push(name.to_string());
        }
    }
    let mut dropped_tables: Vec<String> = DROPPED_F1_TABLES
        .iter()
        .filter(|t| table_set.contains(**t))
        .map(|t| (*t).to_string())
        .collect();
    let has_origins = table_set.contains("origins");
    if has_origins {
        dropped_tables.push("origins".to_string());
    }
    Ok(UpgradePlan {
        before_counts,
        meta_remove,
        queue_rows,
        old_queue_seq,
        unmapped,
        has_origins,
        dropped_tables,
        kept_caches,
        rebuilt_caches,
    })
}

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
        let fallback = if o_cols.contains("dir") {
            format!(
                "CASE WHEN json_valid(o.dir) AND json_type(o.dir, '$.{key}')='text' THEN json_extract(o.dir, '$.{key}') END"
            )
        } else {
            "NULL".to_string()
        };
        if o_cols.contains(col) {
            format!("COALESCE(o.{col}, {fallback})")
        } else {
            fallback
        }
    };
    let time_expr = if o_cols.contains("time") {
        "o.time"
    } else {
        "NULL"
    };
    let attached_expr = if o_cols.contains("attached") {
        "CASE WHEN changes.state='open' THEN COALESCE(o.attached, 0) ELSE 0 END"
    } else {
        "CASE WHEN changes.state='open' THEN 1 ELSE 0 END"
    };
    let sql = format!(
        "UPDATE changes
         SET time={time_expr}, machine={}, path={}, dir_id={}, git_dir={}, attached={attached_expr}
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
            stmt.execute(params![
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
            ])?;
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
    for table in DROPPED_F1_TABLES {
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
        .eq(F2_TABLES.iter().copied())
    {
        return err(
            "upgrade",
            format!("升级后的表清单与格式 2 不一致：实际={final_tables:?}"),
        );
    }
    let checked = verify_main_history(git, tx)?;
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
        "dry_run": dry_run,
        "before_counts": plan.before_counts,
        "after_counts": after_counts,
        "queue_entries": plan.queue_rows.len(),
        "origins_merged": origins_merged,
        "meta_removed": plan.meta_remove,
        "dropped_tables": plan.dropped_tables,
        "kept_caches": plan.kept_caches,
        "rebuilt_caches": plan.rebuilt_caches,
        "unmapped": plan.unmapped,
        "reconcile": {
            "main": checked.main,
            "first_parent_commits": checked.commits,
            "landings": checked.landings,
            "reverted": checked.reverted,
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
        let checked = verify_main_history(&git, &db)?;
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
