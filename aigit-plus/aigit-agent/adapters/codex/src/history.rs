//! Read the local Codex thread index without starting Codex.
//!
//! The state database and legacy session index supply persisted thread names.
//! Rollout headers supplement threads missing from the database.

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const VERSION: u32 = 1;
const MAX_HEADER_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SessionRecord {
    session: String,
    dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    updated_at: Option<i64>,
    ended_at: Option<i64>,
    archived: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct SessionResponse {
    version: u32,
    id: &'static str,
    session_queue: bool,
    session_steer: bool,
    sessions: Vec<SessionRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<Value>,
}

pub(super) fn response() -> Result<SessionResponse, String> {
    let home = resolve_home()?;
    let roots = scope_roots()?;
    let sessions = read_sessions(&home, &roots);
    Ok(SessionResponse {
        version: VERSION,
        id: "codex",
        session_queue: true,
        session_steer: true,
        sessions: sessions.into_values().collect(),
        capabilities: read_capabilities(&home),
    })
}

fn read_capabilities(home: &Path) -> Option<Value> {
    let catalog = ["magpie-desktop-models.json", "models_cache.json"]
        .iter()
        .map(|name| home.join(name))
        .find_map(|path| {
            let bytes = fs::read(path).ok()?;
            serde_json::from_slice::<Value>(&bytes).ok()
        })?;
    let mut models = Vec::new();
    let mut efforts = std::collections::BTreeSet::new();
    for model in catalog["models"].as_array()? {
        let Some(slug) = model["slug"].as_str().filter(|slug| !slug.is_empty()) else {
            continue;
        };
        models.push(slug.to_owned());
        if let Some(levels) = model["supported_reasoning_levels"].as_array() {
            efforts.extend(
                levels
                    .iter()
                    .filter_map(|level| level["effort"].as_str())
                    .filter(|effort| !effort.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    if models.is_empty() && efforts.is_empty() {
        return None;
    }
    models.sort();
    models.dedup();
    let mut reasoning_efforts = Vec::new();
    for effort in ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"] {
        if efforts.remove(effort) {
            reasoning_efforts.push(effort.to_owned());
        }
    }
    reasoning_efforts.extend(efforts);
    Some(json!({
        "models": models,
        "reasoning_efforts": reasoning_efforts,
    }))
}

fn read_capabilities(home: &Path) -> Option<Value> {
    let catalog = ["magpie-desktop-models.json", "models_cache.json"]
        .iter()
        .map(|name| home.join(name))
        .find_map(|path| {
            let bytes = fs::read(path).ok()?;
            serde_json::from_slice::<Value>(&bytes).ok()
        })?;
    let mut models = Vec::new();
    let mut efforts = std::collections::BTreeSet::new();
    for model in catalog["models"].as_array()? {
        let Some(slug) = model["slug"].as_str().filter(|slug| !slug.is_empty()) else {
            continue;
        };
        models.push(slug.to_owned());
        if let Some(levels) = model["supported_reasoning_levels"].as_array() {
            efforts.extend(
                levels
                    .iter()
                    .filter_map(|level| level["effort"].as_str())
                    .filter(|effort| !effort.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    if models.is_empty() && efforts.is_empty() {
        return None;
    }
    models.sort();
    models.dedup();
    Some(json!({
        "models": models,
        "reasoning_efforts": efforts.into_iter().collect::<Vec<_>>(),
    }))
}

fn read_sessions(home: &Path, roots: &[PathBuf]) -> BTreeMap<String, SessionRecord> {
    let mut sessions = BTreeMap::new();
    read_state_databases(home, roots, &mut sessions);
    if std::env::var_os("AIGIT_SESSION_INDEX_ONLY").is_none() {
        read_rollout_headers(home, roots, &mut sessions);
    }
    let legacy_names = read_legacy_names(home);
    for (id, session) in &mut sessions {
        if session.title.is_none() {
            session.title = legacy_names.get(id).cloned();
        }
    }
    sessions
}

pub(super) fn resolve_home() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    aigit_plugin_kit::platform::home_dir()
        .map(|home| home.join(".codex"))
        .ok_or_else(|| "无法确定 CODEX_HOME".to_string())
}

fn scope_roots() -> Result<Vec<PathBuf>, String> {
    let mut values = Vec::new();
    if let Some(extra) = std::env::var_os("AIGIT_SESSION_ROOTS").filter(|v| !v.is_empty()) {
        values.extend(std::env::split_paths(&extra));
    }
    Ok(values
        .into_iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect())
}

fn in_scope(cwd: &str, roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return true;
    }
    let path = Path::new(cwd);
    roots
        .iter()
        .any(|root| path == root || path.starts_with(root))
}

fn read_state_databases(
    home: &Path,
    roots: &[PathBuf],
    sessions: &mut BTreeMap<String, SessionRecord>,
) {
    let Ok(entries) = fs::read_dir(home) else {
        return;
    };
    let mut paths = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("state_") && name.ends_with(".sqlite"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        let Ok(db) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            continue;
        };
        // The historical `title` column can be a copy of the first prompt.
        // `name` is the stored thread name. Older databases may lack it.
        let Ok(mut query) = db
            .prepare("SELECT id, cwd, updated_at, archived, archived_at, name FROM threads")
            .or_else(|_| {
                db.prepare("SELECT id, cwd, updated_at, archived, archived_at, NULL FROM threads")
            })
        else {
            continue;
        };
        let Ok(rows) = query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        }) else {
            continue;
        };
        for row in rows.flatten() {
            let (session, dir, updated_at, archived, archived_at, title) = row;
            if !in_scope(&dir, roots) {
                continue;
            }
            let live = session_is_live(home, &session);
            let value = SessionRecord {
                session,
                dir,
                title: title.and_then(nonblank_title),
                updated_at,
                ended_at: if live {
                    None
                } else {
                    archived_at.or(updated_at)
                },
                archived,
            };
            insert_newer(sessions, value);
        }
    }
}

#[derive(Deserialize)]
struct LegacyName {
    id: String,
    thread_name: String,
}

fn read_legacy_names(home: &Path) -> BTreeMap<String, String> {
    let Ok(file) = File::open(home.join("session_index.jsonl")) else {
        return BTreeMap::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| {
            let entry: LegacyName = serde_json::from_str(&line).ok()?;
            Some((entry.id, nonblank_title(entry.thread_name)?))
        })
        .collect()
}

fn nonblank_title(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn read_rollout_headers(
    home: &Path,
    roots: &[PathBuf],
    sessions: &mut BTreeMap<String, SessionRecord>,
) {
    for (subdir, archived) in [("sessions", false), ("archived_sessions", true)] {
        visit_rollouts(home, &home.join(subdir), roots, sessions, archived);
    }
}

fn visit_rollouts(
    home: &Path,
    dir: &Path,
    roots: &[PathBuf],
    sessions: &mut BTreeMap<String, SessionRecord>,
    archived: bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            visit_rollouts(home, &path, roots, sessions, archived);
        } else if kind.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
            && let Some(record) = read_rollout_header(home, &path, roots, archived)
        {
            sessions.entry(record.session.clone()).or_insert(record);
        }
    }
}

#[derive(Deserialize)]
struct RolloutHeader {
    #[serde(rename = "type")]
    kind: String,
    payload: RolloutMetadata,
}

#[derive(Deserialize)]
struct RolloutMetadata {
    id: Option<String>,
    session_id: Option<String>,
    cwd: String,
}

fn read_rollout_header(
    home: &Path,
    path: &Path,
    roots: &[PathBuf],
    archived: bool,
) -> Option<SessionRecord> {
    let file = File::open(path).ok()?;
    let updated_at = file
        .metadata()
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok();
    let mut line = Vec::new();
    BufReader::new(file.take(MAX_HEADER_BYTES + 1))
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.len() as u64 > MAX_HEADER_BYTES {
        return None;
    }
    let header: RolloutHeader = serde_json::from_slice(&line).ok()?;
    let metadata = header.payload;
    if header.kind != "session_meta" || !in_scope(&metadata.cwd, roots) {
        return None;
    }
    let session = metadata
        .id
        .or(metadata.session_id)
        .filter(|id| !id.is_empty())?;
    let ended_at = if session_is_live(home, &session) {
        None
    } else {
        updated_at
    };
    Some(SessionRecord {
        session,
        dir: metadata.cwd,
        title: None,
        updated_at,
        ended_at,
        archived,
    })
}

fn session_is_live(home: &Path, session: &str) -> bool {
    if session.contains(['/', '\\']) || matches!(session, "." | "..") {
        return false;
    }
    let path = home
        .join("thread-writer-locks")
        .join(format!("{session}.lock"));
    let Ok(file) = File::open(path) else {
        return false;
    };
    match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => true,
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::Error(_)) => false,
    }
}

fn insert_newer(sessions: &mut BTreeMap<String, SessionRecord>, value: SessionRecord) {
    let replace = sessions
        .get(&value.session)
        .and_then(|current| current.updated_at)
        .unwrap_or_default()
        <= value.updated_at.unwrap_or_default();
    if replace {
        sessions.insert(value.session.clone(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::create_dir_all;
    use tempfile::tempdir;

    #[test]
    fn sqlite_history_is_scoped_and_keeps_latest_duplicate() {
        let home = tempdir().unwrap();
        let repo = home.path().join("repo");
        let other = home.path().join("elsewhere");
        create_dir_all(&repo).unwrap();
        create_dir_all(&other).unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, cwd TEXT NOT NULL, updated_at INTEGER NOT NULL,
                archived INTEGER NOT NULL, archived_at INTEGER
            );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads VALUES ('old', ?1, 10, 0, NULL)",
            [repo.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads VALUES ('new', ?1, 20, 1, 19)",
            [repo.join("nested").to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads VALUES ('ignored', ?1, 100, 0, NULL)",
            [other.to_string_lossy().as_ref()],
        )
        .unwrap();
        let mut found = BTreeMap::new();
        read_state_databases(home.path(), &[repo], &mut found);
        assert_eq!(found.len(), 2);
        assert_eq!(found["new"].ended_at, Some(19));
        assert!(found["new"].archived);
        assert!(!found.contains_key("ignored"));
    }

    #[test]
    fn insert_newer_does_not_replace_a_newer_record() {
        let mut found = BTreeMap::new();
        insert_newer(
            &mut found,
            SessionRecord {
                session: "same".into(),
                dir: "/repo".into(),
                title: None,
                updated_at: Some(20),
                ended_at: None,
                archived: false,
            },
        );
        insert_newer(
            &mut found,
            SessionRecord {
                session: "same".into(),
                dir: "/repo".into(),
                title: None,
                updated_at: Some(10),
                ended_at: None,
                archived: false,
            },
        );
        assert_eq!(found["same"].updated_at, Some(20));
    }

    #[test]
    fn fallback_reads_archived_metadata_and_keeps_indexed_records() {
        let home = tempdir().unwrap();
        let archived = home.path().join("archived_sessions");
        create_dir_all(&archived).unwrap();
        let repo = home.path().join("repo");
        let transcript = |id| {
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": repo, "base_instructions": {"text": "private"}}
                }),
                serde_json::json!({"type": "event_msg", "payload": {"message": "private"}}),
            )
        };
        fs::write(archived.join("indexed.jsonl"), transcript("indexed")).unwrap();
        fs::write(archived.join("legacy.jsonl"), transcript("legacy")).unwrap();
        let mut found = BTreeMap::from([(
            "indexed".into(),
            SessionRecord {
                session: "indexed".into(),
                dir: repo.to_string_lossy().into_owned(),
                title: None,
                updated_at: Some(5),
                ended_at: Some(8),
                archived: true,
            },
        )]);
        read_rollout_headers(home.path(), &[repo], &mut found);

        assert_eq!(found.len(), 2);
        assert_eq!(found["indexed"].updated_at, Some(5));
        assert!(found["legacy"].archived);
        assert!(found["legacy"].ended_at.is_some());
        assert!(!serde_json::to_string(&found).unwrap().contains("private"));
    }

    #[test]
    fn reads_native_names_and_latest_legacy_names_without_falling_back_to_prompts() {
        let home = tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, cwd TEXT NOT NULL, updated_at INTEGER NOT NULL,
                archived INTEGER NOT NULL, archived_at INTEGER, name TEXT, title TEXT
            );
            INSERT INTO threads VALUES
                ('named', '/repo', 1, 0, NULL, 'Native name', 'private prompt'),
                ('legacy', '/repo', 2, 0, NULL, NULL, 'private prompt'),
                ('untitled', '/repo', 3, 0, NULL, '  ', 'private prompt');",
        )
        .unwrap();
        fs::write(
            home.path().join("session_index.jsonl"),
            r#"{"id":"named","thread_name":"Stale name"}
{"id":"legacy","thread_name":"Old name"}
{"id":"legacy","thread_name":"Renamed session"}
{"id":"legacy","thread_name":"   "}
"#,
        )
        .unwrap();

        let found = read_sessions(home.path(), &[]);
        assert_eq!(found["named"].title.as_deref(), Some("Native name"));
        assert_eq!(found["legacy"].title.as_deref(), Some("Renamed session"));
        assert!(found["untitled"].title.is_none());
        assert!(!serde_json::to_string(&found).unwrap().contains("private"));
    }

    #[test]
    fn reads_available_models_and_reasoning_efforts_from_catalog() {
        let home = tempdir().unwrap();
        fs::write(
            home.path().join("models_cache.json"),
            r#"{"models":[
                {"slug":"gpt-a","supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}]},
                {"slug":"gpt-b","supported_reasoning_levels":[{"effort":"high"}]}
            ]}"#,
        )
        .unwrap();

        assert_eq!(
            read_capabilities(home.path()).unwrap(),
            serde_json::json!({
                "models": ["gpt-a", "gpt-b"],
                "reasoning_efforts": ["low", "high"],
            })
        );
    }

    #[test]
    fn reads_available_models_and_reasoning_efforts_from_catalog() {
        let home = tempdir().unwrap();
        fs::write(
            home.path().join("models_cache.json"),
            r#"{"models":[
                {"slug":"gpt-a","supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}]},
                {"slug":"gpt-b","supported_reasoning_levels":[{"effort":"high"}]}
            ]}"#,
        )
        .unwrap();

        assert_eq!(
            read_capabilities(home.path()).unwrap(),
            serde_json::json!({
                "models": ["gpt-a", "gpt-b"],
                "reasoning_efforts": ["high", "low"],
            })
        );
    }
}
