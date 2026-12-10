//! Pure in-memory reverted-landing gate and todo reconciliation (`docs/plan-revert.md` §4–§5).
//!
//! `aigit-agent` never runs git or mirrors reverted records: it reads CLI's
//! structured `reverted` list (`LandingView.reverted` / `Snapshot.reverted`, Req 2 & 6),
//! enforces the single auto-land gate (`has_unchanged`), and reconciles
//! `reverted:<landing>` todos owned by `MAIN` with non-contradictory priority (Req 7).

use super::note::{CORE, MAIN, Note, path_matches};
use super::outcome::SettleAt;
use super::snapshot::{LandingView, RevertedContent, RevertedItem};
use super::state::DirState;
use super::texts;
use std::collections::BTreeSet;

const REVERTED_PREFIX: &str = "reverted:";

pub fn reverted_key(landing: &str) -> String {
    format!("{REVERTED_PREFIX}{landing}")
}

pub fn is_reverted_key(key: &str) -> bool {
    key.starts_with(REVERTED_PREFIX)
}

pub fn landing_from_key(key: &str) -> Option<&str> {
    key.strip_prefix(REVERTED_PREFIX)
}

/// Single auto-land gate predicate (Req 6): true iff at least one reverted
/// landing has been crossed by this directory and its reverted content is still
/// unchanged on disk.
pub fn has_unchanged(items: &[RevertedItem]) -> bool {
    items
        .iter()
        .any(|r| r.crossed && r.content == RevertedContent::Unchanged)
}

/// Files currently carrying active crossed reverted content (used by
/// `caught_up` so own reverted content never triggers a false `caught-up` note
/// or `BeforeTool` `Deny`, Req 7 / F24).
pub fn active_files(items: &[RevertedItem]) -> BTreeSet<String> {
    items
        .iter()
        .filter(|r| r.crossed && r.content != RevertedContent::Removed)
        .flat_map(|r| r.files.iter().cloned())
        .collect()
}

/// Clear all `reverted:*` notes (when the directory matches main).
pub fn clear_all(state: &mut DirState) {
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_reverted_key(&w.key)));
}

/// Whether a `reverted:*` note is stale against live CLI `view` (used by
/// `status` and `alarms` so withdrawn/abandoned/removed reverts vanish cleanly).
pub fn is_stale_reverted_note(note: &Note, view: Option<&LandingView>) -> bool {
    if note.from != CORE || !is_reverted_key(&note.key) {
        return false;
    }
    let Some(v) = view else {
        return false;
    };
    let Some(landing) = landing_from_key(&note.key) else {
        return false;
    };
    !v.reverted
        .iter()
        .any(|r| r.landing == landing && r.crossed && r.content != RevertedContent::Removed)
}

/// Reconcile `reverted:<landing>` todos purely from CLI `view.reverted` (zero
/// git or aigit calls).
///
/// Priority (Req 7):
/// - Active `main-conflict` suppresses unfinished `reverted:*` todos until the
///   main conflict clears (F27).
/// - Every `reverted:*` note is owned by `MAIN` (`""`) so shared-dir `Helper`
///   subagents never steal or block main's delivery (F04, F22).
/// - At `SettleAt::Boundary`, any crossed unchanged revert without a note gets
///   a kept `todo` hung on its reverted files.
pub fn reconcile(state: &mut DirState, view: &LandingView, at: SettleAt) {
    let active: BTreeSet<String> = view
        .reverted
        .iter()
        .filter(|r| r.crossed && r.content != RevertedContent::Removed)
        .map(|r| reverted_key(&r.landing))
        .collect();
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_reverted_key(&w.key) && !active.contains(&w.key)));

    if state.repo.main_conflict.is_some() {
        // Solve main conflict first; re-hang once main conflict clears (F27).
        state
            .inbox
            .notes
            .retain(|w| !(w.from == CORE && is_reverted_key(&w.key) && !w.finished()));
        return;
    }

    if at != SettleAt::Boundary {
        return;
    }
    for rev in &view.reverted {
        if rev.crossed && rev.content == RevertedContent::Unchanged {
            hang_note_if_missing(state, rev);
        }
    }
}

/// Mid-turn touch delivery (F19 / AGENTS.md): if the agent explicitly touched
/// files belonging to a crossed reverted landing (and no main conflict is
/// active), hang `reverted:<landing>` so it is delivered right on that tool
/// call without interrupting unrelated mid-turn work.
pub fn hang_for_touched(state: &mut DirState, items: &[RevertedItem], touched: &[String]) {
    if touched.is_empty() || state.repo.main_conflict.is_some() {
        return;
    }
    for rev in items {
        if !rev.crossed || rev.content == RevertedContent::Removed {
            continue;
        }
        if rev
            .files
            .iter()
            .any(|rf| touched.iter().any(|tf| path_matches(tf, rf)))
        {
            hang_note_if_missing(state, rev);
        }
    }
}

fn hang_note_if_missing(state: &mut DirState, rev: &RevertedItem) {
    let key = reverted_key(&rev.landing);
    if state.note(CORE, &key).is_some() {
        return;
    }
    let text = texts::reverted_landing(&rev.title, &rev.reason, &rev.files);
    let mut note = Note::new(CORE, &key, true, rev.files.clone(), text);
    note.keep = true;
    note.owner = Some(MAIN.to_string());
    state.put(note, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::state::MainConflict;

    fn item(
        landing: &str,
        crossed: bool,
        content: RevertedContent,
        files: &[&str],
    ) -> RevertedItem {
        RevertedItem {
            landing: landing.into(),
            revert_commit: "r1".into(),
            change: "c1".into(),
            version: "v1".into(),
            title: "t1".into(),
            reason: "check fail".into(),
            files: files.iter().map(|s| s.to_string()).collect(),
            crossed,
            content,
        }
    }

    #[test]
    fn has_unchanged_requires_both_crossed_and_unchanged() {
        assert!(!has_unchanged(&[item(
            "l1",
            false,
            RevertedContent::Unchanged,
            &["f.txt"]
        )]));
        assert!(!has_unchanged(&[item(
            "l1",
            true,
            RevertedContent::Modified,
            &["f.txt"]
        )]));
        assert!(!has_unchanged(&[item(
            "l1",
            true,
            RevertedContent::Removed,
            &["f.txt"]
        )]));
        assert!(has_unchanged(&[item(
            "l1",
            true,
            RevertedContent::Unchanged,
            &["f.txt"]
        )]));
    }

    #[test]
    fn reconcile_suppresses_during_main_conflict_and_owns_by_main() {
        let mut st = DirState::fresh("/w");
        let view = LandingView {
            reverted: vec![item("l1", true, RevertedContent::Unchanged, &["f.txt"])],
            ..LandingView::default()
        };
        st.repo.main_conflict = Some(MainConflict {
            paths: vec!["f.txt".into()],
            count: 1,
            since: 1,
        });
        reconcile(&mut st, &view, SettleAt::Boundary);
        assert!(st.note(CORE, "reverted:l1").is_none());

        st.repo.main_conflict = None;
        reconcile(&mut st, &view, SettleAt::Boundary);
        let note = st
            .note(CORE, "reverted:l1")
            .expect("hung once conflict cleared");
        assert_eq!(note.owner.as_deref(), Some(MAIN));
        assert!(note.todo && note.keep);
    }

    #[test]
    fn reconcile_withdraws_when_removed_or_gone_from_view() {
        let mut st = DirState::fresh("/w");
        let v_on = LandingView {
            reverted: vec![item("l1", true, RevertedContent::Unchanged, &["f.txt"])],
            ..LandingView::default()
        };
        reconcile(&mut st, &v_on, SettleAt::Boundary);
        assert!(st.note(CORE, "reverted:l1").is_some());

        let v_rem = LandingView {
            reverted: vec![item("l1", true, RevertedContent::Removed, &["f.txt"])],
            ..LandingView::default()
        };
        reconcile(&mut st, &v_rem, SettleAt::MidTurn);
        assert!(st.note(CORE, "reverted:l1").is_none());
    }
}
