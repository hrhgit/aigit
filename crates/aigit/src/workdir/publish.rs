//! Publishing versions, recovering from center/local loss, and adopting helper versions.
use super::done::reached_main;
use super::follow::FollowOutcome;
use super::report::report_with;
use super::snapshot::INDEX;
use super::{Describe, Outcome, WorkDir, ask, text};
use crate::mirror::Who;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::trailers;
use aigit_core::names;
use aigit_core::store::{Store, now};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) enum Adopt {
    /// Nothing to adopt.
    No,
    /// Taken in; the files now contain this tree.
    Done(String),
    Conflict(Vec<String>),
}

enum CenterState {
    Current,
    Lost,
    Closed,
}

impl WorkDir {
    /// Record the files as the next version of this directory's change; the
    /// version recorded, if one was. `describe` (`--title`/`--label`) is
    /// applied to `state` only once the center accepts the version, in the
    /// same `aigit-work.json` save.
    pub(super) fn publish(
        &mut self,
        store: &Store,
        tree: &str,
        base: &str,
        describe: &Describe,
        index_head: Option<&str>,
    ) -> Result<Option<String>> {
        let (configured_machine, agent) = names::validate_local(&self.git)?;
        self.recall(store)?;
        let head = self.head()?;
        let force = !describe.is_empty();
        if self.state.last_tree.as_deref() == Some(tree)
            && self.state.last_base.as_deref() == Some(base)
        {
            match self.center_state(store)? {
                CenterState::Current if !force => {
                    if self.state.last_head.as_deref() != Some(head.as_str())
                        && let (Some(change), Some(commit)) = (
                            self.state.change.as_deref(),
                            self.state.last_version.as_deref(),
                        )
                    {
                        let from = self.own(store)?;
                        let req = json!({
                            "op": "publish",
                            "change": change,
                            "commit": commit,
                            "head": head,
                            "dir": from,
                        });
                        ask(store, req)?;
                        self.state.last_head = Some(head);
                        self.save()?;
                    }
                    return Ok(None);
                }
                CenterState::Current | CenterState::Lost => {}
                CenterState::Closed => {
                    self.forget();
                    self.save()?;
                }
            }
        }
        // Single empty-version guard shared by `sync` and `publish_only` (W05 #6):
        // when the worktree matches its base tree, there is nothing new to publish.
        if store.git.tree_of(base)? == tree {
            return Ok(None);
        }
        if self.state.change.is_none() {
            self.state.change = Some(store.new_id()?);
            self.state.last_landed = None;
            self.save()?; // before publishing, so that a retry uses the same id
        }
        let change = self.state.change.clone().unwrap_or_default();
        let mut next_title = self.state.title.clone();
        let mut next_labels = self.state.labels.clone();
        describe.apply_to(&mut next_title, &mut next_labels);
        let (commit, title) = self.build_version_commit(
            store,
            &change,
            tree,
            base,
            next_title.as_deref(),
            &next_labels,
            configured_machine,
            agent,
        )?;
        let from = self.own(store)?;
        let previous = self.state.last_version.clone().unwrap_or_default();
        let req = json!({"op": "publish", "change": change, "commit": commit, "previous": previous, "title": title, "dir": from, "head": head});
        match ask(store, req) {
            Ok(_) => {}
            Err(e) => {
                if let Some(recovered) =
                    self.recover_publish_error(store, e, &change, tree, base, describe, index_head)?
                {
                    return Ok(recovered);
                }
                return self.publish(store, tree, base, describe, index_head);
            }
        }
        self.state.title = next_title;
        self.state.labels = next_labels;
        self.note_last_with_index(&commit, tree, base, Some(&head), index_head)?;
        Ok(Some(commit))
    }

    /// Handle recoverable `op:"publish"` errors: `Ok(Some(p))` finishes the
    /// publish without retrying (`Some(None)`: nothing new recorded), `Ok(None)` asks the caller to retry once
    /// after state recovery, and `Err(e)` propagates the error after cleanup.
    #[allow(clippy::too_many_arguments)]
    fn recover_publish_error(
        &mut self,
        store: &Store,
        e: Error,
        change: &str,
        tree: &str,
        base: &str,
        describe: &Describe,
        index_head: Option<&str>,
    ) -> Result<Option<Option<String>>> {
        // The newest version says exactly what we were about to record:
        // a later publish of ours that was recorded and never noted here.
        if e.code == "stale"
            && let Some(latest) = e.data["latest"].as_str().filter(|l| !l.is_empty())
            && let Ok(info) = store.git.commit_info(latest)
            && info.tree == tree
            && info.parents.first().map(String::as_str) == Some(base)
        {
            let head = self.head().ok();
            self.note_last_with_index(latest, tree, base, head.as_deref(), index_head)?;
            if !describe.is_empty() {
                return Ok(None);
            }
            return Ok(Some(None));
        }
        if e.code == "stale"
            && let Some(all) = self.center_lost(store, change)?
        {
            let latest = e.data["latest"].as_str().filter(|l| !l.is_empty());
            let kept = self.newest_kept(store, &all);
            if kept.as_ref().and_then(|v| v["commit"].as_str()) == latest {
                self.go_on_from(latest)?;
                return Ok(None);
            }
        }
        if e.code == "closed" {
            self.forget(); // closed from elsewhere: what is here now is a new change
            self.save()?;
        }
        if e.code == "submodule" || e.code == "path" {
            let _ = fs::remove_file(self.gitdir.join(INDEX));
        }
        Err(e)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_version_commit(
        &self,
        store: &Store,
        change: &str,
        tree: &str,
        base: &str,
        explicit_title: Option<&str>,
        labels: &BTreeMap<String, String>,
        configured_machine: Option<String>,
        agent: Option<String>,
    ) -> Result<(String, String)> {
        let stamp = names::resolve_stamp(store, configured_machine, agent)?;
        let title = self.title_for(store, explicit_title);
        let mut message = format!("{title}\n\n{}: {change}\n", aigit_core::trailers::CHANGE);
        // The version this one follows here: if the center loses some, the
        // newest of them it still has is found by going back (`newest_kept`).
        if let Some(previous) = &self.state.last_version {
            message.push_str(&format!("{}: {previous}\n", aigit_core::trailers::PREVIOUS));
        }
        stamp.push_trailers(&mut message);
        for (k, v) in labels {
            message.push_str(&format!("{}: {k}={v}\n", aigit_core::trailers::LABEL));
        }
        let commit = store
            .git
            .commit_tree(tree, &[base], &message, &self.ident(), now())?;
        Ok((commit, title))
    }

    /// Note `version`, made of `tree` on `base`, as the last one recorded here.
    fn note_last(
        &mut self,
        version: &str,
        tree: &str,
        base: &str,
        head: Option<&str>,
    ) -> Result<()> {
        self.note_last_with_index(version, tree, base, head, None)
    }

    fn note_last_with_index(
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
    fn note_shown(&mut self, v: &Value) -> Result<()> {
        self.note_last(
            &text(&v["commit"]),
            &text(&v["tree"]),
            &text(&v["base"]),
            v["head"].as_str(),
        )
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
        if first["commit"].is_string() && shown["change"]["state"] == "open" {
            self.note_shown(first)?;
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
            at = trailers(&info.message, aigit_core::trailers::PREVIOUS).pop();
        }
        None
    }

    /// Whether the center still holds this directory's newest version as an
    /// open change, has lost it (record again), or has closed it elsewhere
    /// (forget and start a new change if files still differ from base).
    fn center_state(&self, store: &Store) -> Result<CenterState> {
        let (Some(change), Some(mine)) = (&self.state.change, &self.state.last_version) else {
            return Ok(CenterState::Current);
        };
        let st = ask(store, json!({"op": "status", "change": change}))?;
        if st["change"].is_null() {
            return Ok(CenterState::Lost);
        }
        if st["change"]["state"] != "open" {
            return Ok(CenterState::Closed);
        }
        if st["version"]["commit"].as_str() == Some(mine.as_str()) {
            return Ok(CenterState::Current);
        }
        Ok(match self.center_lost(store, change)?.is_some() {
            true => CenterState::Lost,
            false => CenterState::Current,
        })
    }

    /// The change goes on from what the center has (`latest`; `None`: it has
    /// nothing of it): the files here are recorded again on top of that.
    fn go_on_from(&mut self, latest: Option<&str>) -> Result<()> {
        self.state.last_version = latest.map(str::to_string);
        self.state.last_tree = None;
        self.state.last_base = None;
        self.state.last_head = None;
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
            self.forget(); // closed from elsewhere: what is here now is a new change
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
            self.merging_in(their_base, false)?;
        }
        self.state.unresolved = merged.conflicts;
        self.note_shown(latest)?;
        Ok(Adopt::Done(merged.tree))
    }
}

/// `aigit publish`: record the current version and nothing else. No file is touched.
pub fn publish_only(
    store: &Store,
    wd: &mut WorkDir,
    describe: &Describe,
    paths: &[PathBuf],
    current_dir: &Path,
) -> Result<Value> {
    wd.check_idle()?;
    if wd.settle_follow(store, Who::User)? == FollowOutcome::Aborted {
        return err(
            "stale_follow",
            "先前自动跟主干中断后，当前分支或 HEAD 已被改动；已清掉遗留状态。先检查工作目录里的文件，或运行 aigit sync 再发布",
        );
    }
    wd.check_resolved()?;
    let main = store.reconcile()?;
    let base = wd.base(store)?;
    let head = wd.head()?;
    let (tree, scan) = if paths.is_empty() {
        (wd.snapshot()?, "full")
    } else if let Some(tree) = wd.snapshot_paths(paths, current_dir, &base, &head)? {
        (tree, "paths")
    } else {
        (wd.snapshot()?, "full")
    };
    let (base, head) = if wd.state.merging.is_some() {
        let was_auto = wd.state.merging.as_ref().is_some_and(|m| m.auto);
        let outcome = wd.finalize(store, &tree, Who::User)?;
        if was_auto && outcome == super::finalize::FinalizeOutcome::Moved {
            return err(
                "stale_follow",
                "先前自动跟主干中断后，当前分支或 HEAD 已被改动；已清掉遗留状态。先检查工作目录里的文件，或运行 aigit sync 再发布",
            );
        }
        (wd.base(store)?, wd.head()?)
    } else {
        (base, head)
    };
    // Single catch-up tail (`reached_main`): closes if files equal main and nothing is in line.
    let mut out = Outcome::default();
    if base == main
        && let Some(ended) = reached_main(store, wd, Some(&tree), &main, false)?
    {
        out.closed = Some((ended.change, ended.reason));
    }
    if out.closed.is_none() {
        out.published = match wd.publish(store, &tree, &base, describe, Some(&head)) {
            Err(e) if e.code == "closed" => {
                wd.publish(store, &tree, &base, describe, Some(&head))?
            }
            other => other?,
        };
    }
    wd.remember_index_snapshot(&tree, &head, &base)?;
    let mut result = report_with(store, wd, out, false, true)?;
    result["snapshot"] = json!(scan);
    Ok(result)
}
