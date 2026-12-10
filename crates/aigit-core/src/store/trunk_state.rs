//! Pure in-memory `trunk_landings` state driven solely by `trunk_step::eval_batch`.
//! Used by `reconcile_verify::verify_main_history` and unit/differential tests.

use super::trunk_step::{BatchPlan, PriorCommit, PriorTrunk, eval_batch};
use crate::error::Result;
use crate::git::StepBatch;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrunkRow {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub step_no: i64,
    pub batch_ord: i64,
    pub on_first_parent: bool,
    pub reverted_by: Option<String>,
    pub reverted_step: Option<i64>,
    pub spell_live: bool,
    pub spell_reverted_by: Option<String>,
    pub spell_reverted_step: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TrunkState {
    pub rows: BTreeMap<String, TrunkRow>,
    pub known_versions: HashSet<(String, String)>,
}

impl PriorTrunk for TrunkState {
    fn commit_info(&self, commit: &str) -> Result<Option<PriorCommit>> {
        Ok(self.rows.get(commit).map(|r| PriorCommit {
            change_id: r.change_id.clone(),
            version: r.version.clone(),
            reverted_by: r.reverted_by.clone(),
        }))
    }

    fn live_spell(&self, change: &str, version: &str) -> Result<Option<String>> {
        Ok(self
            .rows
            .values()
            .filter(|r| {
                r.change_id == change
                    && r.version == version
                    && r.spell_live
                    && r.spell_reverted_by.is_none()
            })
            .max_by_key(|r| (r.step_no, r.batch_ord))
            .map(|r| r.main_commit.clone()))
    }

    fn has_version(&self, change: &str, version: &str) -> Result<bool> {
        Ok(self
            .known_versions
            .contains(&(version.to_string(), change.to_string())))
    }
}

impl TrunkState {
    pub(crate) fn apply_batch(&mut self, batch: &StepBatch, step_no: i64) -> Result<BatchPlan> {
        let plan = eval_batch(self, batch, step_no, None)?;
        for ins in &plan.inserts {
            self.rows.insert(
                ins.main_commit.clone(),
                TrunkRow {
                    main_commit: ins.main_commit.clone(),
                    change_id: ins.change_id.clone(),
                    version: ins.version.clone(),
                    step_no: ins.step_no,
                    batch_ord: ins.batch_ord,
                    on_first_parent: ins.on_first_parent,
                    reverted_by: ins.reverted_by.clone(),
                    reverted_step: ins.reverted_step,
                    spell_live: ins.spell_live,
                    spell_reverted_by: None,
                    spell_reverted_step: None,
                },
            );
        }
        for cr in &plan.prior_commit_reverts {
            if let Some(row) = self.rows.get_mut(&cr.target)
                && row.reverted_by.is_none()
            {
                row.reverted_by = Some(cr.reverted_by.clone());
                row.reverted_step = Some(cr.reverted_step);
            }
        }
        for sr in &plan.prior_spell_reverts {
            if let Some(row) = self.rows.get_mut(&sr.spell_commit)
                && row.spell_reverted_by.is_none()
            {
                row.spell_reverted_by = Some(sr.reverted_by.clone());
                row.spell_reverted_step = Some(sr.reverted_step);
            }
        }
        Ok(plan)
    }

    pub(crate) fn replay_all(
        batches: &[StepBatch],
        known_versions: HashSet<(String, String)>,
    ) -> Result<Self> {
        let mut st = Self {
            rows: BTreeMap::new(),
            known_versions,
        };
        for (i, batch) in batches.iter().enumerate() {
            st.apply_batch(batch, (i + 1) as i64)?;
        }
        Ok(st)
    }

    /// Projected `(landings, reverted)` maps for known versions.
    pub(crate) fn projected_tables(
        &self,
    ) -> (BTreeMap<String, (String, String)>, BTreeMap<String, String>) {
        let mut landings = BTreeMap::new();
        let mut reverted = BTreeMap::new();
        for row in self.rows.values() {
            if !row.spell_live
                || !self
                    .known_versions
                    .contains(&(row.version.clone(), row.change_id.clone()))
            {
                continue;
            }
            landings.insert(
                row.main_commit.clone(),
                (row.change_id.clone(), row.version.clone()),
            );
            if let Some(rev) = &row.spell_reverted_by {
                reverted.insert(row.main_commit.clone(), rev.clone());
            }
        }
        (landings, reverted)
    }
}
