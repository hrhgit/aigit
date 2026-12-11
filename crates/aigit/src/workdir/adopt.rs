//! Recovering lost local/center version state (`recall`, `center_lost`,
//! `newest_kept`) and adopting collaborator versions (`adopt`).
use super::WorkDir;
use super::recover_files::{Action, Taken, WritePhase, WriteStep};
use super::state::TreeMove;
use crate::center::Center;
use aigit_core::error::{Error, Result};
use aigit_core::git::trailers;
use serde_json::{Value, json};

/// Minimal version metadata parsed from `op: "changes"` (`with: ["versions"]`).
#[derive(Clone, Debug)]
pub(super) struct VersionMeta {
    pub commit: String,
    pub tree: String,
    pub base: String,
    pub head: Option<String>,
    pub agent: Option<String>,
    pub machine_id: Option<String>,
}

/// One change's state, title, latest labels, and recorded versions in sequence
/// order, fetched via `op: "changes"` (`on_disk: true`).
#[derive(Clone, Debug)]
pub(super) struct ChangeVersions {
    pub state: String,
    pub title: String,
    pub latest_labels: Value,
    pub versions: Vec<VersionMeta>,
    /// `(main_commit, version)` of each landing, in trunk order (only with versions).
    pub landings: Vec<(String, String)>,
}

impl ChangeVersions {
    /// Which version the files here were made from when this directory lost
    /// `aigit-work.json`: prefer the newest version published by this directory
    /// itself (`head` set and matching `machine_id`) so discarded or edited own
    /// versions are never resurrected or falsely conflicted (W04); if newer
    /// collaborator versions follow it, match exact tree among them first.
    pub(super) fn own_version(
        &self,
        center: &Center,
        tree: &str,
        base: &str,
        our_machine_id: &str,
    ) -> Result<Option<&VersionMeta>> {
        if let Some(own_idx) = self
            .versions
            .iter()
            .rposition(|v| v.head.is_some() && v.machine_id.as_deref() == Some(our_machine_id))
        {
            let tail = &self.versions[own_idx..];
            if tail.len() > 1 {
                let by_tree = tail
                    .iter()
                    .rev()
                    .find(|v| v.tree == tree && v.base == base)
                    .or_else(|| tail.iter().rev().find(|v| v.tree == tree));
                if by_tree.is_some() {
                    return Ok(by_tree);
                }
            }
            return Ok(Some(&self.versions[own_idx]));
        }
        let by_tree = (self.versions.iter().rev())
            .find(|v| v.tree == tree && v.base == base)
            .or_else(|| self.versions.iter().rev().find(|v| v.tree == tree));
        if by_tree.is_some() {
            return Ok(by_tree);
        }
        for (main_commit, version) in self.landings.iter().rev() {
            if center.git.is_ancestor(main_commit, base)? {
                return Ok(self.versions.iter().find(|v| &v.commit == version));
            }
        }
        Ok(self.versions.first())
    }
}

fn parse_change_versions(item: &Value, with_versions: bool) -> ChangeVersions {
    let parse_ver = |v: &Value| -> VersionMeta {
        VersionMeta {
            commit: v["commit"].as_str().unwrap_or("").to_string(),
            tree: v["tree"].as_str().unwrap_or("").to_string(),
            base: v["base"].as_str().unwrap_or("").to_string(),
            head: v["head"].as_str().map(str::to_string),
            agent: v["who"]["agent"].as_str().map(str::to_string),
            machine_id: v["who"]["machine_id"].as_str().map(str::to_string),
        }
    };
    let versions = if with_versions {
        item["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(parse_ver)
            .collect()
    } else if item["latest"].is_object() {
        vec![parse_ver(&item["latest"])]
    } else {
        vec![]
    };
    ChangeVersions {
        state: item["state"].as_str().unwrap_or("").to_string(),
        title: item["title"].as_str().unwrap_or("").to_string(),
        latest_labels: item["latest"]["labels"].clone(),
        versions,
        landings: super::items(&item["landings"])
            .filter_map(|l| {
                Some((
                    l["main_commit"].as_str()?.to_string(),
                    l["version"].as_str()?.to_string(),
                ))
            })
            .collect(),
    }
}

/// Fetch one change's state, title, latest labels, and optionally all versions
/// via `op: "changes"` (`on_disk: true`). Returns `Ok(None)` when absent.
pub(super) fn fetch_change_versions(
    center: &Center,
    change: &str,
    with_versions: bool,
) -> Result<Option<ChangeVersions>> {
    if !with_versions && let Some(item) = center.cached_attached_item(change) {
        return Ok(Some(parse_change_versions(&item, false)));
    }
    let req = if with_versions {
        json!({"op": "changes", "ids": [change], "with": ["versions", "landings"], "on_disk": true})
    } else {
        json!({"op": "changes", "ids": [change], "on_disk": true})
    };
    let resp = center.ask(req)?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(None);
    };
    if item["ok"] != true {
        if item["error"] == "not_found" {
            return Ok(None);
        }
        return Err(super::view::item_err(item));
    }
    Ok(Some(parse_change_versions(item, with_versions)))
}

pub(super) enum Adopt {
    /// Nothing to adopt.
    No,
    /// Taken in; the files now contain this tree.
    Done(String),
    Conflict(Vec<String>),
}

impl WorkDir {
    /// Note `version`, made of `tree` on `base`, as the last one recorded here.
    pub(super) fn note_last_with_index(
        &mut self,
        version: &str,
        tree: &str,
        base: &str,
        head: Option<&str>,
        index_head: Option<&str>,
    ) -> Result<()> {
        self.state.last_version = Some(version.to_string());
        self.state.last_tree = Some(tree.to_string());
        self.state.last_base = Some(base.to_string());
        self.state.last_head = head.map(str::to_string);
        if let Some(head) = index_head {
            self.state.index.set(tree, head, base);
        }
        self.save()
    }

    /// The same for a version read from the center (`VersionMeta`).
    pub(super) fn note_meta(&mut self, v: &VersionMeta) -> Result<()> {
        self.note_last_with_index(&v.commit, &v.tree, &v.base, v.head.as_deref(), None)
    }

    /// Recover `last_version` when this directory is bound to `change` without
    /// a locally recorded version (e.g. lost `aigit-work.json` or crash before
    /// `save()`).
    pub(super) fn recall(&mut self, center: &Center, tree: &str, base: &str) -> Result<()> {
        let (None, Some(change)) = (&self.state.last_version, self.state.change.clone()) else {
            return Ok(());
        };
        let Some(cv) = fetch_change_versions(center, &change, true)? else {
            return Ok(());
        };
        if cv.state != "open" || cv.versions.is_empty() {
            return Ok(());
        }
        let ours = center.machine_id()?;
        if let Some(matched) = cv.own_version(center, tree, base, &ours)? {
            self.note_meta(matched)?;
        }
        Ok(())
    }

    /// When the center has lost the version noted here last, or the whole
    /// change, the versions of it that it still has (`None`: not lost).
    pub(super) fn center_lost(
        &self,
        center: &Center,
        change: &str,
    ) -> Result<Option<Vec<VersionMeta>>> {
        let Some(mine) = self.state.last_version.as_deref() else {
            return Ok(None);
        };
        let all = fetch_change_versions(center, change, true)?
            .map(|cv| cv.versions)
            .unwrap_or_default();
        if all.iter().any(|v| v.commit == mine) {
            return Ok(None);
        }
        Ok(Some(all))
    }

    /// Of the versions published from here, the newest one still present in
    /// `all`, walking back along `Aigit-Previous`.
    pub(super) fn newest_kept(&self, center: &Center, all: &[VersionMeta]) -> Option<VersionMeta> {
        let mut at = self.state.last_version.clone();
        for _ in 0..64 {
            let commit = at?;
            if let Some(kept) = all.iter().find(|v| v.commit == commit) {
                return Some(kept.clone());
            }
            let info = center.git.commit_info(&commit).ok()?;
            at = trailers(&info.message, aigit_core::trailers::PREVIOUS).pop();
        }
        None
    }

    /// The change continues from what the center still has (`latest`; `None`:
    /// center lost the whole change).
    pub(super) fn go_on_from(&mut self, latest: Option<&str>) -> Result<()> {
        self.state.last_version = latest.map(str::to_string);
        self.state.last_tree = None;
        self.state.last_base = None;
        self.state.last_head = None;
        self.save()
    }

    /// Someone else published a newer version of this directory's change.
    /// Merge it into the worktree files using 3-way merge.
    /// Returns `(Adopt, Option<ChangeVersions>)` so `sync` can reuse the
    /// already-fetched change info in `publish` without a duplicate query.
    pub(super) fn adopt(
        &mut self,
        center: &Center,
        tree: &str,
        base: &str,
        markers: bool,
    ) -> Result<(Adopt, Option<ChangeVersions>)> {
        let Some(change) = self.state.change.clone() else {
            return Ok((Adopt::No, None));
        };
        if let Some(mine) = self.state.last_version.as_deref()
            && let Some(item) = center.cached_attached_item(&change)
            && item["state"] == "open"
            && item["latest"]["commit"].as_str() == Some(mine)
        {
            return Ok((Adopt::No, Some(parse_change_versions(&item, false))));
        }
        let Some(cv) = fetch_change_versions(center, &change, true)? else {
            if self.state.last_version.is_some() {
                self.go_on_from(None)?;
            }
            return Ok((Adopt::No, None));
        };
        if self.state.last_version.is_none() && cv.state == "open" {
            let ours = center.machine_id()?;
            if let Some(matched) = cv.own_version(center, tree, base, &ours)? {
                let matched = matched.clone();
                self.note_meta(&matched)?;
            }
        }
        if cv.state != "open" {
            // Closed mid-flight: handled in the single closed handler inside `publish`.
            return Ok((Adopt::No, Some(cv)));
        }
        let Some(latest) = cv.versions.last() else {
            return Ok((Adopt::No, Some(cv)));
        };
        let commit = latest.commit.as_str();
        if self.state.last_version.as_deref() == Some(commit) {
            return Ok((Adopt::No, Some(cv)));
        }
        if let Some(mine) = self.state.last_version.as_deref()
            && !cv.versions.iter().any(|v| v.commit == mine)
        {
            match self.newest_kept(center, &cv.versions) {
                Some(kept) if kept.commit == commit => {
                    self.go_on_from(Some(commit))?;
                    return Ok((Adopt::No, Some(cv)));
                }
                Some(kept) => self.note_meta(&kept)?,
                None => {
                    let e = Error::new(
                        "stale",
                        "中心丢了这个目录记下的版本，它现在最新的一版又接不上这里还在中心的版本；可以用 aigit new 从现在的文件另起一个改动",
                    );
                    return Err(e.with(json!({"latest": commit})));
                }
            }
        }
        let Some(mine) = self.state.last_version.clone() else {
            return Ok((Adopt::No, Some(cv)));
        };
        let my_base = self
            .state
            .last_base
            .clone()
            .unwrap_or_else(|| base.to_string());
        if !center.git.is_ancestor(&my_base, &latest.base)? {
            let e = Error::new(
                "stale",
                "这个改动有别人发的新版本，但它基于更旧的主干，接不上；可以用 aigit new 从现在的文件另起一个改动",
            );
            return Err(e.with(json!({"latest": commit})));
        }
        let merged = center.merge_trees(&mine, tree, &latest.tree)?;
        if !merged.clean() && !markers {
            return Ok((Adopt::Conflict(merged.conflicts), None));
        }
        let taken = Taken::from(latest);
        let merging = (!center.git.is_ancestor(&latest.base, base)?).then(|| latest.base.clone());
        self.write_adopted(center, tree, &merged.tree, merged.conflicts, taken, merging)?;
        Ok((Adopt::Done(merged.tree), None))
    }

    fn write_adopted(
        &mut self,
        center: &Center,
        from_tree: &str,
        to_tree: &str,
        conflicts: Vec<String>,
        taken: Taken,
        merging: Option<String>,
    ) -> Result<()> {
        let head = self.head()?;
        let step = WriteStep {
            branch: self.branch()?,
            from: head.clone(),
            to: head,
            files: TreeMove {
                from: from_tree.into(),
                to: to_tree.into(),
            },
            action: Action::Adopt {
                version: taken.clone(),
                conflicts: conflicts.clone(),
                merging: merging.clone(),
            },
            phase: WritePhase::Writing,
            trunk_main: None,
            staged: Vec::new(),
        };
        self.write_step(&step, "adopt_before_files")?;
        if let Some(main) = merging {
            self.merging_in(main, false)?;
        }
        self.set_unresolved(center, to_tree, conflicts)?;
        self.note_taken(&taken)?;
        self.clear_write_step()
    }

    /// Note a version taken into the files as the last one recorded here.
    pub(super) fn note_taken(&mut self, v: &Taken) -> Result<()> {
        self.note_last_with_index(&v.commit, &v.tree, &v.base, v.head.as_deref(), None)
    }
}

impl From<&VersionMeta> for Taken {
    fn from(v: &VersionMeta) -> Self {
        Taken {
            commit: v.commit.clone(),
            tree: v.tree.clone(),
            base: v.base.clone(),
            head: v.head.clone(),
        }
    }
}
