//! Low-level SQLite helpers shared across the kernel.
use crate::error::Result;
use crate::platform::now;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde_json::Value;

/// FNV-1a: a stable hash, the same in every build.
pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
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
        let mut who = match version {
            Some(v) => crate::names::version_who(db, v)?,
            None => None,
        };
        if who.is_none() {
            who = crate::names::change_who(db, change)?;
        }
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
/// Used via `concat!` across `merges`, `publish`, `queue`, and `store::db` so
/// every query stays static for `prepare_cached` and shares one definition.
macro_rules! live_landing {
    () => {
        "NOT EXISTS(SELECT 1 FROM reverted r WHERE r.landing=l.main_commit)"
    };
}
pub(crate) use live_landing;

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
