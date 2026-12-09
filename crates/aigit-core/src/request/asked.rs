//! Which queue entry each request that asks the queue for something got
//! (`enqueue`, `revert`): kept for good, not 7 days like other answers.
//!
//! A request that finds what it asks for already in line is told that
//! entry, and the entry keeps the number of the request that put it there
//! (`queue.request_id`). The others that got it are written down here too,
//! so whoever sent one learns, however late, and whatever became of the
//! entry since, what it got: sending it again gets the same entry
//! (`lookup`), asking by its number finds it (`entry` with `request_id`),
//! and a cancel can say it is for what that request asked for and nothing
//! put in its place since (`cancel` with `if_request`).
use crate::error::{Error, Result, err};
use crate::queue;
use crate::store::row;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Whether `op` asks the queue for an entry.
pub(super) fn queues(op: &str) -> bool {
    matches!(op, "enqueue" | "revert")
}

/// Inside the write that answered request `id` (with content `digest`):
/// the entry and version it got.
pub(super) fn note(db: &Connection, id: &str, digest: &str, answer: &Value) -> Result<()> {
    let (Some(entry), Some(version)) = (answer["entry"].as_i64(), answer["version"].as_str())
    else {
        return Ok(());
    };
    db.prepare_cached(
        "INSERT OR IGNORE INTO asked(request_id, entry, version, digest) VALUES(?1, ?2, ?3, ?4)",
    )?
    .execute(params![id, entry, version, digest])?;
    Ok(())
}

/// The entry request `id` got, as it is now; `None` when it got none.
/// Refused when `id` was used for a request of other content, or the record
/// is from before contents were kept (it cannot be told whether it is the same).
pub(super) fn lookup(db: &Connection, id: &str, digest: &str) -> Result<Option<Value>> {
    let sql = "SELECT entry, digest FROM asked WHERE request_id=?1";
    let Some((entry, previous)) = row::<(i64, String)>(db, sql, [id])? else {
        return Ok(None);
    };
    if previous.is_empty() {
        return err(
            "request_unknown",
            format!("旧记录没有保存请求号 {id} 的内容，无法核对"),
        );
    }
    if previous != digest {
        return err(
            "request_reused",
            format!("请求号 {id} 已用于内容不同的请求"),
        );
    }
    queue::entry_json(db, entry)
}

/// The entry request `id` got, as it is now (`entry` with `request_id`).
pub(super) fn entry_of(db: &Connection, id: &str) -> Result<Value> {
    let sql = "SELECT entry FROM asked WHERE request_id=?1";
    let entry = row::<(i64,)>(db, sql, [id])?.map(|(e,)| e);
    let missing = || Error::new("not_found", format!("请求号 {id} 没有排过队"));
    let entry = entry.ok_or_else(missing)?;
    queue::entry_json(db, entry)?.ok_or_else(missing)
}

/// Inside a cancel of `entry` said to be for what request `id` asked for:
/// refused when that request did not get this entry, or the entry has had
/// another version put in its place since.
pub(super) fn check_cancel(db: &Connection, entry: i64, id: &str) -> Result<()> {
    let sql = "SELECT entry, version FROM asked WHERE request_id=?1";
    let got: Option<(i64, String)> = row(db, sql, [id])?;
    let sql = "SELECT version, request_id FROM queue WHERE id=?1";
    let now: Option<(String, Option<String>)> = row(db, sql, [entry])?;
    let text = match (&got, &now) {
        (Some((e, asked)), Some((version, _))) if *e == entry && asked == version => {
            return Ok(());
        }
        (Some((e, _)), _) if *e == entry => format!(
            "第 {entry} 号已经换成了别的请求要落的版本，不是请求号 {id} 要落的那一版，不取消"
        ),
        _ => format!("第 {entry} 号不是请求号 {id} 排的，不取消"),
    };
    let (version, request_id) = now.unzip();
    let data = json!({"entry": entry, "version": version, "request_id": request_id.flatten()});
    Err(Error::new("replaced", text).with(data))
}
