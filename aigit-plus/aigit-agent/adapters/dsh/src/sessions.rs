//! Read the first metadata record from DSH's persisted session logs.

use aigit_host_kit::contract::CONTRACT_VERSION;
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
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    cwd: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: u64,
}

pub(crate) fn response() -> Result<Value, String> {
    let root = std::env::var_os("DSH_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| aigit_plugin_kit::platform::home_dir().map(|home| home.join(".dsh")))
        .filter(|path| path.is_absolute())
        .ok_or("DSH_HOME 需要是绝对路径")?;
    let sessions = list_sessions(&root.join("sessions"))
        .map_err(|error| format!("读取 DSH 会话目录失败：{error}"))?;
    Ok(json!({"version": CONTRACT_VERSION, "id": "dsh", "sessions": sessions}))
}

fn entries(path: &Path) -> io::Result<Option<ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn list_sessions(root: &Path) -> io::Result<Vec<Session>> {
    let mut sessions = Vec::new();
    for project in entries(root)?.into_iter().flatten() {
        let project = project?;
        if !project.file_type()?.is_dir() {
            continue;
        }
        for entry in entries(&project.path())?.into_iter().flatten() {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(session) = read_session(&entry.path())? {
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

fn read_session(dir: &Path) -> io::Result<Option<Session>> {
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
    let Some((_, compressed, log)) = latest else {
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
        let dir = header.cwd?;
        if dir.is_empty() || header.id.is_empty() || header.kind != "session" {
            return None;
        }
        Some(Session {
            session: header.id,
            dir,
            updated_at: updated.unwrap_or(header.created_at / 1000) as i64,
        })
    }))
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
        let compressed = root.path().join("project/session-compressed");
        let plain = root.path().join("project/session-plain");
        fs::create_dir_all(&compressed).unwrap();
        fs::create_dir_all(&plain).unwrap();
        fs::write(
            compressed.join("session.v3.jsonl"),
            b"{\"type\":\"session\",\"id\":\"wrong\",\"cwd\":\"/old\",\"createdAt\":1100}\n",
        )
        .unwrap();
        let payload = b"{\"type\":\"session\",\"id\":\"session-compressed\",\"cwd\":\"/work/here\",\"createdAt\":1100}\n{\"private\":\"body\"}\n";
        fs::write(
            compressed.join("session.v4.jsonl.zstd"),
            zstd::stream::encode_all(&payload[..], 1).unwrap(),
        )
        .unwrap();
        fs::write(
            plain.join("session.jsonl"),
            b"{\"type\":\"session\",\"id\":\"session-plain\",\"cwd\":\"/work/other\",\"createdAt\":1100}\n",
        )
        .unwrap();
        let found = list_sessions(root.path()).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].session, "session-compressed");
        assert_eq!(found[0].dir, "/work/here");
        assert_eq!(found[1].session, "session-plain");
        assert!(!serde_json::to_string(&found).unwrap().contains("private"));
    }
}
