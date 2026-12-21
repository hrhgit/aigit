//! Single source of truth for trunk landing and revert queries.
//!
//! Every kernel subsystem (`queue`, `merges`, `publish`, `names`, `store`)
//! asks landing/revert questions through this module.
use crate::names::Who;

/// Landing indexed by its commit on trunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommitLanding {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub reverted_by: Option<String>,
    pub step_no: i64,
    pub batch_ord: i64,
    pub on_first_parent: bool,
}

/// Live landing snapshot used for state-diff event emission and `order`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveLanding {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub created: i64,
    pub step_no: i64,
    pub batch_ord: i64,
    pub who: Option<Who>,
}

/// Revert metadata for one landing commit (`history_diff.rs`).
pub(crate) struct RevertInfo {
    pub reverted_by: String,
    pub reverted_step: Option<i64>,
    pub reverted_ord: Option<i64>,
    /// Where the landing itself sits on trunk.
    pub step_no: i64,
    pub batch_ord: i64,
}

/// Row returned for `changes[*].landings`: `(version, main_commit, reverted_by,
/// name, email, machine, machine_id, agent, head)`.
pub(crate) type ChangeLandingRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// `(main_commit, version, tree, base, step_no, seq)` for `merges/base.rs::effective_base`.
pub(crate) type LiveLandedVersionRow = (String, String, String, String, i64, i64);

/// One landing of an earlier version: `(main_commit, step_no, tree,
/// reverted_by, reverted_step)`.
pub(crate) type EarlierLandingRow = (String, i64, String, Option<String>, Option<i64>);

mod native;
pub(crate) use native::*;
