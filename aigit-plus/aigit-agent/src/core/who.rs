//! File changes observed by host hooks, separate from the agent that records
//! an aigit version. A log is kept per work directory and shared by all of its
//! sessions.

use super::place::Place;
use super::record::Step;
use super::run::now;
use super::store;
use crate::contract::HookEvent;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

pub const USAGE: &str = "用法：aigit who <文件> [--json]：查看 hook 记录到的文件修改者和对应版本";

fn log_dir(data: &Path) -> PathBuf {
    data.join("agent").join("who")
}

fn log_path(data: &Path, dir: &str) -> PathBuf {
    log_dir(data).join(format!("{}.jsonl", store::key(dir)))
}

fn lock_path(data: &Path, dir: &str) -> PathBuf {
    log_dir(data).join(format!("{}.lock", store::key(dir)))
}

/// Save each path a successful hook reports as changed. Version commits are
/// linked when the before and after snapshots make that relationship clear.
pub(super) fn record(place: &Place, step: &Step, event: &HookEvent) -> Result<(), String> {
    if step.files.is_empty() {
        return Ok(());
    }
    let before = step.before.as_deref().or_else(|| {
        step.snapshot.as_ref().and_then(|snapshot| {
            (snapshot.version_seq == 1)
                .then_some(snapshot.version_base.as_deref().or(snapshot.base.as_deref()))
                .flatten()
        })
    });
    let after = step.snapshot.as_ref().and_then(|snapshot| snapshot.version.as_deref());
    let mut blobs = BTreeMap::new();
    if let (Some(before), Some(after)) = (before, after)
        && before != after
    {
        let paths: Vec<&str> = step.files.iter().map(String::as_str).collect();
        for change in git::diff_raw_hunks_at(&place.repo_dirs(), before, after, &paths)
            .map_err(|e| format!("读取文件修改记录失败：{}", e.message))?
        {
            blobs.insert(
                change.path,
                (
                    nonzero_oid(&change.old_oid),
                    nonzero_oid(&change.new_oid),
                ),
            );
        }
    }

    let actor = event
        .subagent
        .as_ref()
        .and_then(|sub| sub.id.clone())
        .filter(|id| !id.trim().is_empty());
    let data = place.data();
    let dir = place.root.to_string_lossy();
    let path = log_path(&data, &dir);
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|e| format!("创建文件修改记录目录失败：{e}"))?;
    let _lock = fsutil::lock_exclusive_checked(&lock_path(&data, &dir))
        .map_err(|e| format!("锁定文件修改记录失败：{e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("打开文件修改记录失败：{e}"))?;
    for path in &step.files {
        let (old_blob, new_blob) = blobs.get(path).cloned().unwrap_or_default();
        let row = json!({
            "at": now(),
            "path": path,
            "host": event.host.as_str(),
            "session": event.session.as_deref(),
            "actor": actor,
            "tool": event.tool.as_ref().map(|tool| tool.name.as_str()),
            "tool_id": event.tool.as_ref().and_then(|tool| tool.id.as_deref()),
            "before_version": before,
            "after_version": after,
            "before_blob": old_blob,
            "after_blob": new_blob,
        });
        serde_json::to_writer(&mut file, &row).map_err(|e| format!("写入文件修改记录失败：{e}"))?;
        file.write_all(b"\n")
            .map_err(|e| format!("写入文件修改记录失败：{e}"))?;
    }
    Ok(())
}

fn nonzero_oid(oid: &str) -> Option<String> {
    (!oid.is_empty() && oid.bytes().any(|byte| byte != b'0')).then(|| oid.to_string())
}

/// Read changes to the named file across the work directories in this center.
pub fn command(cwd: &Path, args: &[String]) -> Value {
    let mut path = None;
    for arg in args {
        if arg == "--json" {
            continue;
        }
        if path.replace(arg).is_some() {
            return failure("usage", USAGE);
        }
    }
    let Some(given) = path else {
        return failure("usage", USAGE);
    };
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_in_aigit", "当前目录不在已接入 aigit 的仓库中");
    };
    let Some(relative) = place.relative(Path::new(given)) else {
        return failure("path", format!("{given} 不在这个仓库的工作目录里"));
    };
    let data = place.data();
    let dir = place.root.to_string_lossy();
    let entries = match read_entries(&log_dir(&data), &relative) {
        Ok(entries) => entries,
        Err(e) => return failure("io", format!("读取文件修改记录失败：{e}")),
    };
    json!({"ok": true, "path": relative, "entries": entries})
}

fn read_entries(dir: &Path, wanted: &str) -> std::io::Result<Vec<Value>> {
    let mut entries = Vec::new();
    let Ok(files) = fs::read_dir(dir) else {
        return Ok(entries);
    };
    for entry in files {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let lock_file = path.with_extension("lock");
        let _lock = match fsutil::lock_shared_checked(&lock_file) {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for line in BufReader::new(file).lines() {
            let line = line?;
            if let Ok(row) = serde_json::from_str::<Value>(&line)
                && row["path"].as_str() == Some(wanted)
            {
                entries.push(row);
            }
        }
    }
    entries.sort_by_key(|row| row["at"].as_u64().unwrap_or(0));
    Ok(entries)
}

fn failure(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": code, "message": message.into()})
}

pub fn text(value: &Value) -> String {
    let Some(entries) = value["entries"].as_array() else {
        return value["message"].as_str().unwrap_or("读取文件修改记录失败").to_string();
    };
    if entries.is_empty() {
        return format!("{}：暂时没有 hook 记录的修改", value["path"].as_str().unwrap_or(""));
    }
    let mut lines = vec![format!("{}：{} 条修改记录", value["path"].as_str().unwrap_or(""), entries.len())];
    for row in entries {
        let actor = row["actor"].as_str().filter(|s| !s.is_empty());
        let session = row["session"].as_str().filter(|s| !s.is_empty()).unwrap_or("会话未知");
        let who = actor.map_or_else(|| session.to_string(), |id| format!("{session} / 子智能体 {id}"));
        let tool = row["tool"].as_str().unwrap_or("工具未知");
        let version = row["after_version"].as_str().unwrap_or("未关联版本");
        lines.push(format!("- {who}，{tool}，版本 {version}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_oid_means_the_file_did_not_exist_on_that_side() {
        assert_eq!(nonzero_oid("000000"), None);
        assert_eq!(nonzero_oid("abc123"), Some("abc123".into()));
    }
}
