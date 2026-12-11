//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::{is_local_machine, is_strict_local_machine, read_dir_id};
use super::worktree::{self, Location};
use super::{WorkDir, ask, is_in_line, items, reverted_status, view};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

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

/// The work directories of ours, each with the open change being worked on in
/// it. Both `title` and `labels` come directly from the center (`op:"changes"`),
/// never from `aigit-work.json`, so `dirs` and `show`/`status` never drift.
///
/// With `with_status == true`, also attaches `"status"`, `"base"`, and
/// `"reverted"` from the directory’s landing history.
pub fn dirs(center: &Center, with_status: bool) -> Result<Value> {
    let req = if with_status {
        json!({"op":"changes", "all":true, "with":["dir", "conflicts", "landings", "queue"]})
    } else {
        json!({"op":"changes", "open":true, "with":["dir"]})
    };
    let mut latest = ask(center, req)?;
    let main = latest["main"].take();
    let main_str = main.as_str().unwrap_or("");
    let mut by_dir: HashMap<String, Vec<Value>> = HashMap::new();
    let ours = center.machine_id()?;
    for item in latest["changes"].as_array_mut().into_iter().flatten() {
        if is_local_machine(item, &ours)
            && let Some(id) = item["dir"]["id"].as_str()
        {
            by_dir.entry(id.to_owned()).or_default().push(item.take());
        }
    }
    let mut found = vec![];
    for wt in worktree::list(center)? {
        let id = read_dir_id(&wt.gitdir)?;
        let state = match WorkDir::glance_gitdir(&wt.gitdir) {
            Some(state) => state,
            None if id.is_some() => super::State::default(),
            None => continue,
        };
        let dir = wt.root.to_string_lossy().into_owned();
        let branch = wt.branch.map(|name| {
            name.strip_prefix("refs/heads/")
                .unwrap_or(&name)
                .to_string()
        });
        let history = id
            .as_ref()
            .and_then(|id| by_dir.get(id))
            .map_or(&[][..], Vec::as_slice);
        let item = history
            .iter()
            .find(|c| c["state"] == "open" && c["dir"]["attached"] == true);
        let change = item.and_then(|c| c["id"].as_str());
        let title = item
            .and_then(|c| c["title"].as_str().filter(|t| !t.is_empty()))
            .or(state.next_title.as_deref());
        let labels = item
            .and_then(|c| c["latest"]["labels"].as_object())
            .cloned()
            .unwrap_or_default();
        let mut entry = json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        });
        if with_status {
            let base = worktree_base(center, &wt.gitdir, &state, main_str);
            let mut status = item
                .map(|c| view::cli_dir_status(c, &main))
                .unwrap_or(Value::Null);
            reverted_status::remove_own_peers(&mut status, history);
            let reverted = reverted_status::reports(center, history)?;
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

/// Close local changes whose worktree disappeared or whose landing was undone
/// after the worktree had detached. Respect any concurrent landing request.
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
        let reverted = items(&item["landings"]).any(|l| l["reverted"].is_string());
        let reason = if reverted && dir["attached"] == false {
            if item["last_landing"].is_null() {
                "reverted"
            } else {
                "landed"
            }
        } else {
            let key = (git_dir.to_string(), dir["id"].as_str().map(str::to_string));
            let loc = checked.entry(key).or_insert_with_key(|(git_dir, id)| {
                worktree::locate_gitdir(center, git_dir, id.as_deref())
            });
            match loc {
                Location::Live { .. } => continue,
                Location::Unreachable { why } => {
                    worktree::warn_unreachable_once(Path::new(change), why);
                    continue;
                }
                Location::Gone if reverted && item["last_landing"].is_null() => "reverted",
                Location::Gone => "gone",
            }
        };
        attempted_close = true;
        let close = json!({
            "op": "close",
            "change": change,
            "reason": reason,
            "expect": {"queued": false},
        });
        let ended = match ask(center, close) {
            Ok(ended) => ended,
            Err(e) if e.code == "changed" && e.data["queued"] == true => continue,
            Err(e) => return Err(e),
        };
        if ended["state"] == "open" {
            continue;
        }
        if ended["close_reason"] == reason {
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
