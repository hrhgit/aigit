//! Format-1 inspection and upgrade-plan validation (`store/upgrade/`).
use super::super::db::{column, meta_get, one, rows};
use super::super::schema::check_format;
use crate::error::{Error, Result, err};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub(super) const F1_TABLES: &str = "asked changes claims conflicts diffs dropped events landings merges meta \
    origins queue queue_holders queue_hook_answers requests reverted reverts rollbacks stale \
    versions withdrawn_requests";
pub(super) const F2_TABLES: &str = "changes conflicts diffs events landings merges meta queue reverted stale trunk_landings verdicts versions";
pub(super) const DROPPED_F1_TABLES: &str = "requests asked withdrawn_requests claims dropped queue_holders queue_hook_answers reverts rollbacks";
const KERNEL_META_KEYS: &str = "format machine last_main merge_rules events_durable";
const RETIRED_META_KEYS: &str = "dir_meta_migrated queue_durable spread_gen spread_owed told_dropped told_dropped_hook dropped_check";
const CACHE_SCHEMAS: &[(&str, &str)] = &[
    ("conflicts", "a b a_version b_version paths since"),
    ("stale", "id change_id"),
    ("merges", "rules base ours theirs tree conflicts time"),
    ("diffs", "a b paths links kinds time"),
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

fn has_word(list: &str, word: &str) -> bool {
    list.split_ascii_whitespace().any(|w| w == word)
}

fn is_cli_meta_key(key: &str) -> bool {
    matches!(key, "branch_note" | "spread_seen")
        || key.starts_with("branch_seen:")
        || key.starts_with("event_seen:")
        || key.starts_with("event_failed:")
        || key.starts_with("hook_health:")
}

fn is_known_f2_pair(outcome: &str, reason: &str) -> bool {
    crate::queue::is_known_outcome_reason(outcome, reason)
}

fn sqlite_uri(path: &Path, query: &str) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let lead = if raw.starts_with('/') { "" } else { "/" };
    let enc = raw
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    format!("file:{lead}{enc}?{query}")
}

/// Read-only handle to `state.db` that cleans up any temporary WAL snapshot
/// directory on drop so `--dry-run` never creates `state.db-shm` inside the
/// repository (R-45).
pub(super) struct ReadOnlyDb {
    db: Connection,
    tmp_dir: Option<PathBuf>,
}

impl Deref for ReadOnlyDb {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.db
    }
}

impl Drop for ReadOnlyDb {
    fn drop(&mut self) {
        if let Some(dir) = self.tmp_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

static RO_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Open `state.db` without mutating it or creating `-wal`/`-shm` files inside `dir`.
pub(super) fn open_readonly(dir: &Path) -> Result<ReadOnlyDb> {
    let path = dir.join("state.db");
    let wal = dir.join("state.db-wal");
    let wal_nonempty = std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if !wal_nonempty {
        let db = Connection::open_with_flags(sqlite_uri(&path, "immutable=1"), flags)?;
        db.busy_timeout(Duration::from_secs(60))?;
        return Ok(ReadOnlyDb { db, tmp_dir: None });
    }
    if dir.join("state.db-shm").is_file()
        && let Ok(db) = Connection::open_with_flags(sqlite_uri(&path, "mode=ro"), flags)
    {
        db.busy_timeout(Duration::from_secs(60))?;
        return Ok(ReadOnlyDb { db, tmp_dir: None });
    }
    // Non-empty WAL without `-shm`: copy `state.db` + `state.db-wal` into an
    // isolated temp directory so SQLite can build `-shm` outside the repo (R-45).
    let seq = RO_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("aigit-ro-core-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let tmp_db = tmp.join("state.db");
    std::fs::copy(&path, &tmp_db)?;
    std::fs::copy(&wal, tmp.join("state.db-wal"))?;
    let db = Connection::open(&tmp_db)?;
    db.busy_timeout(Duration::from_secs(60))?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.execute_batch("PRAGMA query_only=ON;")?;
    Ok(ReadOnlyDb {
        db,
        tmp_dir: Some(tmp),
    })
}

pub(super) fn user_tables(db: &Connection) -> Result<Vec<String>> {
    column(
        db,
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        [],
    )
}

pub(super) fn table_columns(db: &Connection, table: &str) -> Result<Vec<String>> {
    column(
        db,
        &format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"),
        [],
    )
}

pub(super) fn table_counts(db: &Connection, tables: &[String]) -> Result<BTreeMap<String, i64>> {
    let mut map = BTreeMap::new();
    for t in tables {
        let n: i64 = db.query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))?;
        map.insert(t.clone(), n);
    }
    Ok(map)
}

pub(super) struct QueueEntry {
    pub(super) id: i64,
    pub(super) kind: String,
    pub(super) change_id: String,
    pub(super) version: String,
    pub(super) reverts: Option<String>,
    pub(super) target: Option<String>,
    pub(super) upto: Option<String>,
    pub(super) who: Option<String>,
    pub(super) message: String,
    pub(super) files: i64,
    pub(super) enqueued: i64,
    pub(super) candidate: Option<String>,
    pub(super) main_at: Option<String>,
    pub(super) attempts: i64,
    pub(super) outcome: String,
    pub(super) reason: String,
    pub(super) detail: String,
    pub(super) ended: i64,
}

pub(super) struct UpgradePlan {
    pub(super) before_counts: BTreeMap<String, i64>,
    pub(super) meta_remove: Vec<String>,
    pub(super) queue_rows: Vec<QueueEntry>,
    pub(super) old_queue_seq: i64,
    pub(super) unmapped: Vec<Value>,
    pub(super) has_origins: bool,
    pub(super) dropped_tables: Vec<String>,
    pub(super) kept_caches: Vec<String>,
    pub(super) rebuilt_caches: Vec<String>,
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
    let (mut remove, mut unknown) = (Vec::new(), Vec::new());
    for key in column::<String>(db, "SELECT key FROM meta ORDER BY key", [])? {
        if has_word(KERNEL_META_KEYS, &key) {
            continue;
        }
        if is_cli_meta_key(&key) || has_word(RETIRED_META_KEYS, &key) {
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
        let who = if table_columns(db, "reverts")?.iter().any(|c| c == "who") {
            "who"
        } else {
            "NULL"
        };
        for (e, l, w) in rows::<(i64, String, Option<String>)>(
            db,
            &format!("SELECT entry, landing, {who} FROM reverts"),
            [],
        )? {
            rev.insert(e, (l, w));
        }
    }
    let mut rb = BTreeMap::new();
    if tables.contains("rollbacks") {
        let who = if table_columns(db, "rollbacks")?.iter().any(|c| c == "who") {
            "who"
        } else {
            "NULL"
        };
        for (e, t, u, w) in rows::<(i64, String, String, Option<String>)>(
            db,
            &format!("SELECT entry, target, upto, {who} FROM rollbacks"),
            [],
        )? {
            rb.insert(e, (t, u, w));
        }
    }
    Ok((rev, rb))
}

fn check_no_active_queue(db: &Connection) -> Result<()> {
    let active: Vec<(i64, String)> = rows(
        db,
        "SELECT id, state FROM queue WHERE state NOT IN ('landed','rejected','canceled','noop') ORDER BY id",
        [],
    )?;
    if active.is_empty() {
        return Ok(());
    }
    let is_active = |s: &str| matches!(s, "queued" | "asking" | "landing" | "waiting");
    if active.iter().all(|(_, s)| is_active(s)) {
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
        .filter(|(_, s)| !is_active(s))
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
    r: OldQueueRow,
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
    ) = r;
    let (rev, rb) = (reverts_map.get(&id), rollbacks_map.get(&id));
    if rev.is_some() && rb.is_some() {
        return err(
            "upgrade",
            format!("队列记录 #{id} 同时出现在 reverts 和 rollbacks 表里"),
        );
    }
    let kind = match (rev.is_some(), rb.is_some()) {
        (true, _) => "revert".to_string(),
        (_, true) => "rollback".to_string(),
        _ => raw_kind,
    };
    if !matches!(kind.as_str(), "land" | "revert" | "rollback") {
        return err("upgrade", format!("队列记录 #{id} 有不认识的种类 {kind:?}"));
    }
    if (kind == "revert" && rev.is_none()) || (kind == "rollback" && rb.is_none()) {
        return err(
            "upgrade",
            format!("队列记录 #{id}（{kind}）缺少子表对应记录"),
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
    let who = rev
        .and_then(|(_, w)| w.clone())
        .or_else(|| rb.and_then(|(_, _, w)| w.clone()));
    Ok(QueueEntry {
        id,
        kind,
        change_id,
        version,
        reverts: rev.map(|(l, _)| l.clone()),
        target: rb.map(|(t, _, _)| t.clone()),
        upto: rb.map(|(_, u, _)| u.clone()),
        who,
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
    let (mut converted, mut unmapped) = (Vec::with_capacity(raw_rows.len()), Vec::new());
    for raw in raw_rows {
        seen_ids.insert(raw.0);
        converted.push(convert_queue_row(
            raw,
            &reverts_map,
            &rollbacks_map,
            &mut unmapped,
        )?);
    }
    for (name, orphan) in [
        (
            "reverts",
            reverts_map
                .keys()
                .copied()
                .filter(|id| !seen_ids.contains(id))
                .collect::<Vec<_>>(),
        ),
        (
            "rollbacks",
            rollbacks_map
                .keys()
                .copied()
                .filter(|id| !seen_ids.contains(id))
                .collect::<Vec<_>>(),
        ),
    ] {
        if !orphan.is_empty() {
            return err(
                "upgrade",
                format!("{name} 表里有找不到对应队列记录的条目：{orphan:?}"),
            );
        }
    }
    let old_seq = one::<i64>(db, "SELECT seq FROM sqlite_sequence WHERE name='queue'", [])
        .ok()
        .flatten()
        .unwrap_or(0);
    Ok((converted, old_seq, unmapped))
}

pub(super) fn inspect_plan(db: &Connection) -> Result<UpgradePlan> {
    inspect_format_1(db)?;
    let tables = user_tables(db)?;
    let unknown: Vec<&str> = tables
        .iter()
        .map(String::as_str)
        .filter(|t| !has_word(F1_TABLES, t))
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
                .eq(expected.split_ascii_whitespace());
        if same {
            kept_caches.push(name.to_string());
        } else {
            rebuilt_caches.push(name.to_string());
        }
    }
    let mut dropped_tables: Vec<String> = DROPPED_F1_TABLES
        .split_ascii_whitespace()
        .filter(|t| table_set.contains(*t))
        .map(str::to_string)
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
