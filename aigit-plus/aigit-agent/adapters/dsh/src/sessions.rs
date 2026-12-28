//! Read the first metadata record from DSH's persisted session logs.

use aigit_host_kit::{contract::CONTRACT_VERSION, files::read_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File, ReadDir};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_HEADER_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Session {
    session: String,
    dir: String,
    updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    version: Option<u32>,
    id: String,
    cwd: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: u64,
    #[serde(rename = "isSeeded", default)]
    is_seeded: bool,
}

#[derive(Deserialize)]
struct Checkpoint {
    record: CheckpointRecord,
}

#[derive(Deserialize)]
struct CheckpointRecord {
    identity: CheckpointIdentity,
    rows: TitleRows,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckpointIdentity {
    format_version: u32,
    created_at: u64,
    cwd: Option<String>,
    #[serde(default)]
    is_seeded: bool,
}

#[derive(Deserialize)]
struct TitleRows {
    title: Option<TitleRow>,
}

#[derive(Deserialize)]
struct TitleRow {
    ver: u32,
    val: Option<String>,
}

pub(crate) fn response() -> Result<Value, String> {
    let root = home()?;
    let sessions =
        list_sessions(&root).map_err(|error| format!("读取 DSH 会话目录失败：{error}"))?;
    Ok(json!({"version": CONTRACT_VERSION, "id": "dsh", "sessions": sessions}))
}

pub(crate) fn home() -> Result<PathBuf, String> {
    std::env::var_os("DSH_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| aigit_plugin_kit::platform::home_dir().map(|home| home.join(".dsh")))
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "DSH_HOME 需要是绝对路径".into())
}

pub(crate) fn entries(path: &Path) -> io::Result<Option<ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn list_sessions(root: &Path) -> io::Result<Vec<Session>> {
    let mut sessions = Vec::new();
    let titles = root.join("storages/session_projcache/sessions");
    for project in entries(&root.join("sessions"))?.into_iter().flatten() {
        let project = project?;
        if !project.file_type()?.is_dir() {
            continue;
        }
        for entry in entries(&project.path())?.into_iter().flatten() {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(session) = read_session(&entry.path(), &titles)? {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by(|a, b| {
        a.session
            .cmp(&b.session)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    sessions.dedup_by(|a, b| a.session == b.session);
    Ok(sessions)
}

/// The log to trust in a session directory, and whether it is compressed.
pub(crate) fn latest_log(dir: &Path) -> io::Result<Option<(PathBuf, bool)>> {
    // DSH retains older format generations during migration. The highest
    // committed generation supplies the authoritative session identity.
    let mut latest = None;
    for entry in entries(dir)?.into_iter().flatten() {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some((version, compressed)) = name.to_str().and_then(log_format) else {
            continue;
        };
        if latest
            .as_ref()
            .is_none_or(|(previous, _, _)| version > *previous)
        {
            latest = Some((version, compressed, entry.path()));
        }
    }
    Ok(latest.map(|(_, compressed, log)| (log, compressed)))
}

fn read_session(dir: &Path, titles: &Path) -> io::Result<Option<Session>> {
    let Some((log, compressed)) = latest_log(dir)? else {
        return Ok(None);
    };
    let file = File::open(log)?;
    let updated = file
        .metadata()?
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs());
    let header = if compressed {
        read_header(zstd::stream::read::Decoder::new(file)?)?
    } else {
        read_header(file)?
    };
    Ok(header.and_then(|header| {
        let cwd = header.cwd.as_ref()?;
        if cwd.is_empty() || header.id.is_empty() || header.kind != "session" {
            return None;
        }
        let title = read_title(titles, dir, &header);
        Some(Session {
            session: header.id,
            dir: cwd.clone(),
            updated_at: updated.unwrap_or(header.created_at / 1000) as i64,
            title,
        })
    }))
}

fn read_title(titles: &Path, dir: &Path, header: &Header) -> Option<String> {
    // DSH's listing uses its persisted title projection. Read it only when
    // it belongs to this log's lifecycle, without replaying conversation data.
    let session_dir = dir.file_name()?.to_str()?;
    if session_dir != header.id {
        return None;
    }
    let checkpoint: Checkpoint = read_json(&titles.join(format!("{session_dir}.json")), false)?;
    let CheckpointRecord { identity, rows } = checkpoint.record;
    let title = rows.title?;
    if header.version != Some(identity.format_version)
        || identity.created_at != header.created_at
        || identity.cwd != header.cwd
        || identity.is_seeded != header.is_seeded
        || title.ver != 1
    {
        return None;
    }
    title
        .val
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn log_format(name: &str) -> Option<(u32, bool)> {
    let (base, compressed) = name
        .strip_suffix(".zstd")
        .map_or((name, false), |name| (name, true));
    let stem = base.strip_suffix(".jsonl")?;
    if stem == "session" {
        return Some((0, compressed));
    }
    let version = stem.strip_prefix("session.v")?;
    if version.starts_with('0') {
        return None;
    }
    Some((version.parse().ok()?, compressed))
}

fn read_header(input: impl Read) -> io::Result<Option<Header>> {
    let mut bytes = Vec::new();
    BufReader::new(input)
        .take(MAX_HEADER_BYTES as u64)
        .read_until(b'\n', &mut bytes)?;
    Ok(bytes
        .ends_with(b"\n")
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn reads_first_record_of_all_committed_session_formats() {
        let root = tempdir().unwrap();
        let compressed = root.path().join("sessions/project/session-compressed");
        let plain = root.path().join("sessions/project/session-plain");
        let titles = root.path().join("storages/session_projcache/sessions");
        fs::create_dir_all(&compressed).unwrap();
        fs::create_dir_all(&plain).unwrap();
        fs::create_dir_all(&titles).unwrap();
        fs::write(
            compressed.join("session.v3.jsonl"),
            b"{\"type\":\"session\",\"id\":\"wrong\",\"cwd\":\"/old\",\"createdAt\":1100}\n",
        )
        .unwrap();
        let payload = b"{\"type\":\"session\",\"version\":4,\"id\":\"session-compressed\",\"cwd\":\"/work/here\",\"createdAt\":1100}\n{\"private\":\"body\"}\n";
        fs::write(
            compressed.join("session.v4.jsonl.zstd"),
            zstd::stream::encode_all(&payload[..], 1).unwrap(),
        )
        .unwrap();
        fs::write(
            plain.join("session.jsonl"),
            b"{\"type\":\"session\",\"version\":4,\"id\":\"session-plain\",\"cwd\":\"/work/other\",\"createdAt\":1100}\n",
        )
        .unwrap();
        let checkpoint = |cwd, created_at, title| {
            json!({
                "version": 7,
                "record": {
                    "identity": {"formatVersion": 4, "createdAt": created_at, "cwd": cwd},
                    "rows": {"title": {"ver": 1, "seq": 30, "val": title}, "titleInput": {"val": "private prompt"}}
                }
            })
        };
        fs::write(
            titles.join("session-compressed.json"),
            checkpoint("/work/here", 1100, " Plan release ").to_string(),
        )
        .unwrap();
        fs::write(
            titles.join("session-plain.json"),
            checkpoint("/work/other", 1000, "Stale title").to_string(),
        )
        .unwrap();
        let found = list_sessions(root.path()).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].session, "session-compressed");
        assert_eq!(found[0].dir, "/work/here");
        assert_eq!(found[0].title.as_deref(), Some("Plan release"));
        assert_eq!(found[1].session, "session-plain");
        assert_eq!(found[1].title, None);
        assert!(!serde_json::to_string(&found).unwrap().contains("private"));
    }
}
