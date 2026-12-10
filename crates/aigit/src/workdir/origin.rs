//! Work-directory identity (`aigit-dir-id`), center attachment queries, and
//! `dir.gone` enrichment for `show`/`latest`.
use super::WorkDir;
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::names;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// In a work directory's git directory: an id of its own, made when it first
/// publishes. A directory made later under the same name has another one.
pub(super) const DIR_ID: &str = "aigit-dir-id";

/// The id of the work directory whose git directory is `gitdir`, if it has one.
pub(super) fn dir_id(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join(DIR_ID)).ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// The open changes the work directory with `dir_id` on this machine is at work on.
pub(super) fn attached_to(center: &Center, dir_id: &str) -> Result<Vec<String>> {
    if let Some(ids) = center.cached_attached_to(dir_id) {
        return Ok(ids);
    }
    let resp = center.ask(json!({
        "op": "changes",
        "open": true,
        "attached": true,
        "dir_id": dir_id,
        "on_disk": true,
    }))?;
    Ok(resp["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .take(2)
        .collect())
}

/// Whether the work directory a change was published from (`dir` of `show`) is
/// gone, using `worktree::locate_gitdir`. `None`: another machine or no `git_dir`.
fn origin_gone(center: &Center, dir: &Value) -> Option<bool> {
    let ours = center.machine_id().ok()?;
    if dir["machine"].as_str() != Some(ours.as_str()) {
        return None;
    }
    let git_dir = dir["git_dir"].as_str()?;
    Some(matches!(
        super::worktree::locate_gitdir(center, git_dir, dir["id"].as_str()),
        super::worktree::Location::Gone
    ))
}

/// `show`/`latest`'s answer, enriched with whether the directory of the change
/// is gone (`dir.gone`; `null` when this machine cannot tell).
pub fn tell_gone(center: &Center, shown: &mut Value) {
    if shown["dir"].is_object() {
        let gone = origin_gone(center, &shown["dir"]);
        shown["dir"]["gone"] = json!(gone);
    }
}

impl WorkDir {
    /// Build the `dir` origin object sent to the kernel along with `publish`:
    /// machine, worktree path, git directory (relative to common dir), and id.
    pub(super) fn own(&self, center: &Center) -> Result<Value> {
        let id = match dir_id(&self.gitdir) {
            Some(id) => id,
            None => {
                let id = names::new_id()?;
                let tmp = self.gitdir.join(format!("{DIR_ID}.tmp"));
                fs::write(&tmp, &id)?;
                fs::rename(&tmp, self.gitdir.join(DIR_ID))?;
                id
            }
        };
        let dir = match self.gitdir.strip_prefix(&center.git.common) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => self.gitdir.to_string_lossy().into_owned(),
        };
        Ok(json!({
            "machine": center.machine_id()?,
            "path": self.root.to_string_lossy(),
            "git_dir": dir,
            "id": id,
        }))
    }
}
