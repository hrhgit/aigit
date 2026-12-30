//! Publishing versions (`WorkDir::publish`) and the `aigit publish` command.
use super::adopt::{ChangeVersions, fetch_change_versions};
use super::done::{back_at_base, reached_main};
use super::report::{ReportMode, report_with};
use super::snapshot::SnapshotScope;
use super::{Describe, Outcome, WorkDir, clean};
use crate::center::Center;
use crate::mirror::Who;
use aigit_core::error::{Error, Result, err};
use aigit_core::names;
use aigit_core::platform::{now, test_pause};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_PUBLISH_ROUNDS: usize = 8;

/// Whether `current` `AIGIT_AGENT` is already covered by the existing version's
/// `recorded` agent: omitting `AIGIT_AGENT` reuses the existing version (never
/// clearing an agent stamp), whereas providing an agent requires an exact match.
fn agent_matches(recorded: Option<&str>, current: Option<&str>) -> bool {
    match current {
        None => true,
        Some(cur) => recorded == Some(cur),
    }
}

fn meta_from_change(cv: &ChangeVersions) -> (Option<String>, BTreeMap<String, String>) {
    let title = Some(clean(&cv.title)).filter(|t| !t.is_empty());
    let mut labels = BTreeMap::new();
    if let Some(map) = cv.latest_labels.as_object() {
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                labels.insert(k.clone(), val.to_string());
            }
        }
    }
    remove_backfill_label(&mut labels);
    (title, labels)
}

fn remove_backfill_label(labels: &mut BTreeMap<String, String>) {
    if labels
        .get("recorded-by")
        .is_some_and(|value| value == "backfill")
    {
        labels.remove("recorded-by");
    }
}

impl WorkDir {
    /// Record the files as the next version of this directory's change; returns
    /// the version commit SHA if a new version was recorded.
    ///
    /// Uses a bounded loop (at most 8 rounds) and is the single place that
    /// handles a mid-flight `closed` rejection by forgetting and retrying as a
    /// new change. Title and labels are read from the center, never cached locally.
    pub(super) fn publish(
        &mut self,
        center: &Center,
        tree: &str,
        base: &str,
        describe: &Describe,
        index_head: Option<&str>,
        mut prefetched: Option<ChangeVersions>,
    ) -> Result<Option<(String, Value)>> {
        let (configured_machine, current_agent) = names::validate_local(&self.git)?;
        let agent = (!describe.suppress_agent)
            .then_some(current_agent)
            .flatten();
        let head = self.head()?;
        // Only explicit re-attribution can require a new version by itself.
        // Use the same comparison on a racing publish and the ordinary fast path.
        let required_agent = if describe.agent_on_change {
            None
        } else {
            agent.as_deref()
        };
        let force = !describe.is_empty();
        for _ in 0..MAX_PUBLISH_ROUNDS {
            let reused = match prefetched.take() {
                Some(cv) => Some(cv),
                None => self.recall(center)?,
            };
            if self.state.last_tree.as_deref() == Some(tree)
                && self.state.last_base.as_deref() == Some(base)
                && !force
                && self.center_matches_version(center, required_agent, reused.as_ref())?
            {
                if self.sync_head_only(center, &head)? {
                    return Ok(None);
                }
                continue; // closed mid-flight: retry as a new change
            }
            // Single empty-version guard shared by `sync` and `publish_only` (W05 #6).
            if (!describe.suppress_agent || self.state.last_version.is_none())
                && center.git.tree_of(base)? == tree
            {
                self.save_if_dirty()?;
                return Ok(None);
            }
            let (mut next_title, mut next_labels) = self.current_meta(center, reused.as_ref())?;
            describe.apply_to(&mut next_title, &mut next_labels);
            let is_new_change = self.state.change.is_none();
            if is_new_change {
                self.state.change = Some(names::new_id()?);
                self.state.last_landed = None;
                let connect = !self.is_enlisted();
                self.save()?; // before publishing, so a retry uses the same id
                if connect {
                    crate::queue::record_gap::connected(center, self)?;
                }
            }
            let change = self.state.change.clone().unwrap_or_default();
            let (commit, title) = self.build_version_commit(
                center,
                &change,
                tree,
                base,
                next_title.as_deref(),
                &next_labels,
                configured_machine.clone(),
                agent.clone(),
            )?;
            let from = self.own(center)?;
            let req = json!({
                "op": "publish", "change": change, "commit": commit,
                "expect": {"latest": self.state.last_version},
                "title": title, "dir": from, "head": head,
            });
            match center.ask(req) {
                Ok(fresh) => {
                    if is_new_change {
                        self.state.next_title = None;
                    }
                    self.note_last_with_index(&commit, tree, base, Some(&head), index_head)?;
                    return Ok(Some((commit, fresh)));
                }
                Err(e) if describe.suppress_agent => return Err(e),
                Err(e) if e.code == "closed" => {
                    self.forget();
                    self.save()?;
                    continue;
                }
                Err(e) => {
                    if let Some(done) = self.recover_publish_error(
                        center,
                        e,
                        &change,
                        tree,
                        base,
                        describe,
                        required_agent,
                        index_head,
                    )? {
                        return Ok(done);
                    }
                    continue;
                }
            }
        }
        err("busy", "这个改动一直有别人在发新版本，稍后再试")
    }

    /// Update only `versions.head` when files and base are unchanged.
    /// Returns `Ok(true)` when finished (or no update needed), `Ok(false)` when
    /// the change was closed mid-flight and the caller should retry as new.
    fn sync_head_only(&mut self, center: &Center, head: &str) -> Result<bool> {
        if self.state.last_head.as_deref() != Some(head)
            && let (Some(change), Some(commit)) = (
                self.state.change.as_deref(),
                self.state.last_version.as_deref(),
            )
        {
            let from = self.own(center)?;
            let req = json!({
                "op": "publish", "change": change, "commit": commit,
                "head": head, "dir": from,
            });
            match center.ask(req) {
                Ok(_) => {
                    self.state.last_head = Some(head.to_string());
                    self.save()?;
                }
                Err(e) if e.code == "closed" => {
                    self.forget();
                    self.save()?;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        } else {
            self.save_if_dirty()?;
        }
        Ok(true)
    }

    /// Whether the center still holds this directory's last recorded version on
    /// an open change and its recorded agent covers `agent`. Returns `false` if
    /// lost, closed, or missing/different agent so the caller records a new version
    /// (and handles `closed` in one place).
    fn center_matches_version(
        &self,
        center: &Center,
        agent: Option<&str>,
        prefetched: Option<&ChangeVersions>,
    ) -> Result<bool> {
        let (Some(change), Some(mine)) = (&self.state.change, &self.state.last_version) else {
            return Ok(false);
        };
        let owned;
        let cv = match prefetched {
            Some(cv) => cv,
            None => {
                let Some(found) = fetch_change_versions(center, change, true)? else {
                    return Ok(false);
                };
                owned = found;
                &owned
            }
        };
        Ok(cv.state == "open"
            && cv
                .versions
                .iter()
                .find(|v| v.commit == *mine)
                .is_some_and(|v| agent_matches(v.agent.as_deref(), agent)))
    }

    /// Read the active change's current `(title, labels)` from the center
    /// (falling back to the git version commit if the center lost the record).
    fn current_meta(
        &self,
        center: &Center,
        prefetched: Option<&ChangeVersions>,
    ) -> Result<(Option<String>, BTreeMap<String, String>)> {
        let Some(change) = self.state.change.as_deref() else {
            return Ok((self.state.next_title.clone(), BTreeMap::new()));
        };
        if let Some(cv) = prefetched {
            return Ok(meta_from_change(cv));
        }
        if let Some(cv) = fetch_change_versions(center, change, false)? {
            return Ok(meta_from_change(&cv));
        }
        // Center lost the change row (power cut): recover metadata from the git
        // version commit if available.
        if let Some(ver) = self.state.last_version.as_deref()
            && let Ok(info) = center.git.commit_info(ver)
        {
            let title = Some(clean(info.subject())).filter(|t| !t.is_empty());
            let mut labels = BTreeMap::new();
            for raw in info.trailers(aigit_core::trailers::LABEL) {
                if let Some((k, v)) = names::parse_label(&raw) {
                    labels.insert(k.to_string(), v.to_string());
                }
            }
            remove_backfill_label(&mut labels);
            return Ok((title, labels));
        }
        Ok((self.state.next_title.clone(), BTreeMap::new()))
    }

    /// Handle recoverable `op:"publish"` errors (except `closed`, handled in
    /// `publish`): `Ok(Some(res))` finishes without retrying, `Ok(None)` asks
    /// `publish` to retry the next loop iteration, `Err(e)` propagates.
    #[allow(clippy::too_many_arguments)]
    fn recover_publish_error(
        &mut self,
        center: &Center,
        e: Error,
        change: &str,
        tree: &str,
        base: &str,
        describe: &Describe,
        agent: Option<&str>,
        index_head: Option<&str>,
    ) -> Result<Option<Option<(String, Value)>>> {
        if e.code == "changed"
            && let Some(latest) = e.data["latest"].as_str().filter(|l| !l.is_empty())
            && let Ok(info) = center.git.commit_info(latest)
            && info.tree == tree
            && info.parents.first().map(String::as_str) == Some(base)
        {
            let latest_agent = info.trailers(aigit_core::trailers::AGENT).pop();
            let head = self.head().ok();
            self.note_last_with_index(latest, tree, base, head.as_deref(), index_head)?;
            if !describe.is_empty() || !agent_matches(latest_agent.as_deref(), agent) {
                return Ok(None);
            }
            return Ok(Some(None));
        }
        if e.code == "changed"
            && let Some(all) = self.center_lost(center, change)?
        {
            let latest = e.data["latest"].as_str().filter(|l| !l.is_empty());
            let kept = self.newest_kept(center, &all);
            if kept.as_ref().map(|v| v.commit.as_str()) == latest {
                self.go_on_from(latest)?;
                return Ok(None);
            }
        }
        if e.code == "submodule" || e.code == "path" {
            self.drop_private_index();
        }
        Err(e)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_version_commit(
        &self,
        center: &Center,
        change: &str,
        tree: &str,
        base: &str,
        explicit_title: Option<&str>,
        labels: &BTreeMap<String, String>,
        configured_machine: Option<String>,
        agent: Option<String>,
    ) -> Result<(String, String)> {
        let stamp = names::resolve_stamp(center.machine_id()?, configured_machine, agent);
        let title = self.title_for(center, explicit_title);
        let mut message = format!("{title}\n\n{}: {change}\n", aigit_core::trailers::CHANGE);
        if let Some(previous) = &self.state.last_version {
            message.push_str(&format!("{}: {previous}\n", aigit_core::trailers::PREVIOUS));
        }
        stamp.push_trailers(&mut message);
        for (k, v) in labels {
            message.push_str(&format!("{}: {k}={v}\n", aigit_core::trailers::LABEL));
        }
        let commit = center
            .git
            .commit_tree(tree, &[base], &message, &self.ident(), now())?;
        Ok((commit, title))
    }
}

/// `aigit publish`: record the current version after any requested catch-up or interrupted merge.
/// Any `--release-hold <key>` keys are released under `aigit-work.lock` (before catch-up when
/// `catch_up` is true, otherwise once publishing finishes).
pub fn publish_only(
    center: &Center,
    wd: &mut WorkDir,
    describe: &Describe,
    paths: &[PathBuf],
    release_holds: &[String],
    catch_up: bool,
    current_dir: &Path,
) -> Result<Value> {
    const STALE_FOLLOW: &str = "先前自动跟主干中断后，当前分支或 HEAD 已被改动；已清掉遗留状态。先检查工作目录里的文件，或运行 aigit sync 再发布";
    for key in release_holds {
        names::check_plain("占位键", key)?;
    }
    let peer_catch_up = if catch_up {
        for key in release_holds {
            super::hold::release_locked(&wd.gitdir, key)?;
        }
        super::catch_up::before_publish(center, wd)?
    } else {
        None
    };
    wd.check_idle()?;
    wd.settle_follow(center, Who::User)?;
    wd.check_follow_settled(center)?;
    wd.check_resolved(center)?;
    wd.save_if_dirty()?;
    let main = match peer_catch_up.as_ref() {
        Some(peer) => peer.main().to_string(),
        None => center.main_info(true)?.main,
    };
    let base = wd.base_against(center, &main)?;
    let head = wd.head()?;
    let snap = if paths.is_empty() {
        wd.snapshot_scope(center, SnapshotScope::Full)?
    } else {
        wd.snapshot_scope(
            center,
            SnapshotScope::UserPaths {
                paths,
                current_dir,
                base: &base,
                head: &head,
            },
        )?
    };
    let (tree, scan) = (snap.tree, snap.mode);
    let (base, head) = if wd.state.merging.is_some() {
        let was_auto = wd.state.merging.as_ref().is_some_and(|m| m.auto);
        let outcome = wd.finalize(center, &tree, Who::User)?;
        if was_auto && outcome == super::write::FinalizeOutcome::Moved {
            return err("stale_follow", STALE_FOLLOW);
        }
        let new_base = wd.base_against(center, &main)?;
        (new_base, wd.head()?)
    } else {
        (base, head)
    };
    let mut out = Outcome::from_workdir(wd);
    let ended = if base == main {
        reached_main(center, wd, Some(&tree), &main, false)?
    } else {
        back_at_base(center, wd, &tree, &base)?
    };
    if let Some(ended) = ended {
        out.closed = Some((ended.change, ended.reason));
    }
    if wd.state.merging.is_none() {
        wd.clear_write_step()?;
    }
    if out.closed.is_none()
        && let Some((commit, fresh)) =
            wd.publish(center, &tree, &base, describe, Some(&head), None)?
    {
        out.published = Some(commit);
        out.published_item = Some(fresh);
    }
    wd.remember_index_snapshot(&tree, &head, &base)?;
    if !catch_up {
        for key in release_holds {
            super::hold::release_locked(&wd.gitdir, key)?;
        }
    }
    finish_peer_catch_up(center, wd, &mut out, peer_catch_up);
    let mut result = report_with(center, wd, out, ReportMode::Publish)?;
    // A no-op publish can report a collaborator's newer version in status.
    // Callers deciding what to land also need the version this directory carries.
    result["carried_version"] = json!(wd.state.last_version);
    result["snapshot"] = json!(scan);
    Ok(result)
}

fn finish_peer_catch_up(
    center: &Center,
    wd: &mut WorkDir,
    out: &mut Outcome,
    peer: Option<super::catch_up::PeerCatchUp>,
) {
    let Some(peer) = peer.filter(|_| out.closed.is_none()) else {
        return;
    };
    test_pause("publish_before_catch_up");
    if super::catch_up::after_publish(center, wd, peer) {
        if out.closed.is_none() {
            out.closed = wd.closed_change.take();
        }
        if wd.state.change.is_none() {
            out.published_item = None;
        }
    }
}
