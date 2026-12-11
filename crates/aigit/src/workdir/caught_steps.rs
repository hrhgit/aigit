//! A bounded record of the visible changes made by automatic follow. Usually
//! both endpoints are already trunk commits. A dirty checkout can have a
//! different tree, so remember a snapshot commit for that endpoint instead.
use super::{WorkDir, state::Merging};
use crate::center::Center;
use aigit_core::{error::Result, platform::now};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
pub struct CaughtStepRecord {
    pub base: String,
    pub main: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<[String; 2]>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum CaughtStep {
    Current(CaughtStepRecord),
    Legacy(super::compat::LegacyCaughtStep),
}
impl CaughtStep {
    pub(super) fn report(&self, center: &Center) -> Result<CaughtStepView> {
        match self {
            Self::Legacy(row) => Ok(row.to_view()),
            Self::Current(s) => {
                let (from, to) = s
                    .snapshots
                    .as_ref()
                    .map_or((&s.base, &s.main), |[a, b]| (a, b));
                Ok(CaughtStepView {
                    base: s.base.clone(),
                    main: s.main.clone(),
                    before_tree: center.git.tree_of(from)?,
                    after_tree: center.git.tree_of(to)?,
                })
            }
        }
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

impl CaughtStepView {
    /// The same step as the older `caught_up_steps` four-element array.
    pub(super) fn row(&self) -> [&str; 4] {
        [&self.base, &self.main, &self.before_tree, &self.after_tree]
    }
}
impl WorkDir {
    pub(super) fn clear_steps(&mut self) {
        self.state.caught_up_steps.clear();
        self.state.caught_up_from = None;
        self.state.caught_up_to = None;
        self.state_dirty.set(true);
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
        if self.state.caught_up_to.as_deref() == Some(main) {
            return;
        }
        let steps = &mut self.state.caught_up_steps;
        steps.push(CaughtStep::Current(CaughtStepRecord {
            base: base.into(),
            main: main.into(),
            snapshots,
        }));
        if steps.len() > 20 {
            steps.drain(..steps.len() - 20);
        }
        self.state.caught_up_from = steps.first().map(|s| match s {
            CaughtStep::Legacy(row) => row.base().to_owned(),
            CaughtStep::Current(row) => row.base.clone(),
        });
        self.state.caught_up_to = Some(main.into());
        self.state.catch_up_error.clear();
    }
}
