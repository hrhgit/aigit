//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::{dir_id, is_local_machine, is_strict_local_machine};
use super::worktree::{self, Location};
use super::{WorkDir, ask, is_in_line, items, reverted_status, view};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

struct OpenCenterInfo {
    title: String,
    labels: Value,
    status: Value,
}

fn worktree_base(center: &Center, gitdir: &Path, state: &super::State, main: &str) -> String {
    if let Some(m) = &state.merging {
        return m.main.clone();
    }
    if main.is_empty() {
        return String::new();
    }
    let Ok((head, _)) = center.git.head_position(gitdir) else {
        return String::new();
    };
    center
        .git
        .merge_base(&head, main)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn collect_open_maps(
    latest: &Value,
    main: &Value,
    ours: &str,
    with_status: bool,
) -> (HashMap<String, OpenCenterInfo>, HashMap<String, Vec<Value>>) {
    let mut open_info: HashMap<String, OpenCenterInfo> = HashMap::new();
    let mut open_by_dir: HashMap<String, Vec<Value>> = HashMap::new();
    for item in items(&latest["changes"]) {
        if item["ok"] != true {
            continue;
        }
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let title = item["title"].as_str().unwrap_or("").to_string();
        let labels = item["latest"]["labels"]
            .as_object()
            .map(|m| Value::Object(m.clone()))
            .unwrap_or_else(|| json!({}));
        let status = if with_status {
            view::cli_dir_status(item, main)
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
        if with_status
            && is_local_machine(item, ours)
            && let Some(did) = item["dir"]["id"].as_str().filter(|s| !s.is_empty())
        {
            open_by_dir
                .entry(did.to_string())
                .or_default()
                .push(item.clone());
        }
    }
    (open_info, open_by_dir)
}

fn strip_dir_self_conflicts(status: &mut Value, dir_open: &[Value]) {
    if dir_open.len() <= 1 {
        return;
    }
    let Some(arr) = status["conflicts"].as_array_mut() else {
        return;
    };
    arr.retain(|c| {
        c["with"]
            .as_str()
            .is_none_or(|cid| !dir_open.iter().any(|item| item["id"].as_str() == Some(cid)))
    });
}

/// The work directories of ours, each with the open change being worked on in
/// it. Both `title` and `labels` come directly from the center (`op:"changes"`),
/// never from `aigit-work.json`, so `dirs` and `show`/`status` never drift.
///
/// With `with_status == true`, also attaches `"status"`, `"base"`, and
/// `"reverted"` (Req 2) using a single batched `op: "changes"` read.
pub fn dirs(center: &Center, with_status: bool) -> Result<Value> {
    let req = if with_status {
        json!({"op": "changes", "open": true, "with": ["dir", "conflicts", "landings", "queue"]})
    } else {
        json!({"op": "changes", "open": true})
    };
    let latest = ask(center, req)?;
    let main = latest["main"].clone();
    let main_str = main.as_str().unwrap_or("");
    let ours = if with_status {
        center.machine_id()?
    } else {
        String::new()
    };
    let (open_info, open_by_dir) = collect_open_maps(&latest, &main, &ours, with_status);

    let mut found = vec![];
    for wt in worktree::list(center)? {
        let Some(state) = WorkDir::glance_gitdir(&wt.gitdir) else {
            continue;
        };
        let dir = wt.root.to_string_lossy().into_owned();
        let branch = wt.branch.map(|name| {
            name.strip_prefix("refs/heads/")
                .unwrap_or(&name)
                .to_string()
        });
        let (change, title, labels, mut status) = match state.change.clone() {
            Some(id) => match open_info.get(&id) {
                Some(info) => {
                    let title = (!info.title.is_empty()).then(|| info.title.clone());
                    (Some(id), title, info.labels.clone(), info.status.clone())
                }
                None => (None, None, json!({}), Value::Null),
            },
            None => (None, state.next_title.clone(), json!({}), Value::Null),
        };
        let mut entry = json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        });
        if with_status {
            let base = worktree_base(center, &wt.gitdir, &state, main_str);
            let dir_open = dir_id(&wt.gitdir)
                .and_then(|did| open_by_dir.get(&did))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            strip_dir_self_conflicts(&mut status, dir_open);
            let reverted = reverted_status::collect_for_dir_entry(
                center,
                &wt.root,
                dir_open,
                &state.absorbed_reverts,
                change.as_deref(),
                &base,
                main_str,
            )?;
            entry["status"] = status;
            entry["base"] = json!(base);
            entry["reverted"] = json!(reverted);
        }
        found.push(entry);
    }
    if with_status {
        Ok(json!({"dirs": found, "main": main}))
    } else {
        Ok(json!({"dirs": found}))
    }
}

/// Close open changes on this machine (both attached and detached reopened
/// changes) whose work directory is gone.
pub fn close_gone(center: &Center) -> Result<Vec<String>> {
    let (main, open) = match center.take_pending_attached() {
        Some(pair) => pair,
        None => {
            let resp = ask(
                center,
                json!({"op": "changes", "open": true, "with": ["dir", "landings"], "on_disk": true}),
            )?;
            let main = resp["main"].as_str().unwrap_or("").to_string();
            let open = resp["changes"].as_array().cloned().unwrap_or_default();
            (main, open)
        }
    };
    if open.is_empty() {
        center.cache_attached_after_close_gone(main, Vec::new());
        return Ok(Vec::new());
    }
    let ours = center.machine_id()?;
    let mut closed = vec![];
    let mut attempted_close = false;
    let mut checked: HashMap<(String, Option<String>), Location> = HashMap::new();
    for item in &open {
        if item["ok"] != true || item["last_entry_state"].as_str().is_some_and(is_in_line) {
            continue;
        }
        let Some(change) = item["id"].as_str() else {
            continue;
        };
        let dir = &item["dir"];
        if !is_strict_local_machine(item, &ours) {
            continue;
        }
        let Some(git_dir) = dir["git_dir"].as_str() else {
            continue;
        };
        let dir_id = dir["id"].as_str().map(str::to_string);
        let key = (git_dir.to_string(), dir_id);
        let loc = checked.entry(key).or_insert_with_key(|(git_dir, id)| {
            worktree::locate_gitdir(center, git_dir, id.as_deref())
        });
        match loc {
            Location::Live { .. } => continue,
            Location::Unreachable { why } => {
                worktree::warn_unreachable_once(Path::new(change), why);
                continue;
            }
            Location::Gone => {}
        }
        attempted_close = true;
        let close = json!({
            "op": "close",
            "change": change,
            "reason": "gone",
            "expect": {"queued": false},
        });
        let ended = match ask(center, close) {
            Ok(ended) => ended,
            Err(e) if e.code == "changed" => continue,
            Err(e) => return Err(e),
        };
        if ended["state"] == "open" {
            continue;
        }
        if ended["close_reason"] == "gone" {
            closed.push(change.to_string());
        }
    }
    if !attempted_close {
        let live: Vec<Value> = open
            .into_iter()
            .filter(|c| c["ok"] == true && is_local_machine(c, &ours))
            .collect();
        center.cache_attached_after_close_gone(main, live);
    }
    Ok(closed)
}
