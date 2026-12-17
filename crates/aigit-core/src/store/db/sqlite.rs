use crate::error::Result;
use crate::store::Connection;
use rusqlite::{OptionalExtension, Params, Row, params};
use serde_json::Value;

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

pub(crate) fn append_event(
    db: &Connection,
    time: i64,
    kind: &str,
    change: Option<&str>,
    data: &Value,
) -> Result<i64> {
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, ?2, ?3, ?4)",
        params![time, kind, change, data.to_string()],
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

/// Inside a write transaction that makes the recorded conflicts out of date:
/// note that they have to be worked out again, for one change or (with an
/// empty id) for all. The note stays until that has been done, so a process
/// that dies in between leaves the work to whoever comes next.
pub(crate) fn mark_stale(db: &Connection, change: &str) -> Result<()> {
    db.execute("INSERT INTO stale(change_id) VALUES(?1)", [change])?;
    Ok(())
}
