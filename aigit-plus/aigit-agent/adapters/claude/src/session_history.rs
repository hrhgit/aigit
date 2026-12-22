//! Read Claude Code's persisted session metadata.
//!
//! Claude stores one JSONL transcript per session under
//! `<config>/projects/<project-key>`. This module reads bounded metadata
//! windows and file timestamps. It never returns transcript text.

use aigit_host_kit::files::scan_dir_sorted;
use aigit_plugin_kit::fsutil::normalize_path;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_HEAD_BYTES: usize = 1024 * 1024;
const TITLE_WINDOW_BYTES: u64 = 64 * 1024;

/// A session record passed to the multi-machine message provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoricalSession {
    pub session: String,
    pub dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub updated_at: i64,
    pub ended_at: Option<i64>,
    pub archived: bool,
    pub idle_since: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionEntry {
    cwd: Option<String>,
    is_sidechain: Option<bool>,
}

#[derive(Debug, Default)]
struct LiveSession {
    status: Option<String>,
}

/// Scan all Claude project stores and keep sessions belonging to `scope`.
///
/// `scope` is normally the current repository directory.  Comparing the
/// recorded absolute cwd lexically keeps the scanner independent of git and
/// avoids publishing sessions from unrelated projects in the same Claude
/// home.  The caller can invoke this once per worktree when it needs a wider
/// set of roots.
pub fn scan(config_dir: &Path, scope: &Path) -> Result<Vec<HistoricalSession>, String> {
    scan_scopes(config_dir, &[scope.to_path_buf()])
}

/// Scan sessions for several repository or worktree roots in one pass.
pub fn scan_scopes(
    config_dir: &Path,
    scopes: &[PathBuf],
) -> Result<Vec<HistoricalSession>, String> {
    let scopes: Vec<_> = scopes.iter().map(|path| normalize_path(path)).collect();
    let projects = config_dir.join("projects");
    let live = read_live_sessions(&config_dir.join("sessions"));
    let mut result = Vec::new();
    let stores = project_stores(&projects).map_err(|error| {
        format!(
            "无法读取 Claude Code 项目目录 {}：{error}",
            projects.display()
        )
    })?;
    for store in stores {
        let files = scan_dir_sorted(&store, false, None, |name, _| {
            name.ends_with(".jsonl") && !name.starts_with("agent-")
        })
        .map_err(|error| format!("无法读取 Claude Code 会话目录 {}：{error}", store.display()))?;
        for path in files {
            let Some(session) = path.file_stem().and_then(|v| v.to_str()) else {
                continue;
            };
            if !valid_session_id(session) {
                continue;
            }
            let Some(dir) = read_cwd(&path) else {
                continue;
            };
            if !scopes.is_empty() {
                let path = normalize_path(Path::new(&dir));
                if !scopes.iter().any(|scope| path.starts_with(scope)) {
                    continue;
                }
            }
            let updated_at = modified_seconds(&path);
            let is_live = live.get(session).is_some_and(|entry| {
                entry.status.as_deref().is_some_and(|status| {
                    !matches!(status, "ended" | "stopped" | "closed" | "terminated")
                })
            });
            result.push(HistoricalSession {
                session: session.to_string(),
                dir,
                title: read_title(&path),
                updated_at,
                ended_at: (!is_live).then_some(updated_at),
                archived: !is_live,
                idle_since: None,
            });
        }
    }
    result.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.session.cmp(&right.session))
    });
    Ok(result)
}

fn project_stores(projects: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut stores = Vec::new();
    let entries = match fs::read_dir(projects) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(stores),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            stores.push(entry.path());
        }
    }
    stores.sort();
    Ok(stores)
}

fn valid_session_id(value: &str) -> bool {
    value.len() == 36
        && value.as_bytes().iter().enumerate().all(|(index, byte)| {
            (index == 8 || index == 13 || index == 18 || index == 23) && *byte == b'-'
                || (index != 8 && index != 13 && index != 18 && index != 23)
                    && byte.is_ascii_hexdigit()
        })
}

fn modified_seconds(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs().min(i64::MAX as u64) as i64)
}

fn read_cwd(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut reader = BufReader::new(file.take(MAX_HEAD_BYTES as u64));
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        if let Ok(entry) = serde_json::from_slice::<SessionEntry>(&line) {
            if entry.is_sidechain == Some(true) {
                return None;
            }
            if let Some(dir) = entry.cwd.filter(|dir| Path::new(dir).is_absolute()) {
                return Some(dir);
            }
        }
        line.clear();
    }
    None
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum TitleEntry {
    #[serde(rename = "custom-title")]
    Custom {
        #[serde(rename = "customTitle")]
        title: String,
    },
    #[serde(rename = "ai-title")]
    Generated {
        #[serde(rename = "aiTitle")]
        title: String,
    },
    #[serde(rename = "summary")]
    Summary { summary: String },
}

fn read_title(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut head = Vec::new();
    (&mut file)
        .take(TITLE_WINDOW_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    let mut tail = Vec::new();
    if size > TITLE_WINDOW_BYTES {
        // Start one byte before the tail window so a record exactly on the
        // boundary can be read after discarding the partial first line.
        file.seek(SeekFrom::Start(size - TITLE_WINDOW_BYTES - 1))
            .ok()?;
        file.take(TITLE_WINDOW_BYTES + 1)
            .read_to_end(&mut tail)
            .ok()?;
    }
    let head_lines = head.split(|&byte| byte == b'\n');
    let tail_lines = tail.split(|&byte| byte == b'\n').skip(1);
    let (mut custom, mut generated, mut summary) = (None, None, None);
    for line in head_lines.chain(tail_lines) {
        let (slot, title) = match serde_json::from_slice::<TitleEntry>(line) {
            Ok(TitleEntry::Custom { title }) => (&mut custom, title),
            Ok(TitleEntry::Generated { title }) => (&mut generated, title),
            Ok(TitleEntry::Summary { summary: title }) => (&mut summary, title),
            Err(_) => continue,
        };
        if !title.trim().is_empty() {
            *slot = Some(title);
        }
    }
    custom.or(generated).or(summary)
}

fn read_live_sessions(path: &Path) -> std::collections::BTreeMap<String, LiveSession> {
    let mut result = std::collections::BTreeMap::new();
    let Ok(files) = scan_dir_sorted(path, false, None, |name, _| name.ends_with(".json")) else {
        return result;
    };
    for file in files {
        let Some(value) = aigit_host_kit::files::read_json::<serde_json::Value>(&file, false)
        else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let Some(session) = object.get("sessionId").and_then(serde_json::Value::as_str) else {
            continue;
        };
        result.insert(
            session.to_string(),
            LiveSession {
                status: object
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            },
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn scans_historical_sessions_without_returning_transcript_text() {
        let home = tempdir().unwrap();
        let store = home.path().join("projects/-srv-aigit");
        fs::create_dir_all(&store).unwrap();
        fs::write(
            store.join("12345678-1234-1234-1234-123456789abc.jsonl"),
            r#"{"type":"user","cwd":"/srv/aigit","message":{"content":"private prompt"}}
{"type":"assistant","message":{"content":"private reply"}}
"#,
        )
        .unwrap();
        let result = scan(home.path(), Path::new("/srv/aigit")).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].dir, "/srv/aigit");
        assert!(result[0].title.is_none());
        assert!(result[0].archived);
        assert!(result[0].ended_at.is_some());
    }

    #[test]
    fn latest_custom_title_takes_priority_over_generated_title() {
        let home = tempdir().unwrap();
        let store = home.path().join("projects/store");
        fs::create_dir_all(&store).unwrap();
        let path = store.join("12345678-1234-1234-1234-123456789abc.jsonl");
        let contents = format!(
            "{{\"type\":\"user\",\"cwd\":\"/srv/aigit\"}}\n\
             {{\"type\":\"custom-title\",\"customTitle\":\"Old name\"}}\n\
             {{\"type\":\"user\",\"message\":\"{}\"}}\n\
             {{\"type\":\"custom-title\",\"customTitle\":\"Newest name\"}}\n\
             {{\"type\":\"ai-title\",\"aiTitle\":\"Generated name\"}}\n\
             {{\"type\":\"summary\",\"summary\":\"Summary\"}}\n",
            "x".repeat(TITLE_WINDOW_BYTES as usize * 2)
        );
        fs::write(path, contents).unwrap();
        let result = scan(home.path(), Path::new("/srv/aigit")).unwrap();
        assert_eq!(result[0].title.as_deref(), Some("Newest name"));
    }

    #[test]
    fn uses_generated_title_or_saved_summary_when_unnamed() {
        let home = tempdir().unwrap();
        let path = home.path().join("session.jsonl");
        fs::write(
            &path,
            r#"{"type":"ai-title","aiTitle":"Generated name"}
{"type":"summary","summary":"Legacy summary"}
{"type":"user","summary":"user payload"}
"#,
        )
        .unwrap();
        assert_eq!(read_title(&path).as_deref(), Some("Generated name"));
        fs::write(&path, r#"{"type":"summary","summary":"Legacy summary"}"#).unwrap();
        assert_eq!(read_title(&path).as_deref(), Some("Legacy summary"));
    }

    #[test]
    fn excludes_unrelated_and_sidechain_sessions() {
        let home = tempdir().unwrap();
        let store = home.path().join("projects/store");
        fs::create_dir_all(&store).unwrap();
        fs::write(
            store.join("12345678-1234-1234-1234-123456789abc.jsonl"),
            r#"{"type":"user","cwd":"/elsewhere","message":{"content":"x"}}
"#,
        )
        .unwrap();
        fs::write(
            store.join("12345678-1234-1234-1234-123456789abd.jsonl"),
            r#"{"type":"user","cwd":"/srv/aigit","isSidechain":true,"message":{"content":"x"}}
"#,
        )
        .unwrap();
        let result = scan(home.path(), Path::new("/srv/aigit")).unwrap();
        assert!(result.is_empty());
    }
}
