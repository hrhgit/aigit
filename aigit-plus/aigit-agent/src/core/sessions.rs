//! Read the persisted session indexes exposed by the bundled host adapters.

use crate::{extension, hosts};
use aigit_plugin_kit::{
    Result, err,
    git::{Git, normalize_repo_path},
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Query every bundled host. One unavailable host does not hide records from
/// the other hosts, while the structured error remains visible to callers.
pub fn command(cwd: &Path) -> Value {
    collect(cwd, None).unwrap_or_else(|error| {
        json!({"ok":false,"error":error.code,"message":error.message,"sessions":[],"errors":[]})
    })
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
                    entry["session_steer"] = json!(reply["session_steer"] == true);
                    sessions.push(entry);
                }
                Ok(None) => {}
                Err(error) => errors.push(json!({"agent": id, "error": error})),
            }
        }
    }
    Ok(json!({
        "ok": true,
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
