//! Low-level SQLite helpers, file locks, and test hooks shared across the kernel.
use crate::error::{Result, err};
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// FNV-1a: a stable hash, the same in every build.
pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    fnv_more(0xcbf2_9ce4_8422_2325u64, bytes)
}

/// Continue an FNV-1a hash with more bytes.
pub(crate) fn fnv_more(h: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// A column of JSON text, as the value it writes (`null` when it is none).
pub(crate) fn parsed(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

/// A row read as a tuple of its columns (`(A,)` for one).
pub(crate) trait Tuple: for<'r> TryFrom<&'r Row<'r>, Error = rusqlite::Error> {}
impl<T> Tuple for T where T: for<'r> TryFrom<&'r Row<'r>, Error = rusqlite::Error> {}

/// The first row `sql` gives, if it gives one.
pub(crate) fn row<T: Tuple>(db: &Connection, sql: &str, p: impl Params) -> Result<Option<T>> {
    Ok(db
        .prepare_cached(sql)?
        .query_row(p, |r| T::try_from(r))
        .optional()?)
}

/// The first column of the first row `sql` gives, if it gives one.
pub(crate) fn one<T: rusqlite::types::FromSql>(
    db: &Connection,
    sql: &str,
    p: impl Params,
) -> Result<Option<T>> {
    Ok(row::<(T,)>(db, sql, p)?.map(|(v,)| v))
}

/// Every row `sql` gives.
pub(crate) fn rows<T: Tuple>(db: &Connection, sql: &str, p: impl Params) -> Result<Vec<T>> {
    let mut stmt = db.prepare_cached(sql)?;
    let rows = stmt.query_map(p, |r| T::try_from(r))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The first column of every row `sql` gives.
pub(crate) fn column<T: rusqlite::types::FromSql>(
    db: &Connection,
    sql: &str,
    p: impl Params,
) -> Result<Vec<T>> {
    Ok(rows::<(T,)>(db, sql, p)?
        .into_iter()
        .map(|(v,)| v)
        .collect())
}

/// The sequence number of the newest event in `events`, or `0` when empty.
pub(crate) fn max_event_seq(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Append one event inside a write transaction. Returns its sequence number.
/// Every event about a change carries `who` in `data` (using the version named
/// in `data.version`, or the change's latest version).
pub(crate) fn event(
    db: &Connection,
    kind: &str,
    change: Option<&str>,
    mut data: Value,
) -> Result<i64> {
    let change = change.filter(|c| !c.is_empty());
    if let Some(change) = change
        && let Some(map) = data.as_object_mut()
        && !map.contains_key("who")
    {
        let version = map
            .get("version")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        let who = match version {
            Some(v) => match crate::names::version_who(db, v)? {
                Some(w) => Some(w),
                None => crate::names::change_who(db, change)?,
            },
            None => crate::names::change_who(db, change)?,
        };
        map.insert(
            "who".to_string(),
            who.map(|w| w.to_json()).unwrap_or(Value::Null),
        );
    }
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, ?2, ?3, ?4)",
        params![now(), kind, change, data.to_string()],
    )?;
    Ok(db.last_insert_rowid())
}

pub(crate) fn meta_get(db: &Connection, key: &str) -> Result<Option<String>> {
    one(db, "SELECT value FROM meta WHERE key=?1", [key])
}

pub(crate) fn meta_set(db: &Connection, key: &str, value: &str) -> Result<()> {
    let sql = "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2";
    db.prepare_cached(sql)?.execute([key, value])?;
    Ok(())
}

/// Set a value where there is none yet. Says whether it did.
pub(crate) fn meta_new(db: &Connection, key: &str, value: &str) -> Result<bool> {
    let sql = "INSERT OR IGNORE INTO meta(key, value) VALUES(?1, ?2)";
    Ok(db.execute(sql, [key, value])? > 0)
}

/// Single SQL predicate for an unreverted ("live") landing row aliased as `l`.
/// Used via `concat!` across `dropped`, `merges`, `publish`, `queue`, and
/// `store::db` so every query stays static for `prepare_cached` and shares one definition.
macro_rules! live_landing {
    () => {
        "NOT EXISTS(SELECT 1 FROM reverted r WHERE r.landing=l.main_commit)"
    };
}
pub(crate) use live_landing;

/// Whether `commit` is recorded as a landing on main (whether live or already reverted).
pub(crate) fn has_landing(db: &Connection, commit: &str) -> Result<bool> {
    Ok(one::<i64>(db, "SELECT 1 FROM landings WHERE main_commit=?1", [commit])?.is_some())
}

/// Whether `commit` is recorded as a landing on main that has not been reverted.
pub(crate) fn is_live_landing(db: &Connection, commit: &str) -> Result<bool> {
    let sql = concat!(
        "SELECT 1 FROM landings l WHERE l.main_commit=?1 AND ",
        live_landing!()
    );
    Ok(one::<i64>(db, sql, [commit])?.is_some())
}

/// Subset of `heads` that match `versions.head` of at least one live
/// (unreverted) landing on main. Read-only.
pub(crate) fn live_landed_heads(
    db: &Connection,
    heads: &[&str],
) -> Result<std::collections::HashSet<String>> {
    let mut found = std::collections::HashSet::new();
    for chunk in heads.chunks(200) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT DISTINCT v.head FROM landings l \
             JOIN versions v ON v.commit_sha=l.version \
             WHERE v.head IN ({marks}) AND {}",
            live_landing!()
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter().copied()), |r| {
            r.get::<_, String>(0)
        })?;
        for row in rows {
            found.insert(row?);
        }
    }
    Ok(found)
}

/// Inside a write transaction that makes the recorded conflicts out of date:
/// note that they have to be worked out again, for one change or (with an
/// empty id) for all. The note stays until that has been done, so a process
/// that dies in between leaves the work to whoever comes next.
pub(crate) fn mark_stale(db: &Connection, change: &str) -> Result<()> {
    db.execute("INSERT INTO stale(change_id) VALUES(?1)", [change])?;
    Ok(())
}

/// A directory as git printed it. Paths travel as text here, so one that text
/// cannot carry (a line break in it, or bytes that are not UTF-8) is refused
/// rather than half understood.
pub fn usable_dir(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    if text.contains('\n') || (text.contains('\u{FFFD}') && !path.is_dir()) {
        let shown = text.escape_debug();
        let text = format!("aigit 现在不支持这样的路径（带换行，或者不是 UTF-8）：{shown}");
        return err("path", text);
    }
    Ok(path)
}

/// A file to take a lock on, made if missing; not taken yet.
pub fn lock_at(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.create(true).write(true).truncate(false).open(path)
}

/// Take a lock if it is free. `false`: someone else holds it.
pub fn try_take(lock: &std::fs::File) -> Result<bool> {
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Test hook: exit abruptly at a named point when `AIGIT_FAILPOINT` names it.
pub fn failpoint(name: &str) {
    if std::env::var("AIGIT_FAILPOINT").is_ok_and(|v| v == name) {
        std::process::exit(86);
    }
}

/// Test hook: stop at a named point until the test says go, so that it can
/// put something of its own between two steps. `AIGIT_TEST_PAUSE` is
/// `<point>=<directory>`: the file `reached` appears there, and `go` is waited
/// for (and taken away, so the same point stops again next time).
pub fn test_pause(point: &str) {
    let Ok(spec) = std::env::var("AIGIT_TEST_PAUSE") else {
        return;
    };
    let Some((name, dir)) = spec.split_once('=') else {
        return;
    };
    if name != point {
        return;
    }
    let dir = Path::new(dir);
    let _ = std::fs::write(dir.join("reached"), "");
    let until = Instant::now() + Duration::from_secs(30);
    while std::fs::remove_file(dir.join("go")).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}
