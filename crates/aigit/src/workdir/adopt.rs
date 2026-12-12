//! Recovering lost local/center version state (`recall`, `center_lost`,
//! `newest_kept`) and adopting collaborator versions (`adopt`).
use super::WorkDir;
use super::recover_files::{Action, Taken, WriteStep};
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

/// Whether `commit` lies in `head`'s ancestry, treating commits absent from
/// this repository (e.g. from another machine or pruned) as not in history.
fn is_in_history(center: &Center, commit: &str, head: &str) -> Result<bool> {
    if commit == head {
        return Ok(true);
    }
    match center.git.is_ancestor(commit, head) {
        Ok(yes) => Ok(yes),
        Err(e) => {
            if center.git.rev(commit)?.is_none() {
                Ok(false)
            } else {
                Err(e)
            }
        }
    }
}

impl ChangeVersions {
    /// Single rule for which version of this change a directory at `dir_head`
    /// currently carries: among `self.versions`, take the newest version that
    /// either was published from this directory (`head` is in `dir_head`'s
    /// history on this machine) or already reached this directory through
    /// trunk (any landing commit of that version, live or reverted, is in
    /// `dir_head`'s history).
    ///
    /// `cached` (`aigit-work.json`'s `last_version`) is only a cache: if it is
    /// in `self.versions` and newer than the computed version, keep it; if
    /// older or absent, use the computed version.
    pub(super) fn carried_version(
        &self,
        center: &Center,
        dir_head: &str,
        our_machine_id: &str,
        cached: Option<&str>,
    ) -> Result<Option<&VersionMeta>> {
        let cached_idx = cached.and_then(|c| self.versions.iter().position(|v| v.commit == c));
        let start = cached_idx.map_or(0, |ci| ci + 1);
        for v in self.versions[start..].iter().rev() {
            if v.machine_id.as_deref() == Some(our_machine_id)
                && let Some(h) = v.head.as_deref()
                && is_in_history(center, h, dir_head)?
            {
                return Ok(Some(v));
            }
            for (main_commit, version) in &self.landings {
                if version == &v.commit && is_in_history(center, main_commit, dir_head)? {
                    return Ok(Some(v));
                }
            }
        }
        Ok(cached_idx.map(|ci| &self.versions[ci]))
    }
}

pub(super) fn parse_change_versions(item: &Value, with_versions: bool) -> ChangeVersions {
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

/// Fast cache hit when `mine` is already the open change's latest version
/// in this command's attached-changes snapshot.
fn cached_at_latest(center: &Center, change: &str, mine: Option<&str>) -> Option<Value> {
    let mine = mine?;
    let item = center.cached_attached_item(change)?;
    (item["state"] == "open" && item["latest"]["commit"].as_str() == Some(mine)).then_some(item)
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

    /// Which version of `change` this directory currently carries, for bounding
    /// kernel `op: "merge"` (`version` parameter) so later landings not yet in
    /// this worktree do not raise the effective base.
    pub(super) fn carried_version_for(
        &self,
        center: &Center,
        change: &str,
    ) -> Result<Option<String>> {
        let cached = (self.state.change.as_deref() == Some(change))
            .then_some(self.state.last_version.as_deref())
            .flatten();
        if cached_at_latest(center, change, cached).is_some() {
            return Ok(cached.map(str::to_string));
        }
        let Some(cv) = fetch_change_versions(center, change, true)? else {
            return Ok(None);
        };
        if cv.versions.is_empty() {
            return Ok(None);
        }
        let head = self.head()?;
        let ours = center.machine_id()?;
        Ok(cv
            .carried_version(center, &head, &ours, cached)?
            .map(|v| v.commit.clone()))
    }

    /// Refresh cached `last_version` from `carried_version` when missing (e.g.
    /// lost `aigit-work.json`) or older than what this directory already carries
    /// through trunk, leaving center-lost `last_version` intact for `newest_kept`.
    pub(super) fn recall(&mut self, center: &Center) -> Result<Option<ChangeVersions>> {
        let Some(change) = self.state.change.clone() else {
            return Ok(None);
        };
        if let Some(item) = cached_at_latest(center, &change, self.state.last_version.as_deref()) {
            return Ok(Some(parse_change_versions(&item, false)));
        }
        let Some(cv) = fetch_change_versions(center, &change, true)? else {
            return Ok(None);
        };
        if cv.state != "open" || cv.versions.is_empty() {
            return Ok(Some(cv));
        }
        // Leave center-lost `last_version` alone so power-cut recovery (`newest_kept`)
        // handles it instead of silently rewinding.
        if let Some(mine) = self.state.last_version.as_deref()
            && !cv.versions.iter().any(|v| v.commit == mine)
        {
            return Ok(Some(cv));
        }
        let head = self.head()?;
        let ours = center.machine_id()?;
        if let Some(matched) = cv
            .carried_version(center, &head, &ours, self.state.last_version.as_deref())?
            .cloned()
            && self.state.last_version.as_deref() != Some(matched.commit.as_str())
        {
            self.note_meta(&matched)?;
        }
        Ok(Some(cv))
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
        if let Some(item) = cached_at_latest(center, &change, self.state.last_version.as_deref()) {
            return Ok((Adopt::No, Some(parse_change_versions(&item, false))));
        }
        let Some(cv) = fetch_change_versions(center, &change, true)? else {
            if self.state.last_version.is_some() {
                self.go_on_from(None)?;
            }
            return Ok((Adopt::No, None));
        };
        if cv.state != "open" {
            // Closed mid-flight: handled in the single closed handler inside `publish`.
            return Ok((Adopt::No, Some(cv)));
        }
        let Some(latest) = cv.versions.last() else {
            return Ok((Adopt::No, Some(cv)));
        };
        let commit = latest.commit.as_str();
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
        let head = self.head()?;
        let ours = center.machine_id()?;
        let carried = cv
            .carried_version(center, &head, &ours, self.state.last_version.as_deref())?
            .cloned();
        if let Some(ref matched) = carried
            && self.state.last_version.as_deref() != Some(matched.commit.as_str())
        {
            self.note_meta(matched)?;
        }
        if carried.as_ref().map(|v| v.commit.as_str()) == Some(commit) {
            return Ok((Adopt::No, Some(cv)));
        }
        let my_base = carried
            .as_ref()
            .map(|v| v.base.as_str())
            .or(self.state.last_base.as_deref())
            .unwrap_or(base);
        if !center.git.is_ancestor(my_base, &latest.base)? {
            let e = Error::new(
                "stale",
                "这个改动有别人发的新版本，但它基于更旧的主干，接不上；可以用 aigit new 从现在的文件另起一个改动",
            );
            return Err(e.with(json!({"latest": commit})));
        }
        let merge_base = carried.as_ref().map(|v| v.commit.as_str()).unwrap_or(base);
        let merged = center.merge_trees(merge_base, tree, &latest.tree)?;
        if !merged.clean() && !markers {
            return Ok((Adopt::Conflict(merged.conflicts), None));
        }
        let merged_tree = if merged.conflicts.is_empty() {
            merged.tree
        } else {
            let branch = self.branch()?;
            let ours_label = branch
                .as_deref()
                .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b))
                .unwrap_or("HEAD");
            let base_label = format!("base ({})", &merge_base[..merge_base.len().min(8)]);
            let theirs_label = format!("version ({})", &commit[..commit.len().min(8)]);
            super::markers::relabel_conflict_markers(
                &center.git,
                &merged.tree,
                &merged.conflicts,
                ours_label,
                &base_label,
                &theirs_label,
            )?
        };
        let taken = Taken::from(latest);
        let merging = (!center.git.is_ancestor(&latest.base, base)?).then(|| latest.base.clone());
        self.write_adopted(center, tree, &merged_tree, merged.conflicts, taken, merging)?;
        Ok((Adopt::Done(merged_tree), None))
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
            git_dir: Some(self.git_dir_rel(center)),
            branch: self.branch()?,
            from: head.clone(),
            to: head,
            files: TreeMove {
                from: from_tree.into(),
                to: to_tree.into(),
            },
            action: Action::Adopt {
                version: taken.clone(),
            },
            index: None,
        };
        self.write_step(&step, "adopt_before_files")?;
        if let Some(main) = merging {
            self.merging_in(main, false)?;
        }
        self.set_unresolved(center, to_tree, Some((from_tree, &taken.tree)), conflicts)?;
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
