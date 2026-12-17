//! Version and change index operations.
use super::{PreparedPublish, VersionSnap};
use crate::error::{Result, err};
use crate::store::{Connection, event, now, one, row, rows};
use rusqlite::{Row, params};
use serde_json::{Value, json};

const VERSION_SNAP: &str =
    "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v";

impl TryFrom<&Row<'_>> for VersionSnap {
    type Error = rusqlite::Error;
    fn try_from(r: &Row) -> rusqlite::Result<VersionSnap> {
        let (change, version, seq, tree, base) = r.try_into()?;
        Ok(VersionSnap {
            change,
            version,
            seq,
            tree,
            base,
        })
    }
}

/// The newest version of one change.
pub(crate) fn latest_version(db: &Connection, change: &str) -> Result<Option<VersionSnap>> {
    let sql = format!("{VERSION_SNAP} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    row(db, &sql, [change])
}

/// The newest version of every open change.
pub(crate) fn latest_open(db: &Connection) -> Result<Vec<VersionSnap>> {
    let sql = format!(
        "{VERSION_SNAP} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id"
    );
    rows(db, &sql, [])
}

pub(crate) fn reopen(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
             WHERE id=?1 AND state='closed' AND close_reason='landed'",
        [id],
    )? > 0)
}

pub(crate) fn change_state(db: &Connection, change: &str) -> Result<Option<String>> {
    one(db, "SELECT state FROM changes WHERE id=?1", [change])
}

pub(crate) fn version_owner(db: &Connection, version: &str) -> Result<Option<(String, i64)>> {
    row(
        db,
        "SELECT change_id, seq FROM versions WHERE commit_sha=?1",
        [version],
    )
}

pub(super) fn update_head(db: &Connection, commit: &str, change: &str, head: &str) -> Result<()> {
    db.execute(
        "UPDATE versions SET head=?2 WHERE commit_sha=?1 AND change_id=?3
                 AND seq=(SELECT MAX(seq) FROM versions WHERE change_id=?3)",
        params![commit, head, change],
    )?;
    Ok(())
}

pub(super) fn insert_version(
    db: &Connection,
    p: &PreparedPublish,
    seq: i64,
    now_ts: i64,
) -> Result<()> {
    let change = &p.change;
    db.execute(
        "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent, head)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            p.commit,
            change,
            seq,
            p.tree,
            p.base,
            p.who.name,
            p.who.email,
            p.subject,
            p.labels,
            now_ts,
            p.who.machine,
            p.who.machine_id,
            p.who.agent,
            p.head,
        ],
    )?;
    Ok(())
}

pub(super) fn upsert_change_for_publish(
    db: &Connection,
    p: &PreparedPublish,
    who_json: &Value,
    now_ts: i64,
) -> Result<()> {
    let change = p.change.as_str();
    let state = change_state(db, change)?;
    let dir_field = |k: &str| {
        p.dir
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_str)
    };
    match state.as_deref() {
        None => {
            let shown_title = p.title.as_deref().unwrap_or(&p.subject);
            let (origin_time, attached) = if p.dir.is_some() {
                (Some(now_ts), 1i64)
            } else {
                (None, 0i64)
            };
            db.execute(
                "INSERT INTO changes(id, title, name, created, time, machine, path, dir_id, git_dir, attached)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    change,
                    shown_title,
                    p.who.name,
                    now_ts,
                    origin_time,
                    dir_field("machine"),
                    dir_field("path"),
                    dir_field("id"),
                    dir_field("git_dir"),
                    attached,
                ],
            )?;
            event(
                db,
                "opened",
                Some(change),
                json!({"title": shown_title, "name": p.who.name, "who": who_json}),
            )?;
        }
        Some("open") => {
            let new_title = p.title.as_deref().filter(|t| !t.is_empty());
            if p.dir.is_some() {
                db.prepare_cached(
                    "UPDATE changes
                     SET title=COALESCE(?2, title), name=?3,
                         time=?4, machine=?5, path=?6, dir_id=?7, git_dir=?8, attached=1
                     WHERE id=?1",
                )?
                .execute(params![
                    change,
                    new_title,
                    p.who.name.as_str(),
                    now_ts,
                    dir_field("machine"),
                    dir_field("path"),
                    dir_field("id"),
                    dir_field("git_dir"),
                ])?;
            } else if let Some(t) = new_title {
                db.execute(
                    "UPDATE changes SET title=?2, name=?3 WHERE id=?1",
                    [change, t, p.who.name.as_str()],
                )?;
            } else {
                db.execute(
                    "UPDATE changes SET name=?2 WHERE id=?1",
                    [change, p.who.name.as_str()],
                )?;
            }
        }
        Some(_) => return err("closed", "这个改动已经关闭，不能再发布版本"),
    }
    Ok(())
}

/// Record where `change` was last published from (`dir` of `publish`), and that
/// the directory there is at work on it (`attached`) until closed (`commit_close`).
pub(super) fn note_origin(db: &Connection, change: &str, dir: Option<&Value>) -> Result<()> {
    let Some(dir) = dir else {
        return Ok(());
    };
    let field = |k: &str| dir.get(k).and_then(Value::as_str);
    db.prepare_cached(
        "UPDATE changes
         SET time=?2, machine=?3, path=?4, dir_id=?5, git_dir=?6, attached=1
         WHERE id=?1",
    )?
    .execute(params![
        change,
        now(),
        field("machine"),
        field("path"),
        field("id"),
        field("git_dir"),
    ])?;
    Ok(())
}

pub(super) fn close(db: &Connection, change: &str, reason: &str) -> Result<bool> {
    let n = db.execute(
        "UPDATE changes SET state='closed', closed=?2, close_reason=?3, attached=0 WHERE id=?1 AND state='open'",
        params![change, now(), reason],
    )?;
    if n == 0 {
        // Idempotent cleanup: ensure an already-closed change never stays attached.
        db.execute(
            "UPDATE changes SET attached=0 WHERE id=?1 AND state<>'open' AND attached<>0",
            [change],
        )?;
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn active_land_ids(db: &Connection, change: &str) -> Result<Vec<i64>> {
    let active: Vec<i64> = crate::store::column(
        db,
        "SELECT id FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [change],
    )?;
    Ok(active)
}

pub(super) fn prefixes(db: &Connection, lower: String, upper: String) -> Result<Vec<String>> {
    crate::store::column(
        db,
        "SELECT id FROM changes WHERE id>=?1 AND id<?2 ORDER BY id LIMIT 11",
        [lower, upper],
    )
}
