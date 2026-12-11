//! Transitional format compatibility helpers for `aigit-agent`:
//! - Format 9 -> 10 migration: remove once format 9 state files are no longer
//!   supported (format 9 keys identify a landing, format 10 acknowledges the
//!   revert commit).
//! - Legacy 4-tuple `caught_up_steps` JSON fallback: remove together with
//!   `crates/aigit/src/workdir/compat.rs::legacy_caught_step_rows` once one
//!   stable release has shipped with `caught_up_step_list`.
use super::{
    snapshot::RevertedItem,
    state::{DirState, FORMAT},
};
use serde_json::Value;

pub(super) fn migrate(mut state: DirState) -> DirState {
    if state.format == 9 {
        state.format = FORMAT;
        state.inbox.legacy_landings = state.inbox.reverted_seen.take().unwrap_or_default();
        state.inbox.reverted_seen = Some(Default::default());
        state.inbox.notes.retain(|n| n.key != "catch-up-blocked");
        let active_session = state.session.ended.is_none();
        for n in &mut state.inbox.notes {
            if n.from == super::note::CORE && n.key.starts_with("reverted:") {
                state.inbox.legacy_landings.insert(n.key.clone());
                n.once = true;
                n.todo = active_session;
                n.keep = false;
                n.due.clear();
                n.set_due_tree(None);
            }
        }
    }
    state
}

pub(super) fn already_queued(state: &DirState, r: &RevertedItem) -> bool {
    !state.inbox.legacy_landings.is_empty()
        && state
            .inbox
            .legacy_landings
            .contains(&format!("reverted:{}", r.landing))
}

/// Fallback parser for legacy CLI `caught_up_steps` 4-tuple arrays (W28).
/// Deletion condition: remove once one stable release has shipped with
/// `caught_up_step_list` and all older `aigit` binaries are retired.
pub(super) fn legacy_caught_up_steps(value: &Value) -> Vec<[String; 4]> {
    serde_json::from_value(value.clone()).unwrap_or_default()
}
