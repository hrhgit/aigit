//! Follow a snapshot of trunk history in order. Each successful write commits its
//! own baseline, so a later command can rebuild this plan from HEAD.
use super::resolution::keep_clean_paths;
use super::{WorkDir, ask, items, reverted_status};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::{collections::HashMap, ops::ControlFlow};

pub(crate) struct FollowSteps {
    missed: Vec<Target>,
    main: Target,
}

pub(crate) struct Target {
    pub commit: String,
    version: Option<String>,
    head: Option<String>,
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
        let mut missed = Vec::new();
        if base != main {
            let mut own = HashMap::new();
            for c in history {
                for l in items(&c["landings"]) {
                    let (Some(id), Some(v)) = (l["main_commit"].as_str(), l["version"].as_str())
                    else {
                        continue;
                    };
                    if id != base && !own.contains_key(id) && center.git.is_ancestor(base, id)? {
                        own.insert(id, (v, l["head"].as_str().map(str::to_string)));
                    }
                }
            }
            if !own.is_empty() {
                let range = format!("{base}..{main}");
                let interval =
                    center
                        .git
                        .run(&["rev-list", "--first-parent", "--reverse", &range, "--"])?;
                missed.extend(interval.lines().filter_map(|id| {
                    own.get(id).map(|(v, head)| Target {
                        commit: id.into(),
                        version: Some((*v).into()),
                        head: head.clone(),
                    })
                }));
            }
        }
        Ok(Self {
            missed,
            main: Target {
                commit: main.into(),
                version: None,
                head: None,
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
    /// Merge `tree` (currently based on `base`) with `self.commit`.
    ///
    /// For the final non-own step (`version.is_none()`), delegates effective
    /// base calculation to the kernel (`op: "merge"` with `change`). For an
    /// explicit own-landing step (`version.is_some()`), puts the landed version
    /// onto `base` per-path (reverting only conflicting paths, never discarding
    /// cleanly merged paths) because kernel `effective_base` only sees live
    /// landings and falls back the whole tree on conflict.
    pub(crate) fn merge(
        &self,
        center: &Center,
        change: Option<&str>,
        tree: &str,
        base: &str,
    ) -> Result<Value> {
        let Some(version) = &self.version else {
            let mut req = json!({"op": "merge", "base": base, "tree": tree, "theirs": self.commit});
            if let Some(change) = change {
                req["change"] = json!(change);
            }
            return ask(center, req);
        };
        let base_tree = center.git.tree_of(base)?;
        let mut ancestor = base_tree.clone();
        let info = center.git.commit_info(version)?;
        if let Some(parent) = info.parents.first() {
            if parent == base {
                ancestor = info.tree;
            } else {
                let shared = center.merge_trees(parent, &info.tree, &base_tree)?;
                ancestor = keep_clean_paths(center, shared, &base_tree)?;
            }
        }
        ask(
            center,
            json!({"op": "merge", "base": ancestor, "tree": tree, "theirs": self.commit}),
        )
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
        if self.version.is_none() || head == fork {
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
        let Some(common) = center.git.merge_base(v_head, fork)? else {
            return Ok(None);
        };
        let fork_tree = center.git.tree_of(fork)?;
        let shared = center.merge_trees(&common, &v_head_tree, &fork_tree)?;
        Ok(Some(keep_clean_paths(center, shared, &fork_tree)?))
    }
}
