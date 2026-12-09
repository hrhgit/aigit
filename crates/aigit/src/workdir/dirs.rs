//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::attached_here;
use super::worktree::{self, Location};
use super::{WorkDir, ask, items};
use aigit_core::error::Result;
use aigit_core::store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// The work directories of ours, each with the open change being worked on in
/// it: for whoever has to find the directory that belongs to a change.
/// Read without holding any of them, checked against the center's open changes
/// so titles are filled and externally closed changes are not shown as active.
/// With `with_status`, fetches all open changes' latest version, `queue`
/// (`last_entry`), `last_landed`, and `conflicts` in one kernel read and
/// attaches `status` to each directory (plus top-level `main`).
pub fn dirs(store: &Store, with_status: bool) -> Result<Value> {
    let mut main = Value::Null;
    let mut open_titles: HashMap<String, String> = HashMap::new();
    let mut open_status: HashMap<String, Value> = HashMap::new();
    if with_status {
        let req = json!({"op": "latest", "open": true, "queue": true, "conflicts": true});
        let latest = ask(store, req)?;
        main = latest["main"].clone();
        for item in items(&latest["changes"]) {
            if item["ok"] != true {
                continue;
            }
            let Some(id) = item["change"]["id"].as_str() else {
                continue;
            };
            let title = item["change"]["title"].as_str().unwrap_or("");
            open_titles.insert(id.to_string(), title.to_string());
            let behind = item["version"]["base"]
                .as_str()
                .is_some_and(|b| Some(b) != main.as_str());
            open_status.insert(
                id.to_string(),
                json!({
                    "change": item["change"],
                    "version": item["version"],
                    "versions": item["versions"],
                    "main": main,
                    "behind": behind,
                    "conflicts": item["conflicts"],
                    "queue": item["queue"],
                    "last_landed": item["last_landed"],
                }),
            );
        }
    } else {
        let open = ask(store, json!({"op": "changes", "all": false}))?;
        for c in items(&open["changes"]) {
            if let Some(id) = c["id"].as_str() {
                let title = c["title"].as_str().unwrap_or("");
                open_titles.insert(id.to_string(), title.to_string());
            }
        }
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
        let (change, title, labels) = match state.change {
            Some(id) => match open_titles.get(&id) {
                Some(center_title) => {
                    let title = if !center_title.is_empty() {
                        Some(center_title.clone())
                    } else {
                        state.title
                    };
                    (Some(id), title, state.labels)
                }
                None => (None, None, Default::default()),
            },
            None => (None, state.title, state.labels),
        };
        let mut entry = json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        });
        if with_status {
            let st = change
                .as_deref()
                .and_then(|id| open_status.get(id))
                .cloned()
                .unwrap_or(Value::Null);
            entry["status"] = st;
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
/// (`origins.attached`, the record `worked_here` reads too) whose directory
/// is gone: git no
/// longer has the directory (`git worktree remove`, or `git worktree prune`
/// after it was deleted), or the one there now is a later one of the same
/// name (it has another id, or none). What a directory remembers is not
/// asked: that may be lost, or put back to an older copy, while the
/// directory is the same one (`worked_here`). The side that published a
/// change ends it; a change that came from another machine (`aigit
/// request`) is not noted here and is ended there. A change with a landing
/// asked for is left to what comes of it, in the same write that would end
/// it. Nothing is asked of git: one look in the database and, for each noted
/// change, one at a file.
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
            continue; // a landing of it is asked for
        }
        if ended["change"]["close_reason"] == "gone" {
            closed.push(origin.change);
        }
    }
    Ok(closed)
}
