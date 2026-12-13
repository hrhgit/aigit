//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::{
    is_local_machine, is_strict_local_machine, is_tracked_dir, newest_attached, read_dir_id,
};
use super::worktree::{self, Location};
use super::{WorkDir, is_in_line, reverted_status, view};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

fn worktree_base(center: &Center, gitdir: &Path, state: &super::State, main: &str) -> String {
    if main.is_empty() {
        return String::new();
    }
    let Ok((head, _)) = center.git.head_position(gitdir) else {
        return String::new();
    };
    if let Some(m) = &state.merging
        && !m.auto
        && state.applying.is_none()
        && !gitdir.join(super::write::WORK_JOURNAL).exists()
        && center.git.is_ancestor(&m.head, &head).unwrap_or(false)
    {
        return m.main.clone();
    }
    super::state::base_for_head(center, &head, main)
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
        json!({"op":"changes", "all":true, "on_disk":true, "with":["dir", "conflicts", "landings", "queue"]})
    } else {
        json!({"op":"changes", "open":true, "with":["dir"]})
    };
    let mut latest = center.ask(req)?;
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
    let mut reports = reverted_status::Reports::new(center, by_dir.values().map(Vec::as_slice))?;
    let mut found = vec![];
    for wt in worktree::list(center)? {
        if !is_tracked_dir(&wt.gitdir) {
            continue;
        }
        let id = read_dir_id(&wt.gitdir)?;
        let state = WorkDir::glance_gitdir(&wt.gitdir).unwrap_or_default();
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
        let open_attached: Vec<&Value> = history
            .iter()
            .filter(|c| c["state"] == "open" && c["dir"]["attached"] == true)
            .collect();
        let item = newest_attached(&open_attached);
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
            let status = item
                .map(|c| view::cli_dir_status(c, &main))
                .unwrap_or(Value::Null);
            let rev = reports.list(center, history, Some(reverted_status::SHOWN))?;
            let blocked = state
                .catch_up_blocked
                .visible(center, main_str, base == main_str);
            entry["reverted_total"] = json!(rev.total);
            entry["reverted_superseded"] = json!(rev.superseded);
            entry["reverted_skipped"] = json!(rev.skipped);
            entry["status"] = status;
            entry["base"] = json!(base);
            entry["reverted"] = json!(rev.items);
            entry["catch_up_blocked"] = json!(blocked.map(|b| &b.files[..]).unwrap_or(&[]));
            entry["catch_up_blocked_conflict"] = json!(blocked.is_some_and(|b| b.conflict));
            entry["catch_up_blocked_uncommitted"] = json!(blocked.is_some_and(|b| b.uncommitted));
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
pub fn close_gone(center: &Center) {
    if let Err(e) = close_detached(center) {
        eprintln!("aigit: 没能关闭脱离工作目录的改动：{}", e.message);
    }
}

fn duplicate_attached_winners<'a>(open: &'a [Value], ours: &str) -> HashMap<&'a str, &'a str> {
    let mut attached_by_dir: HashMap<&str, Vec<&Value>> = HashMap::new();
    for item in open {
        if item["ok"] == true
            && is_strict_local_machine(item, ours)
            && item["dir"]["attached"] == true
            && let Some(did) = item["dir"]["id"].as_str()
        {
            attached_by_dir.entry(did).or_default().push(item);
        }
    }
    attached_by_dir
        .into_iter()
        .filter(|(_, list)| list.len() > 1)
        .filter_map(|(did, list)| {
            let id = newest_attached(&list)?.get("id")?.as_str()?;
            Some((did, id))
        })
        .collect()
}

fn close_reason_for(
    center: &Center,
    item: &Value,
    change: &str,
    winners: &HashMap<&str, &str>,
    checked: &mut HashMap<(String, Option<String>), Location>,
) -> Option<&'static str> {
    let dir = &item["dir"];
    // A detached change needs no worktree to tell: it is closed on its
    // landings alone, `git_dir` or not.
    if dir["attached"] == false {
        return Some(if item["last_landing"].is_null() {
            "reverted"
        } else {
            "landed"
        });
    }
    let duplicate = dir["id"]
        .as_str()
        .and_then(|did| winners.get(did))
        .is_some_and(|winner| *winner != change);
    if let Some(git_dir) = dir["git_dir"].as_str() {
        let key = (git_dir.to_string(), dir["id"].as_str().map(str::to_string));
        let loc = checked.entry(key).or_insert_with_key(|(git_dir, id)| {
            worktree::locate_gitdir(center, git_dir, id.as_deref())
        });
        match loc {
            Location::Live { .. } if duplicate => Some("replaced"),
            Location::Live { .. } => None,
            Location::Unreachable { why } => {
                worktree::warn_unreachable_once(
                    &worktree::resolve_gitdir(&center.git.common, git_dir),
                    why,
                );
                None
            }
            Location::Gone => Some("gone"),
        }
    } else if duplicate {
        Some("replaced")
    } else {
        None
    }
}

fn close_detached(center: &Center) -> Result<()> {
    if center.close_gone_checked() {
        return Ok(());
    }
    let (main, open) = match center.take_pending_attached() {
        Some(pair) => pair,
        None => {
            let resp = center
                .ask(json!({"op": "changes", "open": true, "with": ["dir"], "on_disk": true}))?;
            let main = resp["main"].as_str().unwrap_or("").to_string();
            let open = resp["changes"].as_array().cloned().unwrap_or_default();
            (main, open)
        }
    };
    if open.is_empty() {
        center.cache_attached_after_close_gone(main, Vec::new());
        return Ok(());
    }
    let ours = center.machine_id()?;
    // When the same local directory has >1 open attached changes, keep only the
    // newest one and close the older ones as `replaced` (W26).
    let winners = duplicate_attached_winners(&open, &ours);
    let mut attempted_close = false;
    let mut checked: HashMap<(String, Option<String>), Location> = HashMap::new();
    for item in &open {
        if item["ok"] != true || item["last_entry_state"].as_str().is_some_and(is_in_line) {
            continue;
        }
        let Some(change) = item["id"].as_str() else {
            continue;
        };
        if !is_strict_local_machine(item, &ours) {
            continue;
        }
        let Some(reason) = close_reason_for(center, item, change, &winners, &mut checked) else {
            continue;
        };
        attempted_close = true;
        let close = json!({
            "op": "close",
            "change": change,
            "reason": reason,
            "expect": {"queued": false},
        });
        match center.ask(close) {
            Ok(_) => {}
            Err(e) if e.code == "changed" && e.data["queued"] == true => {}
            Err(e) => eprintln!("aigit: 关闭改动 {change} 失败：{}", e.message),
        }
    }
    if !attempted_close {
        let live: Vec<Value> = open
            .into_iter()
            .filter(|c| c["ok"] == true && is_local_machine(c, &ours))
            .collect();
        center.cache_attached_after_close_gone(main, live);
    }
    Ok(())
}
