//! File changes observed by host hooks, separate from the agent that records
//! an aigit version. A log is kept per work directory and shared by all of its
//! sessions.

use super::place::Place;
use super::record::Step;
use super::store;
use crate::contract::HookEvent;
use aigit_plugin_kit::fsutil;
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
                .then_some(
                    snapshot
                        .version_base
                        .as_deref()
                        .or(snapshot.base.as_deref()),
                )
                .flatten()
        })
    });
    let after = step
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.version.as_deref());
    if before.is_some() && before == after {
        return Ok(());
    }
    let mut blobs = BTreeMap::new();
    if let (Some(before), Some(after)) = (before, after)
        && before != after
    {
        blobs = file_objects(&place.root, before, after, &step.files);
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
        if blobs.contains_key(path) && old_blob == new_blob {
            continue;
        }
        let row = json!({
            "at": now_millis(),
            "path": path,
            "workdir": place.root.to_string_lossy(),
            "host": event.host.as_str(),
            "session": event.session.as_deref(),
            "actor": actor,
            "tool": event.tool.as_ref().map(|tool| tool.name.as_str()),
            "path_source": match event.tool.as_ref().and_then(|tool| tool.writes.as_ref()) {
                Some(_) => "tool_report",
                None => "version_diff",
            },
            "tool_id": event.tool.as_ref().and_then(|tool| tool.id.as_deref()),
            "before_version": before,
            "after_version": after,
            "before_object": old_blob.as_ref().map(|object| &object.0),
            "after_object": new_blob.as_ref().map(|object| &object.0),
            "before_mode": old_blob.as_ref().map(|object| &object.1),
            "after_mode": new_blob.as_ref().map(|object| &object.1),
        });
        serde_json::to_writer(&mut file, &row).map_err(|e| format!("写入文件修改记录失败：{e}"))?;
        file.write_all(b"\n")
            .map_err(|e| format!("写入文件修改记录失败：{e}"))?;
    }
    Ok(())
}

fn file_objects(
    root: &Path,
    before: &str,
    after: &str,
    paths: &[String],
) -> BTreeMap<String, (Option<(String, String)>, Option<(String, String)>)> {
    let Ok(repo) = gix::open(root) else {
        return BTreeMap::new();
    };
    let (Ok(before_id), Ok(after_id)) = (
        gix::ObjectId::from_hex(before.as_bytes()),
        gix::ObjectId::from_hex(after.as_bytes()),
    ) else {
        return BTreeMap::new();
    };
    let (Ok(before_tree), Ok(after_tree)) = (
        repo.find_commit(before_id).and_then(|commit| commit.tree()),
        repo.find_commit(after_id).and_then(|commit| commit.tree()),
    ) else {
        return BTreeMap::new();
    };
    let mut objects = BTreeMap::new();
    for path in paths {
        let object = |tree: &gix::Tree<'_>| {
            tree.lookup_entry_by_path(path)
                .ok()
                .flatten()
                .filter(|entry| !entry.mode().is_tree())
                .map(|entry| (entry.id().to_string(), format!("{:?}", entry.mode())))
        };
        objects.insert(path.clone(), (object(&before_tree), object(&after_tree)));
    }
    objects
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
    let entries = match read_entries(&log_dir(&data), &relative) {
        Ok(entries) => entries,
        Err(e) => return failure("io", format!("读取文件修改记录失败：{e}")),
    };
    json!({"ok": true, "path": relative, "entries": entries})
}

fn read_entries(dir: &Path, wanted: &str) -> std::io::Result<Vec<Value>> {
    let mut entries = Vec::new();
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(error) => return Err(error),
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
        return value["message"]
            .as_str()
            .unwrap_or("读取文件修改记录失败")
            .to_string();
    };
    if entries.is_empty() {
        return format!(
            "{}：暂时没有 hook 记录的修改",
            value["path"].as_str().unwrap_or("")
        );
    }
    let mut lines = vec![format!(
        "{}：{} 条修改记录",
        value["path"].as_str().unwrap_or(""),
        entries.len()
    )];
    for row in entries {
        let actor = row["actor"].as_str().filter(|s| !s.is_empty());
        let session = row["session"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("会话未知");
        let host = row["host"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("宿主未知");
        let who = actor.map_or_else(
            || format!("{host}/{session}"),
            |id| format!("{host}/{session} / 子智能体 {id}"),
        );
        let tool = row["tool"].as_str().unwrap_or("工具未知");
        let path_source = match row["path_source"].as_str() {
            Some("tool_report") => "工具报告路径",
            Some("version_diff") => "按版本差异推断路径",
            _ => "路径来源未知",
        };
        let version = row["after_version"].as_str().unwrap_or("未关联版本");
        let workdir = row["workdir"].as_str().unwrap_or("工作目录未知");
        let at = row["at"]
            .as_u64()
            .map(timestamp)
            .unwrap_or_else(|| "时间未知".into());
        lines.push(format!(
            "- {at}，{who}，{tool}，{path_source}，工作目录 {workdir}，版本 {version}"
        ));
    }
    lines.join("\n")
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn timestamp(millis: u64) -> String {
    let seconds = millis / 1_000;
    let days = (seconds / 86_400) as i64;
    let within_day = seconds % 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = month_part + if month_part < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03} UTC",
        within_day / 3_600,
        within_day / 60 % 60,
        within_day % 60,
        millis % 1_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_repository_has_no_file_objects() {
        assert_eq!(file_objects(Path::new("/missing"), "a", "b", &[]).len(), 0);
    }

    #[test]
    fn timestamp_is_readable_utc() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00.000 UTC");
    }
}
