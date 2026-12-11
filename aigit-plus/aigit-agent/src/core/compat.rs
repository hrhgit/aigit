//! Remove once format 9 state files are no longer supported. Their delivery
//! keys identify a landing, while format 10 acknowledges the revert commit.
use super::{
    snapshot::RevertedItem,
    state::{DirState, FORMAT},
};
pub(super) fn migrate(mut state: DirState) -> DirState {
    if state.format == 9 {
        state.format = FORMAT;
        state.inbox.legacy_landings = state.inbox.reverted_seen.take().unwrap_or_default();
        state.inbox.reverted_seen = Some(Default::default());
        state.inbox.notes.retain(|n| n.key != "catch-up-blocked");
        for n in &mut state.inbox.notes {
            if n.from == super::note::CORE && n.key.starts_with("reverted:") {
                state.inbox.legacy_landings.insert(n.key.clone());
                n.once = true;
                n.todo = true;
                n.keep = false;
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
