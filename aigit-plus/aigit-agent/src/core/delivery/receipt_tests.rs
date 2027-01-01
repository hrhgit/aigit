use super::*;
use crate::contract::{HookEvent, Moment, TurnEnd, TurnOutcome};
use crate::core::delivery::hook::{say, say_visitor};
use crate::core::delivery::note::{CORE, MAIN, TELL};
use crate::core::delivery::premise::Wait;
use crate::core::delivery::{turn, wake};
use crate::core::peer::{PeerActivity, PeerMeta};
use serde_json::Value;

fn event() -> HookEvent {
    HookEvent {
        host: "demo".into(),
        moment: Moment::AfterTool,
        hook_name: "demo".into(),
        session: Some("s1".into()),
        subagent: None,
        cwd: None,
        tool: None,
        prompt: None,
        turn_end: None,
        raw: Value::Null,
    }
}

fn loud(ticket: Option<&Ticket>) -> Carry<'_> {
    Carry {
        replies: ReplyCapabilities {
            context: true,
            ..ReplyCapabilities::default()
        },
        ticket,
    }
}

fn peer(id: &str, dir: &str) -> Note {
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        &format!("peer:{id}"),
        false,
        vec!["f.txt".into()],
        "".into(),
    );
    w.keep = true;
    w.peer = Some(PeerMeta {
        change: id.into(),
        dir: Some(dir.into()),
        dir_gone: false,
        activity: PeerActivity::Active,
    });
    w
}

fn edit(s: &mut DirState, carry: Carry<'_>) -> Reply {
    say(s, carry, &event(), MAIN, &["f.txt".into()], Wait::default)
}

/// What [`Receipt::confirm`] does to the notes, without a state file.
fn confirm(s: &mut DirState, ticket: &Ticket) {
    for w in &mut s.inbox.notes {
        if let Some(p) = w.take_pending(&ticket.id) {
            w.apply_delivered_for(&p.told, p.whole, 1, p.recipient.as_deref());
        }
    }
}

fn lose(s: &mut DirState, ticket: &Ticket) {
    for w in &mut s.inbox.notes {
        w.take_pending(&ticket.id);
    }
}

fn touch(s: &mut DirState, ticket: &Ticket, reader: &str, file: &str) -> String {
    let mut ev = event();
    ev.session = Some(reader.into());
    let files: Vec<String> = [file.to_owned()]
        .into_iter()
        .filter(|f| !f.is_empty())
        .collect();
    match say(s, loud(Some(ticket)), &ev, reader, &files, Wait::default) {
        Reply::Context { text } => text,
        _ => String::new(),
    }
}

#[test]
fn merged_peer_notes_wait_for_the_write_receipt() {
    let mut s = DirState::fresh("/wt/me");
    s.put(peer("11111111aaaa", "/wt/a"), false);
    s.put(peer("22222222bbbb", "/wt/b"), false);
    let lost = Ticket::new();
    assert!(touch(&mut s, &lost, "", "f.txt").contains("a、b"));
    assert_eq!(lost.marked.borrow().len(), 2);
    assert!(s.inbox.notes.iter().all(|w| w.told.is_empty()));
    assert_eq!(touch(&mut s, &Ticket::new(), "", "f.txt"), "", "in flight");
    lose(&mut s, &lost);
    // The very next reply carries it, whatever that tool touched.
    let written = Ticket::new();
    assert!(touch(&mut s, &written, "", "").contains("a、b"));
    confirm(&mut s, &written);
    assert!(
        s.inbox
            .notes
            .iter()
            .all(|w| w.told == ["f.txt"] && w.due.is_empty())
    );
    assert_eq!(touch(&mut s, &Ticket::new(), "", "f.txt"), "");
}

fn plain(to: &[&str], paths: &[&str]) -> Note {
    Note::new(
        crate::core::delivery::note::RecipientSpec::ids(to.iter().copied()),
        TELL,
        "k",
        false,
        paths.iter().map(ToString::to_string).collect(),
        "看一下".into(),
    )
}

#[test]
fn readers_side_by_side_each_get_their_own_reply() {
    let mut s = DirState::fresh("/w");
    s.put(plain(&["one", "two"], &["f.txt"]), false);
    let (first, second) = (Ticket::new(), Ticket::new());
    assert!(touch(&mut s, &first, "one", "f.txt").contains("看一下"));
    assert!(touch(&mut s, &second, "two", "f.txt").contains("看一下"));
    assert_eq!(s.inbox.notes[0].pending.len(), 2);
    lose(&mut s, &first);
    confirm(&mut s, &second);
    assert!(!s.inbox.notes[0].finished());
    assert_eq!(touch(&mut s, &Ticket::new(), "two", ""), "");
    let again = Ticket::new();
    assert!(touch(&mut s, &again, "one", "").contains("看一下"));
    confirm(&mut s, &again);
    assert!(s.inbox.notes[0].finished() && s.inbox.notes[0].before_model.is_empty());
}

#[test]
fn a_plain_note_unsaid_at_the_end_comes_at_the_start_of_the_next_turn() {
    for once in [false, true] {
        let mut s = DirState::fresh("/w");
        let mut note = plain(&["s1"], &["f.txt", "g.txt"]);
        note.once = once;
        s.put(note, false);
        s.clear_due();
        turn::mark_due_next_turn(&mut s, |_| true);
        let mut ev = event();
        ev.moment = Moment::TurnStart;
        let ticket = Ticket::new();
        let got = say(&mut s, loud(Some(&ticket)), &ev, "s1", &[], Wait::default);
        assert!(
            matches!(&got, Reply::Context { text } if text.contains("g.txt")),
            "{got:?}"
        );
        confirm(&mut s, &ticket);
        assert!(s.inbox.notes[0].finished());
    }
}

#[test]
fn a_plain_note_handed_over_in_a_lost_reply_comes_at_the_next_turn() {
    let mut s = DirState::fresh("/w");
    s.put(plain(&["s1"], &["f.txt"]), false);
    let mut ev = event();
    ev.moment = Moment::TurnEnd;
    ev.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        reply: None,
        continued: false,
    });
    let lost = Ticket::new();
    let mut carry = loud(Some(&lost));
    carry.replies.continue_turn = true;
    let got = turn::hand_over(&mut s, carry, &ev, |_| true, Wait::default());
    assert!(matches!(got, Reply::Continue { .. }), "{got:?}");
    lose(&mut s, &lost);
    ev.moment = Moment::TurnStart;
    let ticket = Ticket::new();
    let again = say(&mut s, loud(Some(&ticket)), &ev, "s1", &[], Wait::default);
    assert!(
        matches!(&again, Reply::Context { text } if text.contains("看一下")),
        "{again:?}"
    );
}

#[test]
fn an_unsaid_note_on_no_file_survives_the_turn() {
    let mut s = DirState::fresh("/w");
    s.queue_unattached_note("s1", "写进主检出了".into());
    let lost = Ticket::new();
    assert!(touch(&mut s, &lost, "s1", "").contains("主检出"));
    lose(&mut s, &lost);
    s.clear_due();
    let ticket = Ticket::new();
    assert!(touch(&mut s, &ticket, "s1", "").contains("主检出"));
    confirm(&mut s, &ticket);
    s.tidy();
    assert!(s.inbox.notes.is_empty());
}

#[test]
fn adding_a_reader_does_not_repeat_it_to_the_others() {
    let mut note = plain(&["one"], &["f.txt"]);
    note.apply_delivered_for(&[], true, 1, Some("one"));
    assert!(note.finished());
    note.also_to(&crate::core::delivery::note::RecipientSpec::one("one"));
    assert!(note.finished());
    note.also_to(&crate::core::delivery::note::RecipientSpec::one("two"));
    assert!(!note.finished() && note.was_read_by("one") && !note.was_read_by("two"));
}

#[test]
fn a_hold_whose_process_is_gone_or_overdue_is_said_again() {
    let mut s = DirState::fresh("/w");
    s.put(
        Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            CORE,
            "k",
            true,
            vec!["f.txt".into()],
            "话".into(),
        ),
        false,
    );
    let ticket = Ticket::new();
    assert_ne!(edit(&mut s, loud(Some(&ticket))), Reply::Nothing);
    assert!(s.inbox.notes[0].in_flight(0, now()));
    s.inbox.notes[0].pending[0].pid = 0;
    assert!(
        !s.inbox.notes[0].in_flight(0, now()),
        "nobody left to confirm"
    );
    s.inbox.notes[0].pending[0].pid = std::process::id();
    s.inbox.notes[0].pending[0].until = now().saturating_sub(1);
    assert!(!s.inbox.notes[0].in_flight(0, now()), "overdue");
    assert_eq!(
        say(&mut s, loud(None), &event(), MAIN, &[], Wait::default),
        Reply::Nothing
    );
    let again = edit(&mut s, loud(None));
    assert!(matches!(&again, Reply::Context { text } if text.contains("话")));
    // Said in full: a finished core todo is tidied away.
    assert!(s.note(CORE, "k").is_none(), "{:?}", s.inbox.notes);
}

#[test]
fn a_changed_note_does_not_match_its_receipt() {
    let mut s = DirState::fresh("/w");
    s.put(
        Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            CORE,
            "k",
            true,
            vec![],
            "办这件".into(),
        ),
        false,
    );
    s.inbox.notes[0].due_next_turn = true;
    let ticket = Ticket::new();
    let mut ev = event();
    ev.moment = Moment::TurnStart;
    assert_ne!(
        say(&mut s, loud(Some(&ticket)), &ev, MAIN, &[], Wait::default),
        Reply::Nothing
    );
    let pending = s.inbox.notes[0].pending[0].clone();
    assert!(pending.whole && !s.inbox.notes[0].finished());
    s.inbox.notes[0].text = "办另一件".into();
    assert_ne!(pending.of, fingerprint(&s.inbox.notes[0]));
    assert!(!s.inbox.notes[0].in_flight(0, now()));
}

#[test]
fn native_peer_delivery_after_expired_receipt_clears_stale_pending() {
    let mut s = DirState::fresh("/wt/me");
    let mut w = peer("11111111aaaa", "/wt/a");
    w.paths = vec!["f.txt".into(), "g.txt".into()];
    s.put(w, false);
    let note = &mut s.inbox.notes[0];
    note.due = vec!["f.txt".into()];
    let fp = fingerprint(note);
    note.pending.push(Pending {
        slot: 0,
        id: "legacy".into(),
        pid: std::process::id(),
        until: now().saturating_add(IN_FLIGHT_SECS),
        session_gen: 0,
        of: fp,
        told: vec!["f.txt".into()],
        whole: false,
        recipient: None,
    });

    // Control: live legacy receipt blocks duplicate delivery until expired.
    assert!(s.inbox.notes[0].in_flight(0, now()));
    assert_eq!(edit(&mut s, loud(None)), Reply::Nothing);

    // Simulate expired receipt, then delivery of f.txt while g.txt remains untold.
    s.inbox.notes[0].pending[0].until = now().saturating_sub(1);
    let native = edit(&mut s, loud(None));
    assert!(matches!(&native, Reply::Context { text } if text.contains("f.txt")));
    let note = s.note(CORE, "peer:11111111aaaa").expect("peer note kept");
    assert_eq!(note.told, vec!["f.txt"]);
    assert!(note.due.is_empty());
    assert!(
        note.pending.is_empty(),
        "peer delivery must clear expired pending receipt: {note:?}"
    );
    // Remaining file g.txt still delivers normally.
    let next = say(
        &mut s,
        loud(None),
        &event(),
        MAIN,
        &["g.txt".into()],
        Wait::default,
    );
    assert!(matches!(&next, Reply::Context { text } if text.contains("g.txt")));
}

#[test]
fn premise_move_invalidates_inflight_receipt_and_same_premise_preserves_it() {
    let mut s = DirState::fresh("/w");
    s.repo.main = Some("m1".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "tests",
        true,
        vec![],
        "请修测试".into(),
    );
    w.since = now();
    w.due_next_turn = true;
    w.premise_mut().main = Some("m1".into());
    s.inbox.notes.push(w);

    let mut turn_start = event();
    turn_start.moment = Moment::TurnStart;
    let ticket = Ticket::new();
    assert_ne!(
        say(
            &mut s,
            loud(Some(&ticket)),
            &turn_start,
            MAIN,
            &[],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(s.inbox.notes[0].pending.len() == 1);

    // Control: re-confirming the SAME premise (moved == false) preserves the live in-flight receipt.
    assert_eq!(
        s.confirm(TELL, "tests", None, Some("m1".into())),
        Some(true)
    );
    assert!(s.inbox.notes[0].pending.len() == 1);
    assert!(s.inbox.notes[0].in_flight(0, now()));
    assert_eq!(
        say(&mut s, loud(None), &turn_start, MAIN, &[], Wait::default),
        Reply::Nothing
    );

    // Moving premise to m2 changes fingerprint, so the old receipt can never confirm:
    // in-flight state must clear immediately so the updated todo can be delivered.
    s.repo.main = Some("m2".into());
    assert_eq!(
        s.confirm(TELL, "tests", None, Some("m2".into())),
        Some(true)
    );
    assert!(
        s.inbox.notes[0].pending.is_empty(),
        "obsolete pending receipt must be cleared when premise moves"
    );
    assert!(!s.inbox.notes[0].in_flight(0, now()));
    let delivered = say(&mut s, loud(None), &turn_start, MAIN, &[], Wait::default);
    assert!(matches!(&delivered, Reply::Context { text } if text.contains("请修测试")));
}

#[test]
fn stale_session_gen_pending_does_not_block_current_session_delivery() {
    let mut s = DirState::fresh("/w");
    s.session.session_gen = 1;
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "k",
        true,
        vec![],
        "办这件".into(),
    );
    w.due_next_turn = true;
    s.inbox.notes.push(w);

    let mut turn_start = event();
    turn_start.moment = Moment::TurnStart;
    let ticket = Ticket::new();
    assert_ne!(
        say(
            &mut s,
            loud(Some(&ticket)),
            &turn_start,
            MAIN,
            &[],
            Wait::default
        ),
        Reply::Nothing
    );

    // Control: same session generation keeps the todo in flight across hook, turn, and wake.
    assert_eq!(
        say(&mut s, loud(None), &turn_start, MAIN, &[], Wait::default),
        Reply::Nothing
    );
    assert!(wake::pick_todos(&s, |_| true, Wait::default(), now()).is_none());

    // If session_gen advances, the old receipt can never confirm and must not block delivery.
    s.session.session_gen = 2;
    assert!(wake::pick_todos(&s, |_| true, Wait::default(), now()).is_some());

    let mut stop = event();
    stop.moment = Moment::TurnEnd;
    stop.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        reply: None,
        continued: false,
    });
    let mut s_turn = s.clone();
    let cont_caps = ReplyCapabilities {
        continue_turn: true,
        ..ReplyCapabilities::default()
    };
    assert!(matches!(
        turn::hand_over(&mut s_turn, cont_caps, &stop, |_| true, Wait::default()),
        Reply::Continue { reason } if reason.contains("办这件")
    ));

    let delivered = say(&mut s, loud(None), &turn_start, MAIN, &[], Wait::default);
    assert!(
        matches!(&delivered, Reply::Context { text } if text.contains("办这件")),
        "stale session_gen pending must not block current session: {delivered:?}"
    );
}

#[test]
fn premise_move_invalidates_wake_lease_while_same_premise_preserves_it() {
    let mut s = DirState::fresh("/w");
    s.repo.main = Some("m1".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "tests",
        true,
        vec![],
        "请修测试".into(),
    );
    w.since = now();
    w.premise_mut().main = Some("m1".into());
    s.inbox.notes.push(w);

    let at = now();
    let (idx, _) = wake::pick_todos(&s, |_| true, Wait::default(), at).expect("picked");
    wake::mark_waking(&mut s, &idx, at + 30);
    let picked = wake::snapshot_picked(&s, &idx);

    // Control: confirming the same premise (moved == false) keeps the live wake lease
    // so concurrent wake skips it and the lease still settles it.
    let mut same = s.clone();
    assert_eq!(
        same.confirm(TELL, "tests", None, Some("m1".into())),
        Some(true)
    );
    assert!(same.inbox.notes[0].is_waking(at));
    assert!(wake::pick_todos(&same, |_| true, Wait::default(), at).is_none());
    wake::finish_picked(&mut same, &picked, at);
    assert!(same.note(TELL, "tests").unwrap().finished());

    // Premise moved to m2: old wake lease cannot match new fingerprint, so it clears
    // immediately, stale wake settlement ignores it, and wake can pick it again.
    s.repo.main = Some("m2".into());
    assert_eq!(
        s.confirm(TELL, "tests", None, Some("m2".into())),
        Some(true)
    );
    assert!(s.inbox.notes[0].waking_until.is_none());
    wake::finish_picked(&mut s, &picked, at);
    wake::defer_picked(&mut s, &picked);
    let note = s.note(TELL, "tests").unwrap();
    assert!(!note.finished() && !note.wake_unconfirmed);
    assert!(wake::pick_todos(&s, |_| true, Wait::default(), at).is_some());
}

#[test]
fn say_visitor_respects_live_receipt_and_ignores_stale_session_gen() {
    let mut s = DirState::fresh("/w");
    s.session.session_gen = 1;
    s.put(
        Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            TELL,
            "k",
            true,
            vec!["f.txt".into()],
            "注意 f".into(),
        ),
        false,
    );
    let ticket = Ticket::new();
    assert_ne!(edit(&mut s, loud(Some(&ticket))), Reply::Nothing);

    let ctx = ReplyCapabilities {
        context: true,
        ..ReplyCapabilities::default()
    };
    // Control: live receipt in the current session_gen suppresses duplicate visitor delivery.
    assert_eq!(
        say_visitor(&mut s, MAIN, ctx, &["f.txt".into()], Wait::default),
        Reply::Nothing
    );

    // After session_gen moves on, the stale receipt cannot confirm and does not block visitor delivery.
    s.session.session_gen = 2;
    let got = say_visitor(&mut s, MAIN, ctx, &["f.txt".into()], Wait::default);
    assert!(
        matches!(&got, Reply::Context { text } if text.contains("注意 f")),
        "stale session_gen receipt must not block visitor delivery: {got:?}"
    );
}

#[test]
fn wake_and_file_delivery_keep_each_reader_across_confirmation() {
    use super::super::note::RecipientSpec;
    let mut state = DirState::fresh("/work");
    state.session.id = Some("s1".into());
    state.repo.main = Some("m1".into());
    let mut note = Note::new(
        RecipientSpec::ids(["s1", "s2"]),
        TELL,
        "multi",
        true,
        vec!["f.txt".into()],
        "fix f".into(),
    );
    note.premise_mut().main = Some("m1".into());
    note.before_model.insert("s1".into());
    state.put(note, false);
    let at = now();
    let (indices, _) = wake::pick_todos(&state, |_| true, Wait::default(), at).unwrap();
    wake::mark_waking(&mut state, &indices, at + 30);
    let picked = wake::snapshot_picked(&state, &indices);
    wake::finish_picked(&mut state, &picked, at);
    let note = state.note(TELL, "multi").unwrap();
    assert!(note.was_read_by("s1") && !note.was_read_by("s2"));
    assert!(!note.before_model.contains("s1"));

    state.repo.main = Some("m2".into());
    assert_eq!(
        state.confirm(TELL, "multi", None, Some("m2".into())),
        Some(true)
    );
    assert_eq!(
        say(
            &mut state,
            loud(None),
            &event(),
            "s1",
            &["f.txt".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(matches!(
        say(
            &mut state,
            loud(None),
            &event(),
            "s2",
            &["f.txt".into()],
            Wait::default
        ),
        Reply::Context { .. }
    ));
    assert_eq!(
        state.confirm(TELL, "multi", None, Some("m3".into())),
        Some(false)
    );
    let mut replacement = Note::new(
        RecipientSpec::ids(["s1", "s2"]),
        TELL,
        "multi",
        true,
        vec!["f.txt".into()],
        "different request".into(),
    );
    replacement.premise_mut().main = Some("m3".into());
    assert!(state.put(replacement, false));
    let replacement = state.note(TELL, "multi").unwrap();
    assert!(!replacement.was_read_by("s1") && !replacement.was_read_by("s2"));
}

#[test]
fn carrying_file_progress_does_not_carry_readers_to_replaced_text() {
    use super::super::note::RecipientSpec;
    let mut state = DirState::fresh("/work");
    let mut old = Note::new(
        RecipientSpec::ids(["s1", "s2"]),
        TELL,
        "multi",
        false,
        vec!["f.txt".into()],
        "old note".into(),
    );
    old.mark_read_by("s1", now());
    old.told.push("f.txt".into());
    state.put(old, false);

    let replacement = Note::new(
        RecipientSpec::ids(["s1", "s2"]),
        TELL,
        "multi",
        false,
        vec!["f.txt".into()],
        "new note".into(),
    );
    state.put(replacement, true);

    let note = state.note(TELL, "multi").unwrap();
    assert!(!note.was_read_by("s1"));
    assert_eq!(note.told, ["f.txt"]);
}
