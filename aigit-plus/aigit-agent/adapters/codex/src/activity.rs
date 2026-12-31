//! Answer a scoped session query without loading names, messages or model catalogs.
use super::{ended, history};
use aigit_host_kit::{frame, recent::seconds};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Request {
    dirs: BTreeMap<PathBuf, i64>,
    received: BTreeSet<String>,
}

pub(super) fn read() -> Result<Value, String> {
    let request: Request = frame::read_line(&mut io::stdin().lock(), "读取会话范围")?;
    let home = history::resolve_home()?;
    let mut sessions = BTreeMap::new();
    for path in history::state_paths(&home) {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
        collect(&db, &request, &mut sessions).map_err(|e| e.to_string())?;
    }
    let mut sessions: Vec<_> = sessions.into_values().collect();
    // The short status display has room for only a few alarms per directory.
    sessions.sort_by_key(|row| std::cmp::Reverse(row["updated_at"].as_i64()));
    Ok(json!({"version":1,"id":"codex","session_activity":true,"sessions":sessions}))
}

fn collect(
    db: &Connection,
    request: &Request,
    sessions: &mut BTreeMap<String, Value>,
) -> rusqlite::Result<()> {
    let dirs = &request.dirs;
    let Some(since) = dirs.values().min() else {
        return Ok(());
    };
    let mut query = db.prepare(
        "SELECT id, cwd, updated_at, rollout_path FROM threads
         WHERE archived = 0 AND updated_at >= ?1
           AND CASE WHEN json_valid(source) THEN json_type(source, '$.subagent') IS NULL ELSE 1 END
           AND EXISTS (SELECT 1 FROM json_each(?2) AS dir
                       WHERE updated_at >= dir.value AND (cwd = dir.key OR instr(cwd, dir.key || ?3) = 1))",
    )?;
    let mut rows = query.query(params![
        since,
        json!(dirs).to_string(),
        std::path::MAIN_SEPARATOR_STR
    ])?;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, String>(0)?;
        if request.received.contains(&id) {
            continue;
        }
        let cwd = row.get::<_, String>(1)?;
        let Some((dir, since)) = Path::new(&cwd)
            .ancestors()
            .find_map(|p| dirs.get_key_value(p))
        else {
            continue;
        };
        let at = row.get::<_, i64>(2)?;
        if at < *since {
            continue;
        }
        let path = row.get::<_, String>(3)?;
        if let Some((activity, at)) = evidence(Path::new(&path), &id, *since, at) {
            sessions.insert(
                id.clone(),
                json!({"session":id,"dir":dir,"updated_at":at,"activity":activity}),
            );
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Record {
    #[serde(default)]
    timestamp: Value,
    #[serde(rename = "type")]
    kind: String,
    payload: Event,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    thread_id: Option<String>,
    success: Option<bool>,
    item: Option<Item>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    status: Option<String>,
}

fn evidence(path: &Path, id: &str, since: i64, updated: i64) -> Option<(&'static str, i64)> {
    let mut found = None;
    ended::lines_from_end(path, |line| {
        let Ok(record) = serde_json::from_slice::<Record>(line) else {
            return true;
        };
        let e = record.payload;
        if record.kind != "event_msg" || e.thread_id.as_deref().is_some_and(|t| t != id) {
            return true;
        }
        let at = seconds(&record.timestamp).unwrap_or(updated);
        if at < since {
            return false;
        }
        let activity = match e.kind.as_str() {
            "task_complete" => Some("turn_complete"),
            "patch_apply_end" if e.success == Some(true) => Some("file_change"),
            "item_completed"
                if e.item.is_some_and(|item| {
                    item.kind == "FileChange" && item.status.as_deref() == Some("completed")
                }) =>
            {
                Some("file_change")
            }
            _ => None,
        };
        found = activity.map(|kind| (kind, at));
        found.is_none()
    })
    .ok()?;
    found
}
