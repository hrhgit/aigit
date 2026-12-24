use super::note::{CORE, MAIN, Note, RecipientSpec, TELL};
use super::premise::Wait;
use super::receipt::{Pending, fingerprint};
use super::{select, turn};
use crate::core::alarms;
use crate::core::snapshot::{LandingView, QueueEntry};
use crate::core::state::{DirState, IdleState};
use crate::core::turn::PUBLISH_FAILED;
use serde_json::json;

fn todo(from: &str, key: &str) -> Note {
    let mut note = Note::new(
        RecipientSpec::one(MAIN),
        from,
        key,
        true,
        vec![],
        key.into(),
    );
    note.since = 1;
    note
}

#[test]
fn a_live_receipt_holds_delivery_but_keeps_status_and_alarm_visible() {
    let mut state = DirState::fresh("/w");
    let mut note = todo(TELL, "review");
    note.pending = Some(Pending {
        pid: std::process::id(),
        until: 100,
        session_gen: state.session.session_gen,
        of: fingerprint(&note),
        ..Default::default()
    });
    assert!(!select::is_deliverable(&state, &note, 50));
    assert!(note.is_current_for_status(&state.repo, None, false));
    state.inbox.notes.push(note);
    let alarms = alarms::compute(&state, None, false, 50, || 1);
    assert!(alarms.iter().any(|alarm| alarm.kind == "waiting"));
    assert!(select::pick_handover(&state, |_| true, Wait::default(), 50, false).is_none());
}

#[test]
fn only_core_failures_expire_and_only_conflict_rejections_are_suppressed() {
    let mut state = DirState::fresh("/w");
    let view = LandingView::default();
    for key in ["land-failed:7", "land-env:7", PUBLISH_FAILED] {
        let core = todo(CORE, key);
        assert!(core.is_current_for_status(&state.repo, None, false));
        assert!(!core.is_current_for_status(&state.repo, Some(&view), true));
        assert!(todo(TELL, key).is_current_for_status(&state.repo, Some(&view), true));
    }
    let mut rejected = todo(CORE, "land-failed:7");
    rejected.conflict_rejection = true;
    state.repo.main_conflict = Some(Default::default());
    state.inbox.notes = vec![rejected, todo(CORE, "land-failed:8"), todo(TELL, "review")];
    let mine = |w: &Note| w.from == CORE;
    turn::mark_due_next_turn(&mut state, mine, false);
    let due = |s: &DirState| {
        s.inbox
            .notes
            .iter()
            .map(|w| w.due_next_turn)
            .collect::<Vec<_>>()
    };
    assert_eq!(due(&state), [false, true, false]);
    assert!(!state.inbox.notes[0].is_current_for_status(&state.repo, None, false));
    state.repo.main_conflict = None;
    turn::mark_due_next_turn(&mut state, mine, true);
    assert_eq!(due(&state), [false, true, false]);
    turn::mark_due_next_turn(&mut state, mine, false);
    assert_eq!(due(&state), [true, true, false]);
}

#[test]
fn reverted_todos_stay_visible_without_creating_a_waiting_alarm() {
    let mut state = DirState::fresh("/w");
    let note = todo(CORE, "reverted:1");
    assert!(note.is_current_for_status(&state.repo, None, false));
    state.inbox.notes.push(note);
    assert!(alarms::compute(&state, None, false, 50, || 1).is_empty());
}

#[test]
fn landing_kind_and_state_control_idle_and_unlanded_alarms() {
    let mut state = DirState::fresh("/w");
    state.session.idle = IdleState::Idle {
        since: 1,
        confirmed: true,
    };
    for (kind, stage, active) in [
        ("land", "queued", true),
        ("land", "waiting", true),
        ("land", "rejected", false),
        ("revert", "queued", false),
        ("rollback", "waiting", false),
    ] {
        let entry = QueueEntry::from_value(&json!({"entry":1,"state":stage,"kind":kind})).unwrap();
        let mut view = LandingView {
            last_entry: Some(entry),
            ..Default::default()
        };
        assert_eq!(state.is_idle_without_work(Some(&view), 50, || 1), !active);
        view.change = Some("change".into());
        view.version = Some("v1".into());
        let alarms = alarms::compute(&state, Some(&view), false, 50, || 1);
        assert_eq!(alarms.iter().any(|alarm| alarm.kind == "unlanded"), !active);
    }
}

#[test]
fn session_reset_discards_delivery_state_but_keeps_unfinished_todos() {
    let mut state = DirState::fresh("/w");
    let mut note = todo(TELL, "review");
    note.pending = Some(Pending::default());
    note.waking_until = Some(50);
    note.wake_unconfirmed = true;
    note.before_model.insert(MAIN.into());
    note.due.push("a.rs".into());
    note.set_due_tree(Some("old".into()));
    state.inbox.notes.push(note);
    for close in [false, true] {
        let mut s = state.clone();
        if close {
            s.close_session();
        } else {
            s.switch_session("new".into());
        }
        let kept = s.note(TELL, "review").unwrap();
        assert!(!kept.finished());
        assert!(kept.before_model.is_empty());
        assert!(kept.pending.is_none() && kept.waking_until.is_none() && !kept.wake_unconfirmed);
        assert!(kept.due.is_empty() && kept.due_tree().is_none());
    }
}

#[test]
fn turn_end_clears_current_triggers_without_settling_the_todo() {
    let mut state = DirState::fresh("/w");
    let mut note = todo(TELL, "review");
    note.before_model.insert(MAIN.into());
    note.due.push("a.rs".into());
    note.set_due_tree(Some("old".into()));
    note.due_next_turn = true;
    note.waking_until = Some(50);
    state.inbox.notes.push(note.clone());
    state.clear_due();
    let kept = state.note(TELL, "review").unwrap();
    assert!(kept.before_model.is_empty() && kept.due.is_empty() && kept.due_tree().is_none());
    assert!(!kept.finished() && kept.due_next_turn);
    assert_eq!(kept.waking_until, Some(50));

    note.finish(7);
    assert!(note.before_model.is_empty() && note.due.is_empty() && note.due_tree().is_none());
    assert!(note.finished() && !note.due_next_turn && note.waking_until.is_none());
}

#[test]
fn changed_head_only_matters_for_files_seen_by_the_same_agent() {
    let mut state = DirState::fresh("/w");
    state.note_seen("a", "h1", &["one".into()]);
    assert!(state.seen_at_other_head("a", "h2", ["two", "one"]));
    assert!(!state.seen_at_other_head("a", "h1", ["one"]));
    assert!(!state.seen_at_other_head("b", "h2", ["one"]));
    assert!(!state.seen_at_other_head("a", "h2", ["two"]));
}
