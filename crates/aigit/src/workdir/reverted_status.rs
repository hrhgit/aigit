//! Landing history for `status` and `dirs --status`, including closed changes.
use super::origin::{is_local_machine, read_dir_id};
use super::{ask, items};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn history(center: &Center, gitdir: &Path) -> Result<Vec<Value>> {
    let Some(dir) = read_dir_id(gitdir)? else {
        return Ok(Vec::new());
    };
    let result = ask(
        center,
        json!({"op":"changes", "dir_id":dir, "with":["landings","dir"], "on_disk":true}),
    )?;
    let ours = center.machine_id()?;
    Ok(items(&result["changes"])
        .filter(|c| is_local_machine(c, &ours))
        .cloned()
        .collect())
}

pub(super) fn remove_own_peers(status: &mut Value, history: &[Value]) {
    if let Some(conflicts) = status.get_mut("conflicts").and_then(Value::as_array_mut) {
        conflicts.retain(|c| !history.iter().any(|item| c["with"] == item["id"]));
    }
}

pub(super) fn reports(center: &Center, history: &[Value]) -> Result<Vec<Value>> {
    let mut reports = Vec::new();
    for change in history {
        for landing in items(&change["landings"]) {
            let Some(revert) = landing["reverted"].as_str() else {
                continue;
            };
            let commit = super::text(&landing["main_commit"]);
            let info = center.git.commit_info(&commit)?;
            let parent = match info.parents.first() {
                Some(parent) => center.git.tree_of(parent)?,
                None => center.git.empty_tree()?,
            };
            let files = center.git.changed_paths(&parent, &info.tree)?;
            let undo = center.git.commit_info(revert)?;
            // Only the last paragraph contains the machine trailers. Keep the
            // user's paragraphs and quoted Aigit-* lines in the explanation.
            let message = undo.message.trim_end();
            let (body, trailers) = message.rsplit_once("\n\n").unwrap_or(("", message));
            let reason = trailers
                .lines()
                .filter(|l| !l.starts_with("Aigit-"))
                .collect::<Vec<_>>()
                .join("\n");
            let reason = [body, &reason]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            reports.push(json!({"landing":commit, "revert_commit":revert, "change":change["id"],
                "version":landing["version"], "title":info.subject(), "reason":reason, "files":files}));
        }
    }
    Ok(reports)
}
