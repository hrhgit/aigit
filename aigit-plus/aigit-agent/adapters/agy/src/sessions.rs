//! Read Antigravity's durable conversation index for message delivery.

use aigit_host_kit::contract::CONTRACT_VERSION;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Session {
    pub session: String,
    pub dir: String,
    pub updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

pub(crate) fn response() -> Result<Value, String> {
    Ok(json!({"version": CONTRACT_VERSION, "id": "agy", "sessions": read_default()?}))
}

fn read_default() -> Result<Vec<Session>, String> {
    let home = aigit_plugin_kit::platform::home_dir().ok_or("无法确定用户主目录")?;
    read_indexes(&home.join(".gemini"))
}

fn read_indexes(gemini_dir: &Path) -> Result<Vec<Session>, String> {
    let mut sessions = Vec::new();
    for app in ["antigravity", "antigravity-cli"] {
        sessions.extend(read_db(
            &gemini_dir.join(app).join("conversation_summaries.db"),
        )?);
    }
    sessions.sort_by(|a, b| {
        (&a.session, &a.dir)
            .cmp(&(&b.session, &b.dir))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.title.is_some().cmp(&a.title.is_some()))
    });
    sessions.dedup_by(|a, b| a.session == b.session && a.dir == b.dir);
    Ok(sessions)
}

fn read_db(path: &Path) -> Result<Vec<Session>, String> {
    let db_error = |error| format!("读取 Antigravity 会话索引失败：{error}");
    match fs::metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(db_error(error.to_string())),
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| db_error(error.to_string()))?;
    let mut query = conn
        .prepare(
            "SELECT conversation_id, workspace_uris, unixepoch(last_modified_time), title \
             FROM conversation_summaries",
        )
        .map_err(|error| db_error(error.to_string()))?;
    let rows = query
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let workspace: String = row.get(1)?;
            let updated: Option<i64> = row.get(2)?;
            let title: Option<String> = row.get(3)?;
            Ok((id, workspace, updated.filter(|time| *time > 0), title))
        })
        .map_err(|error| db_error(error.to_string()))?;
    let mut sessions = Vec::new();
    for row in rows {
        let (id, workspace, updated_at, title) =
            row.map_err(|error| db_error(error.to_string()))?;
        let title = title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty());
        let paths: Vec<String> =
            serde_json::from_str(&workspace).map_err(|error| db_error(error.to_string()))?;
        for dir in paths.iter().filter_map(|uri| file_path(uri, cfg!(windows))) {
            sessions.push(Session {
                session: id.clone(),
                dir,
                updated_at,
                title: title.map(str::to_owned),
            });
        }
    }
    Ok(sessions)
}

fn file_path(uri: &str, windows: bool) -> Option<String> {
    let value = uri.strip_prefix("file://")?;
    // Workspace URIs from Antigravity are local file URIs. Keep decoding small
    // and deterministic, while leaving non-ASCII UTF-8 bytes intact.
    let mut output = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            output.push(high << 4 | low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    let path = String::from_utf8(output).ok()?;
    let path = match path.strip_prefix("localhost/") {
        Some(local) => format!("/{local}"),
        None => path,
    };
    if let Some(local) = path.strip_prefix('/') {
        return Some(if windows && local.as_bytes().get(1) == Some(&b':') {
            local.to_owned()
        } else {
            path
        });
    }
    (windows && path.contains('/')).then(|| format!("//{path}"))
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    #[test]
    fn reads_all_saved_conversations_without_content() {
        let home = tempdir().unwrap();
        let dir = home.path().join("antigravity");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("conversation_summaries.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id text, workspace_uris text, last_modified_time datetime, title text, preview text);
             INSERT INTO conversation_summaries VALUES
                ('saved','[\"file:///tmp/a%20b\",\"file:///srv/aigit\"]','2026-01-02 03:04:05+00:00','  Plan release  ','private preview'),
                ('untitled','[\"file:///srv/aigit\"]','2026-01-03 03:04:05+00:00','  ','private preview');",
        )
        .unwrap();
        drop(conn);
        let cli = home.path().join("antigravity-cli");
        fs::create_dir(&cli).unwrap();
        fs::copy(path, cli.join("conversation_summaries.db")).unwrap();
        let sessions = read_indexes(home.path()).unwrap();
        assert_eq!(sessions.len(), 3);
        assert_eq!(sessions[0].session, "saved");
        assert_eq!(sessions[0].dir, "/srv/aigit");
        assert_eq!(sessions[1].dir, "/tmp/a b");
        assert_eq!(sessions[1].updated_at, Some(1767323045));
        assert_eq!(sessions[0].title.as_deref(), Some("Plan release"));
        assert_eq!(sessions[1].title.as_deref(), Some("Plan release"));
        assert_eq!(sessions[2].title, None);
        assert!(
            !serde_json::to_string(&sessions)
                .unwrap()
                .contains("private")
        );
    }

    #[test]
    fn decodes_local_and_windows_workspace_uris() {
        assert_eq!(
            file_path("file://localhost/tmp/a", false).as_deref(),
            Some("/tmp/a")
        );
        assert_eq!(
            file_path("file:///tmp/%E4%B8%AD", false).as_deref(),
            Some("/tmp/中")
        );
        assert_eq!(
            file_path("file:///d%3A/work", true).as_deref(),
            Some("d:/work")
        );
        assert_eq!(
            file_path("file://wsl.localhost/Ubuntu/srv/aigit", true).as_deref(),
            Some("//wsl.localhost/Ubuntu/srv/aigit")
        );
        assert_eq!(file_path("https://example.test/work", true), None);
    }
}
