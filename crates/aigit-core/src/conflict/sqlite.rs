use super::announce;
use super::apply::{ExistingRow, Found};
use crate::error::Result;
use crate::store::{Connection, column, now, rows};
use rusqlite::params;
use serde_json::{Value, json};

/// Drop conflicts that involve a change which is no longer open.
pub(crate) fn purge(db: &Connection) -> Result<()> {
    let open = "(SELECT id FROM changes WHERE state='open')";
    let sql =
        format!("SELECT a, b FROM conflicts WHERE a NOT IN {open} OR (b<>'' AND b NOT IN {open})");
    for (a, b) in rows::<(String, String)>(db, &sql, [])? {
        db.execute("DELETE FROM conflicts WHERE a=?1 AND b=?2", [&a, &b])?;
        announce(db, "conflict_cleared", &a, &b, &[])?;
    }
    Ok(())
}

/// The same current view for detail and counts. With unfinished work, a
/// new version may have arrived without a matching comparison. A full
/// invalidation (main or rules) retires all rows until the writeback.
pub(crate) const CURRENT: &str = "(SELECT * FROM conflicts x
    WHERE x.a_version<>'' AND ((SELECT MAX(id) FROM stale) IS NULL OR (
        NOT EXISTS (SELECT 1 FROM stale WHERE change_id='')
        AND x.a_version=(SELECT commit_sha FROM versions WHERE change_id=x.a ORDER BY seq DESC LIMIT 1)
        AND (x.b='' OR x.b_version=(SELECT commit_sha FROM versions WHERE change_id=x.b ORDER BY seq DESC LIMIT 1))
    )))";

/// Current conflicts of one change, for display.
pub(crate) fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT CASE WHEN x.a=?1 THEN x.b ELSE x.a END, x.paths, x.since,
                      c.title, c.name, v.name, v.email, v.machine, v.machine_id, v.agent
               FROM {CURRENT} x
               LEFT JOIN changes c ON c.id = CASE WHEN x.a=?1 THEN x.b ELSE x.a END
               LEFT JOIN versions v ON v.change_id = c.id
                 AND v.seq = (SELECT MAX(seq) FROM versions WHERE change_id = c.id)
               WHERE x.a=?1 OR x.b=?1
               ORDER BY x.since"
    );
    type Row = (
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut out = vec![];
    for (other, paths, since, title, name, v_name, v_email, v_mach, v_mid, v_agent) in
        rows::<Row>(db, &sql, [change])?
    {
        let paths: Value = serde_json::from_str(&paths)?;
        if other.is_empty() {
            out.push(json!({"with": null, "with_who": null, "paths": paths, "since": since}));
        } else {
            let who = name.as_ref().map(|fallback| {
                crate::names::who_or_name((v_name, v_email, v_mach, v_mid, v_agent), fallback)
            });
            let shown_name = who
                .as_ref()
                .map(|w| w.name.clone())
                .or(name)
                .unwrap_or_default();
            let who_json = who.map(|w| w.to_json());
            // `who` is the other change's author, as it has always been
            // here; `with_who` is the same, under the name events give it.
            out.push(json!({
                "with": other, "title": title.unwrap_or_default(), "name": shown_name,
                "who": who_json.clone(), "with_who": who_json, "paths": paths, "since": since,
            }));
        }
    }
    Ok(out)
}

pub(super) fn existing(db: &Connection, scopes: &[String]) -> Result<Vec<ExistingRow>> {
    let existing: Vec<ExistingRow> = if scopes.len() == 1 {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts WHERE a=?1 OR b=?1",
            [&scopes[0]],
        )?
    } else {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts",
            [],
        )?
    };
    Ok(existing)
}

pub(super) fn save(db: &Connection, f: &Found, paths: &str, insert: bool) -> Result<()> {
    if insert {
        db.prepare_cached(
            "INSERT INTO conflicts(a, b, a_version, b_version, paths, since)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![f.a, f.b, f.a_version, f.b_version, paths, now()])?;
    } else {
        db.prepare_cached(
            "UPDATE conflicts SET a_version=?3, b_version=?4, paths=?5
                         WHERE a=?1 AND b=?2",
        )?
        .execute(params![f.a, f.b, f.a_version, f.b_version, paths])?;
    }
    Ok(())
}
pub(super) fn hide(db: &Connection, a: &str, b: &str) -> Result<()> {
    db.prepare_cached("UPDATE conflicts SET a_version='' WHERE a=?1 AND b=?2")?
        .execute([a, b])?;
    Ok(())
}
pub(super) fn remove(db: &Connection, a: &str, b: &str) -> Result<()> {
    db.prepare_cached("DELETE FROM conflicts WHERE a=?1 AND b=?2")?
        .execute([a, b])?;
    Ok(())
}

pub(super) fn generation(db: &Connection) -> Result<i64> {
    let owed: i64 = db.query_row("SELECT COALESCE(MAX(id), 0) FROM stale", [], |r| r.get(0))?;
    Ok(owed)
}

pub(super) fn consume(db: &Connection, owed: i64, scopes: &[String]) -> Result<usize> {
    let mut removed = 0;
    if scopes.is_empty() {
        removed = db.execute("DELETE FROM stale WHERE id<=?1", [owed])?;
    } else {
        let mut stmt = db.prepare_cached("DELETE FROM stale WHERE id<=?1 AND change_id=?2")?;
        for change in scopes {
            removed += stmt.execute(params![owed, change])?;
        }
    }
    Ok(removed)
}

pub(super) fn pending(db: &Connection) -> Result<Vec<String>> {
    let owed = column::<String>(db, "SELECT DISTINCT change_id FROM stale", [])?;
    Ok(owed)
}
