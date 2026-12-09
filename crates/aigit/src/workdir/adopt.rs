//! Recovering lost local/center version state (`recall`, `center_lost`,
//! `newest_kept`) and adopting collaborator versions (`adopt`).
use super::WorkDir;
use aigit_core::error::{Error, Result};
use aigit_core::git::trailers;
use aigit_core::publish::VersionMeta;
use aigit_core::store::Store;
use serde_json::json;

pub(super) enum Adopt {
    /// Nothing to adopt.
    No,
    /// Taken in; the files now contain this tree.
    Done(String),
    Conflict(Vec<String>),
}

impl WorkDir {
    /// Note `version`, made of `tree` on `base`, as the last one recorded here.
    pub(super) fn note_last(
        &mut self,
        version: &str,
        tree: &str,
        base: &str,
        head: Option<&str>,
    ) -> Result<()> {
        self.note_last_with_index(version, tree, base, head, None)
    }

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

    /// The same for a version read directly from the center (`VersionMeta`).
    pub(super) fn note_meta(&mut self, v: &VersionMeta) -> Result<()> {
        self.note_last(&v.commit, &v.tree, &v.base, v.head.as_deref())
    }

    /// Recover `last_version` when this directory is bound to `change` without
    /// a locally recorded version (e.g. lost `aigit-work.json` or crash before
    /// `save()`).
    ///
    /// First matches the current file tree against all versions of `change`
    /// (preferring same `base`, then newest match). If none matches, treats
    /// this directory as starting from the first version so later collaborator
    /// versions are 3-way merged by `adopt` without overwriting them
    /// (`docs/core/merge.md`).
    pub(super) fn recall(&mut self, store: &Store, tree: &str, base: &str) -> Result<()> {
        let (None, Some(change)) = (&self.state.last_version, self.state.change.clone()) else {
            return Ok(());
        };
        let Some(cv) = store.change_versions(&change)? else {
            return Ok(());
        };
        if cv.state != "open" || cv.versions.is_empty() {
            return Ok(());
        }
        let matched = cv
            .versions
            .iter()
            .rev()
            .find(|v| v.tree == tree && v.base == base)
            .or_else(|| cv.versions.iter().rev().find(|v| v.tree == tree))
            .unwrap_or(&cv.versions[0]);
        self.note_meta(matched)?;
        Ok(())
    }

    /// When the center has lost the version noted here last, or the whole
    /// change, the versions of it that it still has (`None`: not lost).
    pub(super) fn center_lost(
        &self,
        store: &Store,
        change: &str,
    ) -> Result<Option<Vec<VersionMeta>>> {
        let Some(mine) = self.state.last_version.as_deref() else {
            return Ok(None);
        };
        let all = store
            .change_versions(change)?
            .map(|cv| cv.versions)
            .unwrap_or_default();
        if all.iter().any(|v| v.commit == mine) {
            return Ok(None);
        }
        Ok(Some(all))
    }

    /// Of the versions published from here, the newest one still present in
    /// `all`, walking back along `Aigit-Previous`.
    pub(super) fn newest_kept(&self, store: &Store, all: &[VersionMeta]) -> Option<VersionMeta> {
        let mut at = self.state.last_version.clone();
        for _ in 0..64 {
            let commit = at?;
            if let Some(kept) = all.iter().find(|v| v.commit == commit) {
                return Some(kept.clone());
            }
            let info = store.git.commit_info(&commit).ok()?;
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
    pub(super) fn adopt(
        &mut self,
        store: &Store,
        tree: &str,
        base: &str,
        markers: bool,
    ) -> Result<Adopt> {
        self.recall(store, tree, base)?;
        let Some(change) = self.state.change.clone() else {
            return Ok(Adopt::No);
        };
        let Some(cv) = store.change_versions(&change)? else {
            if self.state.last_version.is_some() {
                self.go_on_from(None)?;
            }
            return Ok(Adopt::No);
        };
        if cv.state != "open" {
            // Closed mid-flight: handled in the single closed handler inside `publish`.
            return Ok(Adopt::No);
        }
        let Some(latest) = cv.versions.last() else {
            return Ok(Adopt::No);
        };
        let commit = latest.commit.as_str();
        if self.state.last_version.as_deref() == Some(commit) {
            return Ok(Adopt::No);
        }
        if let Some(mine) = self.state.last_version.as_deref()
            && !cv.versions.iter().any(|v| v.commit == mine)
        {
            match self.newest_kept(store, &cv.versions) {
                Some(kept) if kept.commit == commit => {
                    self.go_on_from(Some(commit))?;
                    return Ok(Adopt::No);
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
            return Ok(Adopt::No);
        };
        let my_base = self
            .state
            .last_base
            .clone()
            .unwrap_or_else(|| base.to_string());
        if !store.git.is_ancestor(&my_base, &latest.base)? {
            let e = Error::new(
                "stale",
                "这个改动有别人发的新版本，但它基于更旧的主干，接不上；可以用 aigit new 从现在的文件另起一个改动",
            );
            return Err(e.with(json!({"latest": commit})));
        }
        let merged = store.merge3(&store.git.tree_of(&mine)?, tree, &latest.tree)?;
        if !merged.clean() && !markers {
            return Ok(Adopt::Conflict(merged.conflicts));
        }
        self.apply(tree, &merged.tree)?;
        if !store.git.is_ancestor(&latest.base, base)? {
            self.merging_in(latest.base.clone(), false)?;
        }
        self.state.unresolved = merged.conflicts;
        self.note_meta(latest)?;
        Ok(Adopt::Done(merged.tree))
    }
}
