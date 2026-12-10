//! Detecting and removing a directory's own reverted landings from its merge
//! base (`docs/plan-revert.md` §1).
//!
//! When a work directory catches up past a commit on main's first-parent line
//! that reverted one of this directory's own landings (and that landing was
//! already in the directory's baseline), the merge base is adjusted by removing
//! the reverted landing's changes so the reverted content stays in the work
//! directory as unlanded edits while other changes on main merge in normally.
use super::is_in_line;
use super::origin::{dir_id, open_for_dir_at};
use super::{WorkDir, ask, items, text};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::git::trailers;
use aigit_core::trailers::{CHANGE, REVERT};
use serde_json::{Value, json};
use std::collections::HashSet;

/// One reverted landing belonging to the current work directory that was
/// already contained in its baseline `base` and was reverted in `base..main`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnRevert {
    pub revert_commit: String,
    pub landing: String,
    pub landing_tree: String,
    pub landing_parent: Option<String>,
}

/// Outcome of removing [`OwnRevert`] entries from a baseline tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BaseAdjust {
    Adjusted(String),
    Conflict {
        revert_commit: String,
        landing: String,
        paths: Vec<String>,
    },
}

struct CandidateRevert {
    revert_commit: String,
    landing: String,
    change: String,
    landing_tree: String,
    landing_parent: Option<String>,
}

/// Find every reverted landing on `base..main`'s first-parent line that belongs
/// to `wd` (by `changes.dir.id` on this machine) and is already an ancestor of
/// `base`.
///
/// Fast path: when `base == main`, the directory has never published (no
/// `aigit-dir-id`), or no commit in `base..main` carries an `Aigit-Revert`
/// trailer, zero kernel requests are issued and an empty vector is returned.
pub(crate) fn own_reverts(
    center: &Center,
    wd: &WorkDir,
    base: &str,
    main: &str,
) -> Result<Vec<OwnRevert>> {
    if base == main {
        return Ok(vec![]);
    }
    let Some(my_dir_id) = dir_id(&wd.gitdir) else {
        return Ok(vec![]);
    };
    let commits = center.git.log_first_parent(Some(base), main)?;
    let mut raw: Vec<(String, String)> = Vec::new();
    let mut seen_landings: HashSet<String> = HashSet::new();
    for commit in &commits {
        let mut reverted = trailers(&commit.message, REVERT);
        if reverted.is_empty() {
            continue;
        }
        // Within a rollback commit (`aigit revert --to`), `Aigit-Revert`
        // trailers are listed oldest-first; peeling newest-first avoids
        // self-conflicts when stacked landings from the same directory are
        // reverted together.
        reverted.reverse();
        for landing in reverted {
            if seen_landings.insert(landing.clone()) {
                raw.push((commit.id.clone(), landing));
            }
        }
    }
    if raw.is_empty() {
        return Ok(vec![]);
    }

    let mut candidates = Vec::new();
    let mut change_ids = Vec::new();
    let mut seen_changes: HashSet<String> = HashSet::new();
    for (revert_commit, landing) in raw {
        let Ok(info) = center.git.commit_info(&landing) else {
            continue;
        };
        let Some(change) = info.trailers(CHANGE).pop() else {
            continue;
        };
        if seen_changes.insert(change.clone()) {
            change_ids.push(change.clone());
        }
        candidates.push(CandidateRevert {
            revert_commit,
            landing,
            change,
            landing_tree: info.tree,
            landing_parent: info.parents.first().cloned(),
        });
    }
    if candidates.is_empty() {
        return Ok(vec![]);
    }

    let resp = ask(
        center,
        json!({
            "op": "changes",
            "ids": change_ids,
            "with": ["dir", "landings"],
            "on_disk": true,
        }),
    )?;
    let machine = center.machine_id()?;
    let mut owned: HashSet<String> = HashSet::new();
    for item in items(&resp["changes"]) {
        if item["ok"] != true {
            continue;
        }
        let dir = &item["dir"];
        let same_dir = dir["id"].as_str() == Some(my_dir_id.as_str());
        let same_machine = dir["machine"]
            .as_str()
            .is_none_or(|m| m.is_empty() || m == machine.as_str());
        if same_dir
            && same_machine
            && let Some(id) = item["id"].as_str()
        {
            owned.insert(id.to_string());
        }
    }
    if owned.is_empty() {
        return Ok(vec![]);
    }

    let mut out = Vec::new();
    for cand in candidates {
        if !owned.contains(&cand.change) {
            continue;
        }
        if !center.git.is_ancestor(&cand.landing, base)? {
            continue;
        }
        out.push(OwnRevert {
            revert_commit: cand.revert_commit,
            landing: cand.landing,
            landing_tree: cand.landing_tree,
            landing_parent: cand.landing_parent,
        });
    }
    Ok(out)
}

/// Remove each [`OwnRevert`] landing's changes from `base_tree` in order via
/// the kernel's `op: "merge"` (`base` = landing tree, `tree` = current base
/// tree, `theirs` = landing's first-parent tree or empty tree).
///
/// Stops at the first conflicting step so the caller falls back to the
/// original merge base and records a diagnostic note in directory state.
pub(crate) fn base_without(
    center: &Center,
    base_tree: &str,
    reverts: &[OwnRevert],
) -> Result<BaseAdjust> {
    let mut cur = base_tree.to_string();
    for rev in reverts {
        let before_tree = match rev.landing_parent.as_deref() {
            Some(parent) => center.git.tree_of(parent)?,
            None => center.git.empty_tree()?,
        };
        let merged = center.merge_trees(&rev.landing_tree, &cur, &before_tree)?;
        if !merged.clean() {
            return Ok(BaseAdjust::Conflict {
                revert_commit: rev.revert_commit.clone(),
                landing: rev.landing.clone(),
                paths: merged.conflicts,
            });
        }
        cur = merged.tree;
    }
    Ok(BaseAdjust::Adjusted(cur))
}

fn plain_merge(
    center: &Center,
    change: Option<&str>,
    tree: &str,
    base: &str,
    theirs: Option<&str>,
) -> Result<Value> {
    let build = |chg: Option<&str>| {
        let mut req = json!({"op": "merge", "change": chg, "tree": tree, "base": base});
        if let Some(t) = theirs {
            req["theirs"] = json!(t);
        }
        ask(center, req)
    };
    match build(change) {
        Ok(m) => Ok(m),
        Err(e) if e.code == "not_found" && change.is_some() => build(None),
        Err(e) => Err(e),
    }
}

/// Compute the starting base tree for `base` before subtracting reverted
/// landings, honoring kernel `effective_base` when `change` is bound.
///
/// Note: kernel `merges::effective_base` runs `is_ancestor(landing, base)`
/// when `change` still has a live landing, which fails on a raw tree SHA.
/// Evaluating `effective_base` against the commit `base` first and then
/// passing the adjusted tree SHA with `change: null` keeps both rules working
/// without touching `crates/aigit-core`.
fn start_base_tree(center: &Center, change: Option<&str>, base: &str) -> Result<String> {
    let raw = center.git.tree_of(base)?;
    let Some(change) = change else {
        return Ok(raw);
    };
    let req = json!({
        "op": "merge",
        "change": change,
        "base": base,
        "tree": raw,
        "theirs": raw,
    });
    match ask(center, req) {
        Ok(ans) => Ok(ans["base_tree"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(raw)),
        Err(e) if e.code == "not_found" => Ok(raw),
        Err(e) => Err(e),
    }
}

/// Shared 3-way merge entry point for `sync` and `catch_up`: checks
/// [`own_reverts`] on `base..main`, adjusts the merge base when any exist, and
/// falls back to the unadjusted merge (returning an advisory note string to
/// persist on `wd.state.catch_up_error`) if adjusting the base conflicts.
pub(crate) fn merge_with_reverts(
    center: &Center,
    wd: &WorkDir,
    tree: &str,
    base: &str,
    main_hint: &str,
) -> Result<(Value, Option<String>)> {
    let mut target_main = main_hint.to_string();
    let mut reverts = own_reverts(center, wd, base, &target_main)?;
    if reverts.is_empty() {
        let m = plain_merge(center, wd.state.change.as_deref(), tree, base, None)?;
        let actual_main = text(&m["main"]);
        if actual_main.is_empty() || actual_main == target_main || actual_main == base {
            return Ok((m, None));
        }
        // Main advanced concurrently before `op: "merge"`; check if any revert
        // commit landed in the window.
        reverts = own_reverts(center, wd, base, &actual_main)?;
        if reverts.is_empty() {
            return Ok((m, None));
        }
        target_main = actual_main;
    }

    let start = start_base_tree(center, wd.state.change.as_deref(), base)?;
    match base_without(center, &start, &reverts)? {
        BaseAdjust::Adjusted(adjusted_tree) => {
            let mut m = plain_merge(center, None, tree, &adjusted_tree, Some(&target_main))?;
            // Pin reported `main` to `target_main` so `merging_in` and `tree`
            // stay strictly consistent if main moved concurrently.
            m["main"] = json!(target_main);
            Ok((m, None))
        }
        BaseAdjust::Conflict {
            revert_commit,
            landing,
            paths,
        } => {
            let rev_short: String = revert_commit.chars().take(8).collect();
            let land_short: String = landing.chars().take(8).collect();
            let why = format!(
                "越过撤回提交 {rev_short} 时无法从基线去掉被撤落地 {land_short}（冲突：{}），已按原基线合并",
                paths.join("、")
            );
            let mut m = plain_merge(
                center,
                wd.state.change.as_deref(),
                tree,
                base,
                Some(&target_main),
            )?;
            m["main"] = json!(target_main);
            Ok((m, Some(why)))
        }
    }
}

/// Whether `base` has crossed every reverted landing of a change (for each
/// landing, either `landing` was never in `base` or its `reverted` commit is
/// an ancestor of `base`).
fn crossed_reverts(center: &Center, landings: &[Value], base: &str) -> bool {
    landings.iter().all(|l| {
        let Some(main_commit) = l["main_commit"].as_str() else {
            return false;
        };
        let Some(reverted) = l["reverted"].as_str() else {
            return false;
        };
        match center.git.is_ancestor(main_commit, base) {
            Ok(false) => true,
            Ok(true) => center.git.is_ancestor(reverted, base).unwrap_or(false),
            Err(_) => false,
        }
    })
}

impl WorkDir {
    /// Re-run detached reopened-change reconciliation after this directory's
    /// baseline advances (e.g. after `catch_up` or `sync` crosses a revert).
    pub(super) fn reconcile_detached(&mut self, center: &Center, known_base: &str) -> Result<()> {
        let Some(me) = dir_id(&self.gitdir) else {
            return Ok(());
        };
        let (main, open) = open_for_dir_at(center, &me, Some(known_base))?;
        let detached: Vec<Value> = open
            .into_iter()
            .filter(|item| item["dir"]["attached"] != true)
            .collect();
        if !detached.is_empty() {
            self.reconcile_detached_items(center, &main, &detached, Some(known_base));
        }
        Ok(())
    }

    /// Reconcile detached reopened changes (`dir.attached == false`) belonging
    /// to this directory (`docs/plan-revert.md` §2):
    /// - has a live landing -> schedule close (`landed`);
    /// - all landings reverted and baseline crossed every revert (or never
    ///   contained the landing): bind if directory has no change, else schedule
    ///   close (`closed`);
    /// - not crossed yet -> leave untouched.
    pub(super) fn reconcile_detached_items(
        &mut self,
        center: &Center,
        main: &str,
        detached: &[Value],
        known_base: Option<&str>,
    ) {
        let mut base_cache: Option<Option<String>> = known_base.map(|b| Some(b.to_string()));
        // Iterate newest-first so if multiple reverted changes return together
        // (e.g. `aigit revert --to`), the directory rebinds to the newest one
        // and merges/closes the older ones into it.
        for item in detached.iter().rev() {
            let Some(cid) = item["id"].as_str() else {
                continue;
            };
            let landings = item["landings"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let has_live = item["last_landing"].is_object()
                || landings.iter().any(|l| l["reverted"].is_null());
            let qstate = item["last_entry_state"].as_str().unwrap_or("");
            if has_live {
                if self.state.change.as_deref() == Some(cid) {
                    self.forget();
                    self.state_dirty.set(true);
                }
                if !is_in_line(qstate) {
                    self.queue_close(cid, "landed");
                }
                continue;
            }
            let all_reverted =
                !landings.is_empty() && landings.iter().all(|l| l["reverted"].is_string());
            if !all_reverted {
                continue;
            }
            let base = match &base_cache {
                Some(b) => b.as_deref(),
                None => {
                    let computed = (!main.is_empty())
                        .then(|| self.base_against(center, main).ok())
                        .flatten();
                    base_cache = Some(computed);
                    base_cache.as_ref().and_then(Option::as_deref)
                }
            };
            let Some(base) = base else {
                continue;
            };
            if !crossed_reverts(center, landings, base) {
                continue;
            }
            if self.state.change.as_deref() == Some(cid) {
                if self.state.last_landed.take().is_some() {
                    self.state_dirty.set(true);
                }
            } else if self.state.change.is_none() {
                self.rebind_reverted(cid, item, landings);
            } else if !is_in_line(qstate) {
                self.queue_close(cid, "closed");
            }
        }
    }

    fn rebind_reverted(&mut self, cid: &str, item: &Value, landings: &[Value]) {
        self.forget();
        self.state.change = Some(cid.to_string());
        self.state.last_landed = None;
        // Seed `last_version` from the reverted landing's version (the content
        // now remaining in this directory) so multi-version changes continue
        // cleanly without false `changed` or collaborator-adopt conflicts.
        if let Some(landed_ver) = landings
            .iter()
            .rev()
            .find_map(|l| l["version"].as_str().filter(|v| !v.is_empty()))
        {
            self.state.last_version = Some(landed_ver.to_string());
            if item["latest"]["commit"].as_str() == Some(landed_ver) {
                self.state.last_tree = item["latest"]["tree"].as_str().map(str::to_string);
                self.state.last_base = item["latest"]["base"].as_str().map(str::to_string);
                self.state.last_head = item["latest"]["head"].as_str().map(str::to_string);
            }
        }
        self.state_dirty.set(true);
    }

    fn queue_close(&self, change: &str, reason: &str) {
        let mut list = self.pending_closes.borrow_mut();
        if !list.iter().any(|(c, _)| c == change) {
            list.push((change.to_string(), reason.to_string()));
        }
    }

    /// Execute any detached-change closes queued by `align_binding` or
    /// `reconcile_detached`. Never called by read-only `aigit status`.
    pub(super) fn flush_pending_closes(&self, center: &Center) -> Result<()> {
        let pending = std::mem::take(&mut *self.pending_closes.borrow_mut());
        for (change, reason) in pending {
            let req = json!({
                "op": "close",
                "change": change,
                "reason": reason,
                "expect": {"queued": false},
            });
            match center.ask(req) {
                Ok(_) => {}
                Err(e) if e.code == "changed" || e.code == "not_found" => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
