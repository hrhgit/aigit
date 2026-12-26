//! File changes observed by host hooks, separate from the agent that records
//! an aigit version. Each work directory shares its logs across sessions,
//! split by repository-relative path so a lookup reads one shard per directory.

use super::place::Place;
use super::record::Step;
use super::store;
use crate::contract::HookEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const USAGE: &str = "用法：aigit who <文件> [--json]：查看 hook 记录到的文件修改者和对应版本";

type FileObject = (Option<(String, String)>, Option<(String, String)>);

fn log_root(data: &Path) -> PathBuf {
    store::home(data).join("who")
}

/// The low byte selects one of 256 shards. Paths are still compared in full.
fn path_shard(path: &str) -> u8 {
    aigit_plugin_kit::util::fnv1a64(path.as_bytes()) as u8
}

fn shard_name(shard: u8) -> String {
    format!("{shard:02x}.jsonl")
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
    let tool = event.tool.as_ref();
    let reported = tool.is_some_and(|tool| tool.writes.is_some());
    // Another tool's snapshot may already include this write. A successful
    // report is still evidence for its own paths, even with no new version.
    let keep_unchanged = reported && tool.is_some_and(|tool| tool.ok != Some(false));
    let blobs = match (before, after) {
        (Some(before), Some(after)) => file_objects(&place.root, before, after, &step.files),
        _ => BTreeMap::new(),
    };

    let actor = event
        .subagent
        .as_ref()
        .and_then(|sub| sub.id.as_deref())
        .filter(|id| !id.trim().is_empty());
    let dir = place.root.to_string_lossy();
    let mut batches = BTreeMap::<u8, Vec<u8>>::new();
    let at = now_millis();
    for path in &step.files {
        let (old_blob, new_blob) = match blobs.get(path) {
            Some((old, new)) if old == new && !keep_unchanged => continue,
            Some((old, new)) => (old.as_ref(), new.as_ref()),
            None => (None, None),
        };
        let row = json!({
            "at": at,
            "path": path,
            "workdir": dir,
            "host": event.host.as_str(),
            "session": event.session.as_deref(),
            "actor": actor,
            "tool": tool.map(|tool| tool.name.as_str()),
            "path_source": if reported { "tool_report" } else { "version_diff" },
            "tool_id": tool.and_then(|tool| tool.id.as_deref()),
            "before_version": before,
            "after_version": after,
            "before_object": old_blob.map(|object| &object.0),
            "after_object": new_blob.map(|object| &object.0),
            "before_mode": old_blob.map(|object| &object.1),
            "after_mode": new_blob.map(|object| &object.1),
        });
        let batch = batches.entry(path_shard(path)).or_default();
        serde_json::to_writer(&mut *batch, &row)
            .map_err(|e| format!("整理文件修改记录失败：{e}"))?;
        batch.push(b'\n');
    }
    if batches.is_empty() {
        return Ok(());
    }
    let log_dir = log_root(&place.data()).join(store::key(&dir));
    fs::create_dir_all(&log_dir).map_err(|e| format!("创建文件修改记录目录失败：{e}"))?;
    for (shard, batch) in batches {
        append_batch(&log_dir.join(shard_name(shard)), &batch)
            .map_err(|e| format!("写入文件修改记录失败：{e}"))?;
    }
    Ok(())
}

/// Append one shard's rows together. The existing work-directory
/// lock serializes writers for this log. If a prior process stopped mid-line,
/// separate its incomplete row from the next complete one.
fn append_batch(path: &Path, batch: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let needs_separator = match file.metadata()?.len() {
        0 => false,
        _ => {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)?;
            last[0] != b'\n'
        }
    };
    if needs_separator {
        file.write_all(b"\n")?;
    }
    file.write_all(batch)
}

pub(super) fn file_objects(
    root: &Path,
    before: &str,
    after: &str,
    paths: &[String],
) -> BTreeMap<String, FileObject> {
    let Ok(repo) = gix::open(root) else {
        return BTreeMap::new();
    };
    let tree = |version: &str| {
        let id = gix::ObjectId::from_hex(version.as_bytes()).ok()?;
        repo.find_commit(id).ok()?.tree().ok()
    };
    let Some(after_tree) = tree(after) else {
        return BTreeMap::new();
    };
    let before_tree = if before == after {
        None
    } else {
        let Some(tree) = tree(before) else {
            return BTreeMap::new();
        };
        Some(tree)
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
        let new = object(&after_tree);
        let old = before_tree.as_ref().map_or_else(|| new.clone(), object);
        objects.insert(path.clone(), (old, new));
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
    let entries = match read_entries(&log_root(&place.data()), &relative) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return failure("format", e.to_string());
        }
        Err(e) => return failure("io", format!("读取文件修改记录失败：{e}")),
    };
    json!({"ok": true, "path": relative, "entries": entries})
}

/// Read each relevant shard once when a session takes over the directory.
pub(super) fn latest_in_dir(
    place: &Place,
    files: &[String],
) -> io::Result<BTreeMap<String, Value>> {
    let dir = log_root(&place.data()).join(store::key(&place.root.to_string_lossy()));
    let mut latest = BTreeMap::new();
    let paths: std::collections::BTreeSet<_> = files.iter().map(String::as_str).collect();
    let shards: std::collections::BTreeSet<_> = paths.iter().map(|path| path_shard(path)).collect();
    for shard in shards {
        read_shard(&dir.join(shard_name(shard)), |row| {
            if let Some(path) = row["path"].as_str()
                && paths.contains(path)
            {
                latest.insert(path.to_owned(), row);
            }
        })?;
    }
    Ok(latest)
}

fn read_entries(root: &Path, wanted: &str) -> io::Result<Vec<Value>> {
    let mut entries = Vec::new();
    let dirs = match fs::read_dir(root) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(entries),
        Err(error) => return Err(error),
    };
    let shard = shard_name(path_shard(wanted));
    for entry in dirs {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            if entry.path().extension().is_some_and(|ext| ext == "jsonl") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "不支持未分组的文件修改记录，原文件已保留：{}",
                        entry.path().display()
                    ),
                ));
            }
            continue;
        }
        read_shard(&entry.path().join(&shard), |row| {
            if row["path"].as_str() == Some(wanted) {
                entries.push(row);
            }
        })?;
    }
    entries.sort_by_key(|row| row["at"].as_u64().unwrap_or(0));
    Ok(entries)
}

fn read_shard(path: &Path, mut accept: impl FnMut(Value)) -> io::Result<()> {
    let mut reader = match fs::File::open(path) {
        Ok(file) => BufReader::new(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // A concurrent append may have exposed only part of its last row.
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        if let Ok(row) = serde_json::from_slice(&line) {
            accept(row);
        }
    }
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
