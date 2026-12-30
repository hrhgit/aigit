//! Read the persisted session indexes exposed by the bundled host adapters.

use crate::{extension, hosts};
use aigit_plugin_kit::{
    Error, Result, aigit,
    center::Stream,
    err,
    git::{Git, normalize_repo_path},
    machines, platform,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Query every bundled host. One unavailable host does not hide records from
/// the other hosts, while the structured error remains visible to callers.
pub fn command(cwd: &Path, args: &[String]) -> Value {
    let flags: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--json")
        .collect();
    // message 的后台刷新调用不带机器参数的 sessions，直接走本机索引。
    let result = match flags.as_slice() {
        [] => collect(cwd, None),
        ["--all-machines"] => across(cwd, None),
        ["--on", name] if !name.trim().is_empty() && !name.starts_with('-') => {
            across(cwd, Some(name.trim()))
        }
        _ => err("usage", crate::usage::text(Some("sessions"))),
    };
    result.unwrap_or_else(|error| {
        json!({"ok":false,"error":error.code,"message":error.message,"sessions":[],"errors":[]})
    })
}

fn resolve(cwd: &Path, name: &str, local: &str) -> Result<String> {
    if name == "self" || name == local {
        return Ok(local.to_owned());
    }
    if name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(name.to_owned());
    }
    let mut rows = aigit::json(cwd, &["multi", "machines", "--json"])
        .filter(|(ok, _)| *ok)
        .and_then(|(_, mut reply)| reply["machines"].take().as_array().cloned())
        .unwrap_or_default();
    if !rows
        .iter()
        .any(|entry| entry["machine"] == local && entry["forgotten"] != true)
    {
        let local_name = Git::discover(cwd, false)?
            .config("aigit.machineName")?
            .filter(|name| !name.trim().is_empty())
            .or_else(platform::hostname);
        rows.push(json!({"machine":local,"name":local_name,"self":true}));
    }
    let row = machines::resolve(&rows, name)?;
    Ok(row["machine"]
        .as_str()
        .expect("resolved machine ID")
        .to_owned())
}

fn across(cwd: &Path, query: Option<&str>) -> Result<Value> {
    let info = Stream::open_with(cwd, None, &[("AIGIT_NO_RUNNER", std::ffi::OsStr::new("1"))])?
        .ask(&json!({"op":"main","on_disk":true}))?;
    let local = info["machine"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::new("aigit", "中心未返回机器号"))?;
    let selected = query.map(|name| resolve(cwd, name, local)).transpose()?;
    let mut result = if selected.as_deref().is_none_or(|id| id == local) {
        collect(cwd, None)?
    } else {
        json!({"ok":true,"sessions":[],"errors":[],"current_sessions":{},"capabilities":{}})
    };
    result["local_machine"] = json!(local);
    for row in result["sessions"].as_array_mut().unwrap() {
        row["machine"] = json!(local);
        row["local"] = json!(true);
        row["to_agent"] = json!(format!(
            "{}/{}",
            row["agent"].as_str().unwrap(),
            row["session"].as_str().unwrap()
        ));
    }
    if selected.as_deref() == Some(local) {
        return Ok(result);
    }
    let (ok, mut remote) = aigit::json(cwd, &["message", "sessions", "--json"]).unwrap_or_default();
    if !ok || remote["ok"] != true || !remote["sessions"].is_array() {
        let why = remote["message"]
            .as_str()
            .unwrap_or("读不到已同步的会话列表");
        if selected.is_some() {
            return err("message_sessions", why);
        }
        result["errors"]
            .as_array_mut()
            .unwrap()
            .push(json!({"source":"message","error":"message_sessions","message":why}));
        return Ok(result);
    }
    if let Some(id) = &selected
        && let Some(agents) = remote["capabilities"][id]["agents"].as_object()
    {
        result["capabilities"] = json!(agents);
    }
    let sessions = result["sessions"].as_array_mut().unwrap();
    for row in remote["sessions"].as_array_mut().unwrap() {
        let Some(id) = row["machine"].as_str() else {
            continue;
        };
        if id != local && selected.as_deref().is_none_or(|target| target == id) {
            sessions.push(row.take());
        }
    }
    result["extension_errors"] = remote["extension_errors"].take();
    Ok(result)
}

pub(super) fn text(value: &Value) -> String {
    let sessions = value["sessions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut lines = vec![format!("已读取 {} 条历史会话", sessions.len())];
    if value["local_machine"].is_string() {
        for row in sessions {
            let machine = row["machine"].as_str().unwrap_or_default();
            let label = if row["local"] == true {
                "本机"
            } else {
                machine
            };
            let title = row["title"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let address = row["to_agent"].as_str().unwrap_or_default();
            lines.push(format!("{label}  {address}  {title}"));
        }
        for issue in value["errors"].as_array().into_iter().flatten() {
            if let Some(message) = issue["message"].as_str() {
                lines.push(message.to_owned());
            }
        }
    }
    lines.join("\n")
}

/// Use the same repository scope as the public history command. A commit
/// only provides a session reference, not proof of who edited each file.
pub(super) fn titles(cwd: &Path, wanted: BTreeSet<&str>) -> BTreeMap<String, String> {
    let mut titles = BTreeMap::new();
    if wanted.is_empty() {
        return titles;
    }
    let Ok(index) = collect(cwd, Some(&wanted)) else {
        return titles;
    };
    for item in index["sessions"].as_array().into_iter().flatten() {
        if let (Some(host), Some(id), Some(title)) = (
            item["agent"].as_str(),
            item["session"].as_str(),
            item["title"].as_str(),
        ) {
            let name = title.split_whitespace().collect::<Vec<_>>().join(" ");
            if !name.is_empty() {
                titles.insert(format!("{host}/{id}"), name);
            }
        }
    }
    titles
}

fn collect(cwd: &Path, wanted: Option<&BTreeSet<&str>>) -> Result<Value> {
    let git = Git::discover(cwd, false)?;
    let roots: Vec<_> = git
        .worktrees()?
        .into_iter()
        .map(|worktree| normalize_repo_path(worktree.path))
        .collect();
    let history_roots = history_roots(&git)?;
    let mut sessions = Vec::new();
    let mut errors = Vec::new();
    let mut capabilities = Map::new();
    let mut current_sessions = Map::new();
    let selected = match wanted {
        Some(ids) => ids
            .iter()
            .filter_map(|id| id.split_once('/').map(|(host, _)| host))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        None => hosts::names(),
    };
    for id in selected {
        let extra_roots = history_roots.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let response = if wanted.is_some() {
            extension::session_index(cwd, id)
        } else {
            extension::sessions(cwd, id)
        };
        let reply = match response {
            Ok(reply) => reply,
            Err(error) => {
                errors.push(json!({"agent": id, "error": error}));
                continue;
            }
        };
        if let Some(value) = reply.get("capabilities").filter(|value| value.is_object()) {
            capabilities.insert(id.to_owned(), value.clone());
        }
        // An absent key means the adapter cannot identify the calling session.
        if let Some(current) = reply.get("current_session")
            && (current.is_null() || current.is_string())
        {
            current_sessions.insert(id.to_owned(), current.clone());
        }
        let items = reply["sessions"].as_array().expect("validated host reply");
        for item in items {
            if let Some(ids) = wanted
                && !item["session"]
                    .as_str()
                    .is_some_and(|session| ids.contains(format!("{id}/{session}").as_str()))
            {
                continue;
            }
            match session_entry(item, id, &roots, extra_roots) {
                Ok(Some(mut entry)) => {
                    entry["session_queue"] = json!(reply["session_queue"] == true);
                    entry["session_steer"] =
                        json!(reply["session_steer"] == true && reply["session_interrupt"] == true);
                    sessions.push(entry);
                }
                Ok(None) => {}
                Err(error) => errors.push(json!({"agent": id, "error": error})),
            }
        }
    }
    Ok(json!({
        "ok": true,
        "recent_batch": true,
        "sessions": sessions,
        "errors": errors,
        "capabilities": capabilities,
        "current_sessions": current_sessions,
    }))
}

fn history_roots(git: &Git) -> Result<BTreeMap<String, Vec<PathBuf>>> {
    let mut roots = BTreeMap::<String, Vec<PathBuf>>::new();
    for (key, value) in git.config_local_regexp(r"^aigit-agent\.host\..*\.historyroot$")? {
        let Some(id) = key
            .strip_prefix("aigit-agent.host.")
            .and_then(|rest| rest.strip_suffix(".historyroot"))
        else {
            continue;
        };
        let path = PathBuf::from(value);
        if !absolute_history_path(&path) {
            return err("config", format!("{key} 需要不含上级跳转的绝对目录"));
        }
        roots
            .entry(id.to_owned())
            .or_default()
            .push(normalize_repo_path(path));
    }
    Ok(roots)
}

fn session_entry(
    item: &Value,
    id: &str,
    roots: &[PathBuf],
    extra_roots: &[PathBuf],
) -> std::result::Result<Option<Value>, &'static str> {
    let object = item.as_object().ok_or("会话历史条目不是对象")?;
    let session = object
        .get("session")
        .and_then(Value::as_str)
        .ok_or("会话历史缺少 session")?;
    let dir = object
        .get("dir")
        .and_then(Value::as_str)
        .ok_or("会话历史缺少 dir")?;
    if session.is_empty() || dir.is_empty() {
        return Err("会话历史的 session 或 dir 为空");
    }
    let path = Path::new(dir);
    if !absolute_history_path(path) {
        return Ok(None);
    }
    let path = normalize_repo_path(path.to_owned());
    if !roots
        .iter()
        .chain(extra_roots)
        .any(|root| path.starts_with(root))
    {
        return Ok(None);
    }
    Ok(Some(json!({
        "agent": id,
        "session": session,
        "dir": dir,
        "title": item["title"].as_str(),
        "updated_at": item["updated_at"].as_i64(),
        "ended_at": item["ended_at"].as_i64(),
        "archived": item["archived"].as_bool().unwrap_or(false),
        "idle_since": item["idle_since"].as_i64(),
    })))
}

fn absolute_history_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_root_preserves_original_directory_and_title() {
        let base = std::env::current_dir().unwrap();
        let root = base.join("former-worktree");
        let cwd = root.join("subdir");
        let item = json!({"session": "old", "dir": cwd, "title": "Saved title"});

        assert!(session_entry(&item, "claude", &[], &[]).unwrap().is_none());
        let record = session_entry(&item, "codex", &[], &[root])
            .unwrap()
            .unwrap();
        assert_eq!(record["dir"], item["dir"]);
        assert_eq!(record["title"], item["title"]);
    }
}
