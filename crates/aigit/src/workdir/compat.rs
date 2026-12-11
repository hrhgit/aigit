//! Every piece of code that reads what an older aigit left in a work
//! directory or the center lives here, with the condition for deleting it.
//!
//! - `aigit-work.json` fields that are gone (`absorbed_reverts` and others):
//!   serde ignores unknown fields, and the next write drops them. Nothing to
//!   delete; noted here so nobody adds an import for them.
//! - `import_applying`: the 0.3 `applying` field of `aigit-work.json`, an
//!   interrupted worktree write from before `aigit-apply.json`. Delete once
//!   every worktree last opened by 0.3 has been opened again.
//! - `import_main_journal`: the 0.3 `mainhook.json` layout. Delete once every
//!   0.3 main-checkout journal has been consumed.
//! - `LegacyCaughtStep`: 0.3 four-element array rows of `caught_up_steps`.
//!   Delete together with `import_applying`.
//! - `legacy_caught_step_rows`: JSON output compatibility emitting the 0.3
//!   four-element `caught_up_steps` array alongside `caught_up_step_list`.
//!   Delete once all callers (including `aigit-agent`) read only `caught_up_step_list`.
use super::TreeMove;
use super::WorkDir;
use super::caught_steps::CaughtStepView;
use super::recover_files::{Action, WritePhase, WriteStep};
use crate::center::Center;
use aigit_core::error::Result;
use serde::{Deserialize, Serialize};

/// 0.3 four-element `[base, main, before_tree, after_tree]` row in `caught_up_steps`.
#[derive(Serialize, Deserialize, Clone)]
#[serde(transparent)]
pub struct LegacyCaughtStep([String; 4]);

impl LegacyCaughtStep {
    pub(super) fn base(&self) -> &str {
        &self.0[0]
    }

    pub(super) fn to_view(&self) -> CaughtStepView {
        CaughtStepView {
            base: self.0[0].clone(),
            main: self.0[1].clone(),
            before_tree: self.0[2].clone(),
            after_tree: self.0[3].clone(),
        }
    }
}

/// Emit the 0.3 four-element `caught_up_steps` JSON array from `CaughtStepView`
/// rows. Delete once all callers read only `caught_up_step_list`.
pub(super) fn legacy_caught_step_rows(steps: &[CaughtStepView]) -> Vec<[&str; 4]> {
    steps
        .iter()
        .map(|s| [&*s.base, &*s.main, &*s.before_tree, &*s.after_tree])
        .collect()
}

/// Turn the 0.3 `state.applying` record into a `WriteStep` journal.
pub(super) fn import_applying(wd: &mut WorkDir) -> Result<Option<WriteStep>> {
    let (Some(files), Some(m)) = (wd.state.applying.clone(), wd.state.merging.as_ref()) else {
        return Ok(None);
    };
    let step = WriteStep {
        branch: m.branch.clone(),
        from: m.head.clone(),
        to: m.main.clone(),
        files,
        action: Action::Merge {
            follow_base: m.follow_step.as_ref().map(|s| s[0].clone()),
            conflicts: wd.state.unresolved.clone(),
            commit_base: m.commit_base.clone(),
        },
        phase: WritePhase::Writing,
        trunk_main: None,
        staged: Vec::new(),
    };
    step.save(&wd.pending_write())?;
    wd.state.applying = None;
    wd.save()?;
    Ok(Some(step))
}

/// Read a 0.3 `mainhook.json`. `None`: not that layout either.
pub(crate) fn import_main_journal(center: &Center, bytes: &[u8]) -> Result<Option<WriteStep>> {
    #[derive(serde::Deserialize)]
    struct Old {
        branch: String,
        from: String,
        to: String,
        #[serde(default)]
        follow: bool,
    }
    let Ok(old) = serde_json::from_slice::<Old>(bytes) else {
        return Ok(None);
    };
    Ok(Some(WriteStep {
        files: TreeMove {
            from: center.git.tree_of(&old.from)?,
            to: center.git.tree_of(&old.to)?,
        },
        branch: Some(old.branch),
        from: old.from,
        to: old.to,
        action: if old.follow {
            Action::Follow
        } else {
            Action::Replay
        },
        phase: WritePhase::Writing,
        trunk_main: None,
        staged: Vec::new(),
    }))
}
