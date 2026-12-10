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
pub(crate) fn dir_id(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join(DIR_ID)).ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// Whether `item`'s recorded `dir.machine` belongs to this machine (missing or
/// empty machine counts as local for legacy/minimal center records).
pub(super) fn is_local_machine(item: &Value, machine: &str) -> bool {
    item["dir"]["machine"]
        .as_str()
        .is_none_or(|m| m.is_empty() || m == machine)
}

/// Whether `item`'s recorded `dir.machine` strictly equals `machine` (required
/// before closing a change as `gone`).
pub(super) fn is_strict_local_machine(item: &Value, machine: &str) -> bool {
    item["dir"]["machine"].as_str() == Some(machine)
}

/// Whether `item` is an `ok` change belonging to `dir_id` on this machine.
pub(super) fn is_local_dir(item: &Value, dir_id: &str, machine: &str) -> bool {
    item["ok"] == true
        && item["dir"]["id"].as_str() == Some(dir_id)
        && is_local_machine(item, machine)
}

/// All open changes on this machine whose recorded `dir.id` matches `dir_id`
/// (both `dir.attached == true` and detached reopened changes), together with
/// the snapshot `main` commit. Reuses the fresh same-command cache when available.
pub(super) fn open_for_dir(center: &Center, dir_id: &str) -> Result<(String, Vec<Value>)> {
    open_for_dir_at(center, dir_id, None)
}

/// Same as [`open_for_dir`], but bypasses the same-command cache if its `main`
/// differs from `expected_main`.
pub(super) fn open_for_dir_at(
    center: &Center,
    dir_id: &str,
    expected_main: Option<&str>,
) -> Result<(String, Vec<Value>)> {
    if let Some(hit) = center.cached_open_for_dir(dir_id, expected_main) {
        return Ok(hit);
    }
    open_for_dir_fresh(center, dir_id)
}

/// Fresh kernel query for all open changes belonging to `dir_id` on this
/// machine, bypassing any same-command cache.
pub(super) fn open_for_dir_fresh(center: &Center, dir_id: &str) -> Result<(String, Vec<Value>)> {
    let resp = center.ask(json!({
        "op": "changes",
        "open": true,
        "dir_id": dir_id,
        "with": ["dir", "landings"],
        "on_disk": true,
    }))?;
    let main = resp["main"].as_str().unwrap_or("").to_string();
    let raw = resp["changes"].as_array().cloned().unwrap_or_default();
    if raw.is_empty() {
        return Ok((main, Vec::new()));
    }
    let ours = center.machine_id()?;
    let items = raw
        .into_iter()
        .filter(|c| is_local_dir(c, dir_id, &ours))
        .collect();
    Ok((main, items))
}

/// Whether the work directory a change was published from (`dir` of `show`) is
/// gone, using `worktree::locate_gitdir`. `None`: another machine, no `git_dir`,
/// or `Location::Unreachable` (cannot determine whether gone).
fn origin_gone(center: &Center, dir: &Value) -> Option<bool> {
    let ours = center.machine_id().ok()?;
    if dir["machine"].as_str() != Some(ours.as_str()) {
        return None;
    }
    let git_dir = dir["git_dir"].as_str()?;
    match super::worktree::locate_gitdir(center, git_dir, dir["id"].as_str()) {
        super::worktree::Location::Live { .. } => Some(false),
        super::worktree::Location::Gone => Some(true),
        super::worktree::Location::Unreachable { .. } => None,
    }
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
