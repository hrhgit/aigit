//! Every piece of code that reads what an older aigit left in a work
//! directory or the center lives here, with the condition for deleting it.
//!
//! - `aigit-work.json` fields that are gone (`absorbed_reverts`,
//!   `caught_up_from`, `caught_up_to`, and others): serde ignores unknown
//!   fields, and the next write drops them. Nothing to delete; noted here so
//!   nobody adds an import for them.
//! - `parse_write_step`: tolerates legacy `WriteStep` fields removed when
//!   two-phase recovery was replaced by single-path rollback (`phase`,
//!   `trunk_main`, `staged`, `Action::Merge::{follow_base, commit_base}`,
//!   `Action::Adopt::{conflicts, merging}`). Delete this helper and its compat
//!   test two weeks after release (发版后两周).
//! - `legacy_verdict`: settles `WriteStep` records without `format` (written
//!   before the exact ref target `ref_to` was persisted). Only an exact result
//!   counts as done, a ref at `from` whose writes are verifiably undone drops
//!   the record, anything else keeps the scene. Delete once no format-0 record
//!   is left (发版后两周).
//! - `is_legacy_tracked_dir`: treats a worktree with `aigit-work.json` but no
//!   `aigit-dir-id` as tracked (pre-0.4 directories created before `connect` /
//!   `enlist` always wrote `aigit-dir-id`). Delete once every pre-0.4 worktree
//!   has been re-connected or enlisted (发版后两周).
//! - `is_legacy_missing_machine`: treats center change records with missing or
//!   empty `dir.machine` as local (pre-0.4 / minimal records created before
//!   `publish` always sent `dir.machine`). Delete one stable release after all
//!   callers send `dir.machine` and no pre-0.4 center rows lack it.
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
use super::recover_files::{Action, WriteStep};
use super::step_verdict::{Position, Verdict};
use crate::center::Center;
use aigit_core::error::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// 0.3 four-element `[base, main, before_tree, after_tree]` row in `caught_up_steps`.
#[derive(Serialize, Deserialize, Clone)]
#[serde(transparent)]
pub struct LegacyCaughtStep([String; 4]);

impl LegacyCaughtStep {
    pub(super) fn main(&self) -> &str {
        &self.0[1]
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

/// Fallback for pre-0.4 worktrees that have `aigit-work.json` without
/// `aigit-dir-id` (delete once every pre-0.4 worktree has been re-connected or
/// enlisted: 发版后两周).
pub(super) fn is_legacy_tracked_dir(gitdir: &Path) -> bool {
    gitdir.join(super::state::STATE).is_file()
}

/// Fallback treating missing or empty `dir.machine` on center records as local
/// (delete one stable release after all callers send `dir.machine` and no
/// pre-0.4 center rows lack it).
pub(super) fn is_legacy_missing_machine(item: &Value) -> bool {
    item["dir"]["machine"].as_str().is_none_or(str::is_empty)
}

/// Parse `aigit-apply.json` / `mainhook.json`, tolerating legacy `phase`,
/// `trunk_main`, `staged`, and removed action fields (delete two weeks after
/// release: 发版后两周).
pub(crate) fn parse_write_step(bytes: &[u8]) -> std::result::Result<WriteStep, serde_json::Error> {
    serde_json::from_slice(bytes)
}

/// Settle a format-0 record that never says whether its ref move started:
/// an exact result is done; a ref at `from` counts only with the same
/// independent evidence as a current record (`writes_undone`); anything else
/// keeps the scene.
pub(super) fn legacy_verdict(
    step: &WriteStep,
    center: &Center,
    wd: &mut WorkDir,
    pos: &Position,
) -> Result<Verdict> {
    let at = step.moved_ref(center, pos)?;
    let exact = match (&step.action, at.as_deref()) {
        (_, None) => false,
        (Action::Merge { .. }, Some(at)) => {
            at == step.to || {
                let info = center.git.commit_info(at)?;
                info.parents.len() == 2
                    && info.parents[0] == step.from
                    && info.parents[1] == step.to
            }
        }
        (Action::Abandon, Some(at)) => step.index.is_some() && at == step.to,
        (_, Some(at)) => at == step.to,
    };
    if exact {
        return Ok(Verdict::Done);
    }
    if at.as_deref() == Some(step.from.as_str()) && step.writes_undone(center, wd, pos)? {
        return Ok(Verdict::Undone);
    }
    let why = "旧版留下的记录没有写下引用要移到哪个确切提交，判断不了它做到了哪一步";
    Ok(Verdict::Unknown {
        why: why.into(),
        at,
    })
}

/// Turn the 0.3 `state.applying` record into a `WriteStep` journal.
pub(super) fn import_applying(wd: &mut WorkDir) -> Result<Option<WriteStep>> {
    let (Some(files), Some(m)) = (wd.state.applying.clone(), wd.state.merging.as_ref()) else {
        return Ok(None);
    };
    let step = WriteStep {
        git_dir: None,
        branch: m.branch.clone(),
        from: m.head.clone(),
        to: m.main.clone(),
        files,
        action: Action::Merge {
            conflicts: wd.state.unresolved.clone(),
        },
        index: None,
        format: 0,
        ref_to: None,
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
        git_dir: None,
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
        index: None,
        format: 0,
        ref_to: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::parse_write_step;
    use crate::workdir::recover_files::Action;
    use serde_json::json;

    #[test]
    fn legacy_write_step_with_phase_trunk_main_and_staged_parses_cleanly() {
        let merge_raw = json!({
            "branch": "refs/heads/aigit/w1",
            "from": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "to": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "files": {"from": "1111111111111111111111111111111111111111", "to": "2222222222222222222222222222222222222222"},
            "action": {"merge": {"follow_base": "cccccccccccccccccccccccccccccccccccccccc", "conflicts": ["f.txt"], "commit_base": "dddddddddddddddddddddddddddddddddddddddd"}},
            "phase": "written",
            "trunk_main": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "staged": ["f.txt"]
        });
        let step = parse_write_step(&serde_json::to_vec(&merge_raw).unwrap()).unwrap();
        assert!(matches!(step.action, Action::Merge { ref conflicts } if conflicts == &["f.txt"]));
        assert!(step.index.is_none());
        assert_eq!(
            step.format, 0,
            "legacy records settle through `legacy_verdict`"
        );
        assert!(step.ref_to.is_none());

        let adopt_raw = json!({
            "branch": "refs/heads/aigit/w1",
            "from": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "to": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "files": {"from": "1111111111111111111111111111111111111111", "to": "2222222222222222222222222222222222222222"},
            "action": {"adopt": {
                "version": {"commit": "vvvv", "tree": "tttt", "base": "bbbb"},
                "conflicts": ["f.txt"],
                "merging": "mmmm"
            }},
            "phase": "writing"
        });
        let step2 = parse_write_step(&serde_json::to_vec(&adopt_raw).unwrap()).unwrap();
        assert!(matches!(step2.action, Action::Adopt { ref version } if version.commit == "vvvv"));
    }

    #[test]
    fn legacy_origin_fallbacks_and_in_line_states() {
        assert!(super::is_legacy_missing_machine(&json!({})));
        assert!(super::is_legacy_missing_machine(
            &json!({"dir": {"machine": ""}})
        ));
        assert!(!super::is_legacy_missing_machine(
            &json!({"dir": {"machine": "m1"}})
        ));
        assert_eq!(crate::workdir::IN_LINE, &["queued", "waiting"]);
        assert!(!crate::workdir::is_in_line("running"));
    }
}
