//! Follow a snapshot of trunk history in order. Each successful write commits its
//! own baseline, so a later command can rebuild this plan from HEAD.
use super::{WorkDir, items, reverted_status};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::git::StepBatch;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ops::ControlFlow,
};

type OwnLanding<'a> = (&'a str, Option<String>, Option<&'a str>);

/// Ordinarily the merge tip represents the last own landing in one
/// first-parent step. Once the same step also took back an own landing,
/// that would skip the base from which its removal has to be merged.
/// Replay the directory's actual landing commits in ancestry order then.
fn own_targets<'a>(
    batch: &'a StepBatch,
    own: &'a HashMap<&str, OwnLanding<'a>>,
) -> Vec<(&'a str, &'a OwnLanding<'a>)> {
    let matches = batch
        .commits
        .iter()
        .filter_map(|c| own.get(c.id.as_str()).map(|info| (c.id.as_str(), info)));
    let Some((_, last)) = matches.clone().next_back() else {
        return Vec::new();
    };
    if batch.commits.len() > 1 && matches.clone().any(|(_, info)| info.2.is_some()) {
        let ids: HashSet<_> = batch.commits.iter().map(|c| c.id.as_str()).collect();
        if matches
            .clone()
            .any(|(_, info)| info.2.is_some_and(|id| ids.contains(id)))
        {
            return matches.collect();
        }
    }
    vec![(&batch.tip_id, last)]
}

pub(crate) struct FollowSteps {
    missed: Vec<Target>,
    main: Target,
}

pub(crate) struct Target {
    pub commit: String,
    /// The change an own landing belongs to; `None` for current main.
    change: Option<String>,
    /// The directory's HEAD when it published the landed version.
    head: Option<String>,
    /// `head` of the previous own landing in this walk when it lies in this
    /// `head`'s ancestry: the local commits between them are this landing's own.
    prev_head: Option<String>,
}

impl FollowSteps {
    pub(crate) fn for_dir(center: &Center, wd: &WorkDir, base: &str, main: &str) -> Result<Self> {
        let history = if base == main {
            Vec::new()
        } else {
            reverted_status::history(center, &wd.gitdir)?
        };
        Self::from_history(center, &history, base, main)
    }

    pub(super) fn from_history(
        center: &Center,
        history: &[Value],
        base: &str,
        main: &str,
    ) -> Result<Self> {
        let mut missed: Vec<Target> = Vec::new();
        if base != main {
            let mut own = HashMap::new();
            for c in history {
                let Some(change) = c["id"].as_str() else {
                    continue;
                };
                for l in items(&c["landings"]) {
                    let Some(id) = l["main_commit"].as_str() else {
                        continue;
                    };
                    if id != base && !own.contains_key(id) && center.git.is_ancestor(base, id)? {
                        own.insert(
                            id,
                            (
                                change,
                                l["head"].as_str().map(str::to_string),
                                l["reverted"].as_str(),
                            ),
                        );
                    }
                }
            }
            if !own.is_empty() {
                let mut last_head: Option<String> = None;
                for batch in center.git.step_batches(Some(base), main)? {
                    for (commit, (change, head, _)) in own_targets(&batch, &own) {
                        if commit != batch.tip_id
                            && let Some(previous) = missed.last()
                            && !center.git.is_ancestor(&previous.commit, commit)?
                        {
                            return aigit_core::error::err(
                                "blocked",
                                "本目录的几次落地分属不同分支，不能把基线退到另一条分支，请先核对落地历史",
                            );
                        }
                        let head = head.clone();
                        let prev_head = match (last_head.take(), &head) {
                            (Some(prev), Some(h))
                                if prev != *h && center.git.is_ancestor(&prev, h)? =>
                            {
                                Some(prev)
                            }
                            _ => None,
                        };
                        last_head = head.clone();
                        missed.push(Target {
                            commit: commit.into(),
                            change: Some((*change).into()),
                            head,
                            prev_head,
                        });
                    }
                }
            }
        }
        Ok(Self {
            missed,
            main: Target {
                commit: main.into(),
                change: None,
                head: None,
                prev_head: None,
            },
        })
    }

    pub(crate) fn missed(&self) -> Option<&str> {
        self.missed.first().map(|t| t.commit.as_str())
    }

    pub(super) fn all_own_followed(&self, center: &Center, base: &str) -> Result<bool> {
        match self.missed.last() {
            Some(last) => center.git.is_ancestor(&last.commit, base),
            None => Ok(true),
        }
    }

    pub(crate) fn walk<B>(
        &self,
        base: &str,
        mut step: impl FnMut(&str, &Target) -> Result<ControlFlow<B>>,
    ) -> Result<Option<B>> {
        let mut from = base;
        for to in self.missed.iter().chain(std::iter::once(&self.main)) {
            if from != to.commit
                && let ControlFlow::Break(stop) = step(from, to)?
            {
                return Ok(Some(stop));
            }
            from = &to.commit;
        }
        Ok(None)
    }
}

impl Target {
    /// Merge `tree` (currently based on `base`) with `self.commit`. The kernel
    /// works out the effective base (`op: "merge"` with `change` and `version`),
    /// counting only landings up to the version this directory carries and as of
    /// `self.commit` (docs/core/merge.md). A step onto an own landing uses the
    /// change that landing belongs to, which may be closed or other than the
    /// directory's current `change`. When no carried version can be identified,
    /// `change` is omitted.
    pub(crate) fn merge(
        &self,
        center: &Center,
        wd: &WorkDir,
        tree: &str,
        base: &str,
    ) -> Result<Value> {
        let mut req = json!({"op": "merge", "base": base, "tree": tree, "theirs": self.commit});
        if let Some(change) = self.change.as_deref().or(wd.state.change.as_deref())
            && let Some(version) = wd.carried_version_for(center, change)?
        {
            req["change"] = json!(change);
            req["version"] = json!(version);
        }
        center.ask(req)
    }

    /// Effective base tree for `compute_finalize_head` when the directory has
    /// local commits (`head != fork`) and an own landing's recorded HEAD commit
    /// already lies in `head`'s ancestry. Prevents uncommitted edits from being
    /// pulled into the `Aigit-Catch-Up` commit due to a false commit-level
    /// conflict with the directory's own landing.
    pub(super) fn commit_base(
        &self,
        center: &Center,
        head: &str,
        fork: &str,
    ) -> Result<Option<String>> {
        if self.change.is_none() || head == fork {
            return Ok(None);
        }
        let Some(v_head) = self.head.as_deref() else {
            return Ok(None);
        };
        if v_head == fork || !center.git.is_ancestor(v_head, head)? {
            return Ok(None);
        }
        let v_head_tree = center.git.tree_of(v_head)?;
        if center.git.is_ancestor(fork, v_head)? {
            return Ok(Some(v_head_tree));
        }
        // Local commits since the previous own landing (already in `fork`)
        // are this landing's own: measure them from there (docs/core/merge.md,
        // same base, earlier version).
        let common = match &self.prev_head {
            Some(prev) => Some(prev.clone()),
            None => center.git.merge_base(v_head, fork)?,
        };
        let Some(common) = common else {
            return Ok(None);
        };
        let fork_tree = center.git.tree_of(fork)?;
        let shared = center.merge_trees(&common, &v_head_tree, &fork_tree)?;
        Ok(Some(super::resolution::keep_clean_paths(
            center,
            shared,
            &v_head_tree,
            &fork_tree,
            &fork_tree,
        )?))
    }
}
