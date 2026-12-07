//! Publishing versions, recovering from center/local loss, and adopting helper versions.
use super::index::INDEX;
use super::report::report;
use super::state::Merging;
use super::{Outcome, WorkDir, ask, text};
use aigit_core::error::{Error, Result};
use aigit_core::git::trailers;
use aigit_core::store::{Store, now};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) enum Adopt {
    No,
    /// Taken in; the files now contain this tree.
    Done(String),
    Conflict(Vec<String>),
}

impl WorkDir {
    /// Record the files as the next version of this directory's change.
    pub(super) fn publish(
        &mut self,
        store: &Store,
        tree: &str,
        base: &str,
        force: bool,
    ) -> Result<Option<String>> {
        self.recall(store)?;
        if !force
            && self.state.last_tree.as_deref() == Some(tree)
            && self.state.last_base.as_deref() == Some(base)
            && !self.lost_newest(store)?
        {
            return Ok(None);
        }
        if self.state.change.is_none() {
            if store.git.tree_of(base)? == tree {
                return Ok(None); // nothing differs from main: there is no change to speak of
            }
            self.state.change = Some(store.new_id()?);
            self.save()?; // before publishing, so that a retry uses the same id
        }
        let change = self.state.change.clone().unwrap_or_default();
        let from = self.own(store, &change)?;
        let title = self.title(store);
        let mut message = format!("{title}\n\nAigit-Change: {change}\n");
        // The version this one follows here: if the center loses some, the
        // newest of them it still has is found by going back (`newest_kept`).
        if let Some(previous) = &self.state.last_version {
            message.push_str(&format!("Aigit-Previous: {previous}\n"));
        }
        for (k, v) in &self.state.labels {
            message.push_str(&format!("Aigit-Label: {k}={v}\n"));
        }
        let commit = store
            .git
            .commit_tree(tree, &[base], &message, &self.ident(), now())?;
        let previous = self.state.last_version.clone().unwrap_or_default();
        let req = json!({"op": "publish", "change": change, "commit": commit, "previous": previous, "title": title, "dir": from});
        if let Err(e) = ask(store, req) {
            // The newest version says exactly what we were about to record:
            // a later publish of ours that was recorded and never noted here.
            if e.code == "stale"
                && let Some(latest) = e.data["latest"].as_str().filter(|l| !l.is_empty())
                && let Ok(info) = store.git.commit_info(latest)
                && info.tree == tree
                && info.parents.first().map(String::as_str) == Some(base)
            {
                self.state.last_version = Some(latest.to_string());
                self.state.last_tree = Some(tree.to_string());
                self.state.last_base = Some(base.to_string());
                self.save()?;
                return Ok(None);
            }
            if e.code == "stale"
                && let Some(all) = self.center_lost(store, &change)?
            {
                // Only when the newest the center has is ours (or it has
                // none): someone else's on top of it is taken in by `adopt`.
                let latest = e.data["latest"].as_str().filter(|l| !l.is_empty());
                let kept = self.newest_kept(store, &all);
                if kept.as_ref().and_then(|v| v["commit"].as_str()) == latest {
                    self.go_on_from(latest)?;
                    return self.publish(store, tree, base, force);
                }
            }
            if e.code == "closed" {
                self.forget(store); // closed from elsewhere: what is here now is a new change
                self.save()?;
            }
            if e.code == "submodule" {
                // Our index holds that pointer now, and git would keep it there even
                // after the inner repository is gone. Start the index afresh next time.
                let _ = fs::remove_file(self.gitdir.join(INDEX));
            }
            return Err(e);
        }
        self.state.last_version = Some(commit.clone());
        self.state.last_tree = Some(tree.to_string());
        self.state.last_base = Some(base.to_string());
        self.save()?;
        Ok(Some(commit))
    }

    /// A change of ours with no version of ours noted: a publish that was
    /// recorded, but we did not live to note it. Note it now. Until that
    /// publish nobody else knew the change's id, so the first version
    /// recorded for the change is the one. (Not the newest: a helper may have
    /// published on top of ours since, and that one is taken in by `adopt`,
    /// not passed off as ours.)
    fn recall(&mut self, store: &Store) -> Result<()> {
        let (None, Some(change)) = (&self.state.last_version, self.state.change.clone()) else {
            return Ok(());
        };
        let shown = match ask(store, json!({"op": "show", "id": change})) {
            Ok(shown) => shown,
            Err(e) if e.code == "not_found" => return Ok(()), // it never got as far as the center
            Err(e) => return Err(e),
        };
        let first = &shown["all_versions"][0];
        if let (Some(commit), true) = (first["commit"].as_str(), shown["change"]["state"] == "open")
        {
            self.state.last_version = Some(commit.to_string());
            self.state.last_tree = Some(text(&first["tree"]));
            self.state.last_base = Some(text(&first["base"]));
            self.save()?;
        }
        Ok(())
    }

    /// When the center has lost the version noted here last, or the whole
    /// change, the versions of it that it has (`None`: it has not lost it). A
    /// power cut can take the center's newest writes with it while this
    /// directory's note stays.
    fn center_lost(&self, store: &Store, change: &str) -> Result<Option<Vec<Value>>> {
        let Some(mine) = self.state.last_version.as_deref() else {
            return Ok(None);
        };
        let all = match ask(store, json!({"op": "show", "id": change})) {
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

    /// Of the versions published from here, the newest one that is among
    /// `all`, found by going back from the last one along the versions each
    /// followed (`Aigit-Previous`). `None`: none of them, or how they
    /// follow is not known.
    fn newest_kept(&self, store: &Store, all: &[Value]) -> Option<Value> {
        let mut at = self.state.last_version.clone();
        for _ in 0..64 {
            let commit = at?;
            if let Some(kept) = all.iter().find(|v| v["commit"] == commit.as_str()) {
                return Some(kept.clone());
            }
            let info = store.git.commit_info(&commit).ok()?;
            at = trailers(&info.message, "Aigit-Previous").pop();
        }
        None
    }

    /// Whether the center no longer has the newest version noted here: then
    /// the files are recorded again, though they are as they were then.
    fn lost_newest(&self, store: &Store) -> Result<bool> {
        let (Some(change), Some(mine)) = (&self.state.change, &self.state.last_version) else {
            return Ok(false);
        };
        let st = match ask(store, json!({"op": "status", "change": change})) {
            Ok(st) => st,
            Err(e) if e.code == "not_found" => return Ok(true),
            Err(e) => return Err(e),
        };
        if st["version"]["commit"].as_str() == Some(mine.as_str()) {
            return Ok(false);
        }
        Ok(self.center_lost(store, change)?.is_some())
    }

    /// The change goes on from what the center has (`latest`; `None`: it has
    /// nothing of it): the files here are recorded again on top of that.
    fn go_on_from(&mut self, latest: Option<&str>) -> Result<()> {
        self.state.last_version = latest.map(str::to_string);
        self.state.last_tree = None;
        self.state.last_base = None;
        self.save()
    }

    /// Someone else published a newer version of this directory's change (a
    /// helper that resolved a conflict for the author). Take it into the files.
    pub(super) fn adopt(
        &mut self,
        store: &Store,
        tree: &str,
        base: &str,
        markers: bool,
    ) -> Result<Adopt> {
        self.recall(store)?;
        let Some(change) = self.state.change.clone() else {
            return Ok(Adopt::No);
        };
        let st = match ask(store, json!({"op": "status", "change": change})) {
            Ok(st) if !st["change"].is_null() => st,
            // It never got to the center, or the center lost it: recorded
            // afresh by the publish that follows.
            Ok(_) => {
                if self.state.last_version.is_some() {
                    self.go_on_from(None)?;
                }
                return Ok(Adopt::No);
            }
            Err(e) => return Err(e),
        };
        if st["change"]["state"] != "open" {
            self.forget(store); // closed from elsewhere: what is here now is a new change
            self.save()?;
            return Ok(Adopt::No);
        }
        let latest = &st["version"];
        let Some(commit) = latest["commit"].as_str() else {
            return Ok(Adopt::No);
        };
        if self.state.last_version.as_deref() == Some(commit) {
            return Ok(Adopt::No);
        }
        // The center lost ours. Its newest, taken for someone else's newer
        // one, would take the files back to what it has.
        if let Some(all) = self.center_lost(store, &change)? {
            match self.newest_kept(store, &all) {
                // The newest it has is ours: the files go on from there.
                Some(kept) if kept["commit"] == commit => {
                    self.go_on_from(Some(commit))?;
                    return Ok(Adopt::No);
                }
                // Someone else's is on top of what it kept of ours: taken
                // in like any other, from what it kept.
                Some(kept) => {
                    self.state.last_version = Some(text(&kept["commit"]));
                    self.state.last_tree = Some(text(&kept["tree"]));
                    self.state.last_base = Some(text(&kept["base"]));
                    self.save()?;
                }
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
            return Ok(Adopt::No); // recorded this very moment; the publish that follows is told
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
            self.state.merging = Some(Merging {
                main: their_base.clone(),
                head: self.head()?,
            });
        }
        self.state.unresolved = merged.conflicts;
        self.state.last_version = Some(commit.to_string());
        self.state.last_tree = Some(their_tree);
        self.state.last_base = Some(their_base);
        self.save()?;
        Ok(Adopt::Done(merged.tree))
    }
}

/// `aigit publish`: record the current version and nothing else. No file is touched.
pub fn publish_only(
    store: &Store,
    wd: &mut WorkDir,
    force: bool,
    paths: &[PathBuf],
    current_dir: &Path,
) -> Result<Value> {
    wd.check_idle()?;
    wd.check_resolved()?;
    store.reconcile()?;
    let base = wd.base(store)?;
    let head = wd.head()?;
    let (tree, scan) = if paths.is_empty() {
        (wd.snapshot()?, "full")
    } else if let Some(tree) = wd.snapshot_paths(paths, current_dir, &base, &head)? {
        (tree, "paths")
    } else {
        (wd.snapshot()?, "full")
    };
    let published = match wd.publish(store, &tree, &base, force) {
        Err(e) if e.code == "closed" => wd.publish(store, &tree, &base, force)?,
        other => other?,
    };
    wd.remember_index_snapshot(&tree, &head, &base)?;
    let mut result = report(
        store,
        wd,
        Outcome {
            published,
            ..Outcome::default()
        },
        false,
    )?;
    result["snapshot"] = json!(scan);
    Ok(result)
}
