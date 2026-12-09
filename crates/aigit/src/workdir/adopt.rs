//! Recovering lost local/center version state (`recall`, `center_lost`,
//! `newest_kept`) and adopting collaborator versions (`adopt`).
use super::{WorkDir, ask, text};
use aigit_core::error::{Error, Result};
use aigit_core::git::trailers;
use aigit_core::store::Store;
use serde_json::{Value, json};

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

    /// The same for a version as the center shows it (`commit`, `tree`, `base`, `head`).
    pub(super) fn note_shown(&mut self, v: &Value) -> Result<()> {
        self.note_last(
            &text(&v["commit"]),
            &text(&v["tree"]),
            &text(&v["base"]),
            v["head"].as_str(),
        )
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
        let shown = match ask(store, json!({"op": "show", "id": change, "on_disk": true})) {
            Ok(shown) => shown,
            Err(e) if e.code == "not_found" => return Ok(()),
            Err(e) => return Err(e),
        };
        if shown["change"]["state"] != "open" {
            return Ok(());
        }
        let Some(all) = shown["all_versions"].as_array().filter(|a| !a.is_empty()) else {
            return Ok(());
        };
        let matched = all
            .iter()
            .rev()
            .find(|v| v["tree"].as_str() == Some(tree) && v["base"].as_str() == Some(base))
            .or_else(|| all.iter().rev().find(|v| v["tree"].as_str() == Some(tree)))
            .unwrap_or(&all[0]);
        if matched["commit"].is_string() {
            self.note_shown(matched)?;
        }
        Ok(())
    }

    /// When the center has lost the version noted here last, or the whole
    /// change, the versions of it that it still has (`None`: not lost).
    pub(super) fn center_lost(&self, store: &Store, change: &str) -> Result<Option<Vec<Value>>> {
        let Some(mine) = self.state.last_version.as_deref() else {
            return Ok(None);
        };
        let all = match ask(store, json!({"op": "show", "id": change, "on_disk": true})) {
            Ok(shown) => shown["all_versions"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            Err(e) if e.code == "not_found" => vec![],
            Err(e) => return Err(e),
        };
        if all.iter().any(|v| v["commit"] == mine) {
            return Ok(None);
        }
        Ok(Some(all))
    }

    /// Of the versions published from here, the newest one still present in
    /// `all`, walking back along `Aigit-Previous`.
    pub(super) fn newest_kept(&self, store: &Store, all: &[Value]) -> Option<Value> {
        let mut at = self.state.last_version.clone();
        for _ in 0..64 {
            let commit = at?;
            if let Some(kept) = all.iter().find(|v| v["commit"] == commit.as_str()) {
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
        let st = match ask(
            store,
            json!({"op": "status", "change": change, "on_disk": true}),
        ) {
            Ok(st) if !st["change"].is_null() => st,
            Ok(_) => {
                if self.state.last_version.is_some() {
                    self.go_on_from(None)?;
                }
                return Ok(Adopt::No);
            }
            Err(e) => return Err(e),
        };
        if st["change"]["state"] != "open" {
            // Closed mid-flight: handled in the single closed handler inside `publish`.
            return Ok(Adopt::No);
        }
        let latest = &st["version"];
        let Some(commit) = latest["commit"].as_str() else {
            return Ok(Adopt::No);
        };
        if self.state.last_version.as_deref() == Some(commit) {
            return Ok(Adopt::No);
        }
        if let Some(all) = self.center_lost(store, &change)? {
            match self.newest_kept(store, &all) {
                Some(kept) if kept["commit"] == commit => {
                    self.go_on_from(Some(commit))?;
                    return Ok(Adopt::No);
                }
                Some(kept) => self.note_shown(&kept)?,
                None => {
                    let e = Error::new(
                        "stale",
                        "中心丢了这个目录记下的版本，它现在最新的一版又接不上这里还在中心的版本；可以用 aigit new 从现在的文件另起一个改动",
                    );
                    return Err(e.with(json!({"latest": commit})));
                }
            }
        }
        let (their_tree, their_base) = (text(&latest["tree"]), text(&latest["base"]));
        let Some(mine) = self.state.last_version.clone() else {
            return Ok(Adopt::No);
        };
        let my_base = self
            .state
            .last_base
            .clone()
            .unwrap_or_else(|| base.to_string());
        if !store.git.is_ancestor(&my_base, &their_base)? {
            let e = Error::new(
                "stale",
                "这个改动有别人发的新版本，但它基于更旧的主干，接不上；可以用 aigit new 从现在的文件另起一个改动",
            );
            return Err(e.with(json!({"latest": commit})));
        }
        let merged = store.merge3(&store.git.tree_of(&mine)?, tree, &their_tree)?;
        if !merged.clean() && !markers {
            return Ok(Adopt::Conflict(merged.conflicts));
        }
        self.apply(tree, &merged.tree)?;
        if !store.git.is_ancestor(&their_base, base)? {
            self.merging_in(their_base, false)?;
        }
        self.state.unresolved = merged.conflicts;
        self.note_shown(latest)?;
        Ok(Adopt::Done(merged.tree))
    }
}
