//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::attached_here;
use super::worktree::{self, Location};
use super::{WorkDir, ask, items};
use aigit_core::error::Result;
use aigit_core::store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

struct OpenCenterInfo {
    title: String,
    labels: Value,
    status: Value,
}

/// The work directories of ours, each with the open change being worked on in
/// it. Both `title` and `labels` come directly from the center (`op:"latest"`),
/// never from `aigit-work.json`, so `dirs` and `show`/`status` never drift.
pub fn dirs(store: &Store, with_status: bool) -> Result<Value> {
    let req = json!({
        "op": "latest",
        "open": true,
        "queue": with_status,
        "conflicts": with_status,
    });
    let latest = ask(store, req)?;
    let main = latest["main"].clone();
    let mut open_info: HashMap<String, OpenCenterInfo> = HashMap::new();
    for item in items(&latest["changes"]) {
        if item["ok"] != true {
            continue;
        }
        let Some(id) = item["change"]["id"].as_str() else {
            continue;
        };
        let title = item["change"]["title"].as_str().unwrap_or("").to_string();
        let labels = item["version"]["labels"]
            .as_object()
            .map(|m| Value::Object(m.clone()))
            .unwrap_or_else(|| json!({}));
        let status = if with_status {
            let behind = item["version"]["base"]
                .as_str()
                .is_some_and(|b| Some(b) != main.as_str());
            json!({
                "change": item["change"],
                "version": item["version"],
                "versions": item["versions"],
                "main": main,
                "behind": behind,
                "conflicts": item["conflicts"],
                "queue": item["queue"],
                "last_landed": item["last_landed"],
            })
        } else {
            Value::Null
        };
        open_info.insert(
            id.to_string(),
            OpenCenterInfo {
                title,
                labels,
                status,
            },
        );
    }

    let mut found = vec![];
    for wt in worktree::list(store)? {
        let Some(state) = WorkDir::glance_gitdir(&wt.gitdir) else {
            continue;
        };
        let dir = wt.root.to_string_lossy().into_owned();
        let branch = wt.branch.map(|name| {
            name.strip_prefix("refs/heads/")
                .unwrap_or(&name)
                .to_string()
        });
        let (change, title, labels, status) = match state.change {
            Some(id) => match open_info.get(&id) {
                Some(info) => {
                    let title = (!info.title.is_empty()).then(|| info.title.clone());
                    (Some(id), title, info.labels.clone(), info.status.clone())
                }
                None => (None, None, json!({}), Value::Null),
            },
            None => (None, state.next_title, json!({}), Value::Null),
        };
        let mut entry = json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        });
        if with_status {
            entry["status"] = status;
        }
        found.push(entry);
    }
    if with_status {
        Ok(json!({"dirs": found, "main": main}))
    } else {
        Ok(json!({"dirs": found}))
    }
}

/// Close the changes this machine's work directories are at work on
/// (`origins.attached`) whose directory is gone.
pub fn close_gone(store: &Store) -> Result<Vec<String>> {
    let mut closed = vec![];
    let mut checked: HashMap<(String, Option<String>), Location> = HashMap::new();
    for origin in attached_here(store)? {
        let key = (origin.git_dir, origin.id);
        let loc = checked.entry(key).or_insert_with_key(|(git_dir, id)| {
            worktree::locate_gitdir(store, git_dir, id.as_deref())
        });
        match loc {
            Location::Live { .. } => continue,
            Location::Unreachable { why } => {
                worktree::warn_unreachable_once(Path::new(&origin.change), why);
                continue;
            }
            Location::Gone => {}
        }
        let close = json!({
            "op": "close",
            "change": origin.change,
            "reason": "gone",
            "unless_queued": true,
        });
        let ended = ask(store, close)?;
        if ended["change"]["state"] == "open" {
            continue;
        }
        if ended["change"]["close_reason"] == "gone" {
            closed.push(origin.change);
        }
    }
    Ok(closed)
}
