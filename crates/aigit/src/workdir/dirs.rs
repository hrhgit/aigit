//! Listing aigit work directories (`aigit dirs`) and closing changes of gone work directories.
use super::origin::attached_here;
use super::state::dir_there;
use super::{WorkDir, ask, items};
use crate::mirror::branch::worktrees;
use aigit_core::error::Result;
use aigit_core::store::{Store, usable_dir};
use serde_json::{Value, json};
use std::collections::HashMap;

/// The work directories of ours, each with the open change being worked on in
/// it: for whoever has to find the directory that belongs to a change.
/// Read without holding any of them, checked against the center's open changes
/// so titles are filled and externally closed changes are not shown as active.
pub fn dirs(store: &Store) -> Result<Value> {
    let open = ask(store, json!({"op": "changes", "all": false}))?;
    let open_titles: HashMap<String, String> = items(&open["changes"])
        .filter_map(|c| {
            let id = c["id"].as_str()?;
            let title = c["title"].as_str().unwrap_or("");
            Some((id.to_string(), title.to_string()))
        })
        .collect();
    let mut found = vec![];
    for (dir, branch) in worktrees(store)? {
        let Ok(path) = usable_dir(&dir) else {
            continue;
        };
        let Some(state) = WorkDir::glance(store, &path) else {
            continue;
        };
        let branch = branch.map(|name| {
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
        found.push(json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        }));
    }
    Ok(json!({"dirs": found}))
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
    let mut checked: HashMap<(String, Option<String>), bool> = HashMap::new();
    for origin in attached_here(store)? {
        let key = (origin.git_dir, origin.id);
        let alive = *checked
            .entry(key)
            .or_insert_with_key(|(git_dir, id)| dir_there(store, git_dir, id.as_deref()));
        if alive {
            continue;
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
