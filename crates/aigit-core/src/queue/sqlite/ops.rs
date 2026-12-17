use super::{ActiveLand, LandMatch, NewEntry, TerminalRow};
use crate::error::Result;
use crate::store::{Connection, now, one, row, rows};
use rusqlite::params;

pub(in crate::queue) fn terminal(
    db: &Connection,
    request: LandMatch<'_>,
    main: &str,
) -> Result<Vec<TerminalRow>> {
    let query = |filter: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<TerminalRow>> {
        let sql = format!(
            "SELECT id, outcome, reason, detail FROM queue WHERE {filter}
         AND (outcome='noop' OR (outcome='rejected' AND reason IN ('conflict','hook')))
         ORDER BY id DESC"
        );
        rows(db, &sql, args)
    };
    match request {
        LandMatch::Land { change, version } => query(
            "kind='land' AND change_id=?1 AND version=?2 AND main_at=?3",
            params![change, version, main],
        ),
        LandMatch::Revert { landing } => query(
            "kind='revert' AND reverts=?1 AND main_at=?2",
            params![landing, main],
        ),
        LandMatch::Rollback { target, upto } => query(
            "kind='rollback' AND target=?1 AND upto=?2 AND main_at=?2",
            params![target, upto],
        ),
    }
}

pub(in crate::queue) fn head(db: &Connection, version: &str) -> Result<Option<String>> {
    let head = one::<Option<String>>(
        db,
        "SELECT head FROM versions WHERE commit_sha=?1",
        [version],
    )?
    .flatten();
    Ok(head)
}
pub(in crate::queue) fn active_land(db: &Connection, change: &str) -> Result<Vec<ActiveLand>> {
    let active: Vec<(i64, String, Option<String>)> = rows(
        db,
        "SELECT id, version, candidate FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [change],
    )?;
    Ok(active)
}
pub(in crate::queue) fn replace(
    db: &Connection,
    id: i64,
    version: &str,
    message: &str,
    files: i64,
) -> Result<()> {
    db.execute(
        "UPDATE queue
                 SET version=?2, message=?3, files=?4, candidate=NULL, main_at=NULL
                 WHERE id=?1 AND outcome IS NULL",
        params![id, version, message, files],
    )?;
    Ok(())
}

pub(in crate::queue) fn cancel_fields(
    db: &Connection,
    id: i64,
) -> Result<Option<(String, String, Option<String>)>> {
    row(
        db,
        "SELECT kind, version, outcome FROM queue WHERE id=?1",
        [id],
    )
}

pub(in crate::queue) fn insert(db: &Connection, entry: NewEntry<'_>) -> Result<i64> {
    let NewEntry {
        request,
        change,
        version,
        message,
        files,
        who,
    } = entry;
    match request {
        LandMatch::Land { .. } => {
            db.execute(
                "INSERT INTO queue(kind, change_id, version, message, files, enqueued)
             VALUES('land', ?1, ?2, ?3, ?4, ?5)",
                params![change, version, message, files, now()],
            )?;
        }
        LandMatch::Revert { landing } => {
            db.execute(
            "INSERT INTO queue(kind, change_id, version, reverts, who, message, files, enqueued)
             VALUES('revert', ?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![change, version, landing, who, message, now()],
        )?;
        }
        LandMatch::Rollback { target, upto } => {
            db.execute(
            "INSERT INTO queue(kind, change_id, version, target, upto, who, message, files, enqueued)
             VALUES('rollback', '', '', ?1, ?2, ?3, ?4, 0, ?5)",
            params![target, upto, who, message, now()],
        )?;
        }
    }
    Ok(db.last_insert_rowid())
}

pub(in crate::queue) fn newer(
    db: &Connection,
    change: &str,
    but: Option<i64>,
    seq: i64,
) -> Result<Option<(i64, String)>> {
    let sql = "SELECT q.id, q.version FROM queue q JOIN versions v ON v.commit_sha=q.version
               WHERE q.change_id=?1 AND q.id<>?2 AND v.seq>?3
                 AND q.outcome IS NULL AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1";
    let but = but.unwrap_or(0);
    row(db, sql, params![change, but, seq])
}

/// The `queue` entry whose landing is `main_commit`, if a queue entry made it
/// (an entry settled by an earlier, since reverted landing does not count).
pub(crate) fn landed_entry_id(
    db: &Connection,
    change: &str,
    main_commit: &str,
) -> Result<Option<i64>> {
    one(
        db,
        "SELECT id FROM queue
         WHERE change_id=?1 AND candidate=?2 AND kind='land' AND outcome='landed'
         ORDER BY id DESC LIMIT 1",
        [change, main_commit],
    )
}

pub(in crate::queue) fn issued(
    db: &Connection,
    candidate: &str,
    change: Option<&str>,
) -> Result<bool> {
    let issued = one::<i64>(
        db,
        "SELECT 1 FROM queue WHERE candidate=?1
             UNION ALL SELECT 1 FROM events WHERE change_id IS ?2 AND kind='candidate'
             AND json_extract(data,'$.candidate')=?1 LIMIT 1",
        params![candidate, change],
    )?;
    Ok(issued.is_some())
}
