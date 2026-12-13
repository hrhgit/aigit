//! A bounded record of the visible changes made by automatic follow. Usually
//! both endpoints are already trunk commits. A dirty checkout can have a
//! different tree, so remember a snapshot commit for that endpoint instead.
use super::{WorkDir, state::Merging};
use crate::center::Center;
use aigit_core::{error::Result, platform::now};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
pub struct CaughtStep {
    pub base: String,
    pub main: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<[String; 2]>,
}

impl CaughtStep {
    pub(super) fn report(&self, center: &Center) -> Result<CaughtStepView> {
        let (from, to) = self
            .snapshots
            .as_ref()
            .map_or((&self.base, &self.main), |[a, b]| (a, b));
        Ok(CaughtStepView {
            base: self.base.clone(),
            main: self.main.clone(),
            before_tree: center.git.tree_of(from)?,
            after_tree: center.git.tree_of(to)?,
        })
    }
}

/// One automatic follow step as reported in `caught_up_step_list`: the base
/// and target trunk commits, and the directory's trees before and after.
#[derive(Serialize)]
pub(super) struct CaughtStepView {
    pub base: String,
    pub main: String,
    pub before_tree: String,
    pub after_tree: String,
}

impl super::State {
    /// Target main commit of the latest recorded catch-up step (computed, not persisted).
    pub(super) fn caught_up_to(&self) -> Option<&str> {
        self.caught_up_steps.last().map(|step| step.main.as_str())
    }
}

impl WorkDir {
    pub(super) fn clear_steps(&mut self) {
        if !self.state.caught_up_steps.is_empty() {
            self.state.caught_up_steps.clear();
            self.state_dirty.set(true);
        }
    }
    pub(super) fn record_follow(&mut self, center: &Center, m: &Merging) -> Result<()> {
        let Some([base, from, to]) = &m.follow_step else {
            return Ok(());
        };
        let endpoint = |commit: &str, tree: &str| -> Result<String> {
            if center.git.tree_of(commit)? == tree {
                return Ok(commit.into());
            }
            center.git.commit_tree(
                tree,
                &[commit],
                "aigit: 跟随时的目录快照\n",
                &self.ident(),
                now(),
            )
        };
        let before = endpoint(base, from)?;
        let after = if from == to {
            before.clone()
        } else {
            endpoint(&m.main, to)?
        };
        let snapshots = (before != *base || after != m.main).then_some([before, after]);
        self.record_step(base, &m.main, snapshots);
        Ok(())
    }
    pub(super) fn record_step(&mut self, base: &str, main: &str, snapshots: Option<[String; 2]>) {
        if self.state.caught_up_to() == Some(main) {
            return;
        }
        let steps = &mut self.state.caught_up_steps;
        steps.push(CaughtStep {
            base: base.into(),
            main: main.into(),
            snapshots,
        });
        if steps.len() > 20 {
            steps.drain(..steps.len() - 20);
        }
        self.state.catch_up_error.clear();
    }
}
