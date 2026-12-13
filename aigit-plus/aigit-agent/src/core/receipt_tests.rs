use super::*;
use crate::contract::{HookEvent, Moment};
use crate::core::deliver::say;
use crate::core::note::{CORE, MAIN};
use crate::core::peer::{PeerActivity, PeerMeta};
use crate::core::premise::Wait;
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

/// What `Receipt::confirm` does to each note it finds, in memory.
fn confirm_all(s: &mut DirState, ticket: &Ticket) {
    for w in &mut s.inbox.notes {
        if let Some(p) = w.pending.take_if(|p| p.id == ticket.id) {
            assert_eq!(p.of, fingerprint(w));
            w.confirm_said(p, 1);
        }
    }
    s.tidy();
}

#[test]
fn merged_peer_notes_wait_for_the_receipt_and_are_not_said_twice_in_flight() {
    let mut s = DirState::fresh("/wt/me");
    s.put(peer("11111111aaaa", "/wt/a"), false);
    s.put(peer("22222222bbbb", "/wt/b"), false);
    let ticket = Ticket::new();
    let got = edit(&mut s, loud(Some(&ticket)));
    assert!(matches!(&got, Reply::Context { text } if text.contains("a、b")));
    for w in &s.inbox.notes {
        assert!(!w.finished() && w.due == ["f.txt"], "{w:?}");
        assert_eq!(
            w.pending.as_ref().map(|p| p.told.clone()),
            Some(vec!["f.txt".to_string()])
        );
    }
    assert_eq!(ticket.marked.borrow().len(), 2);
    let other = Ticket::new();
    assert_eq!(edit(&mut s, loud(Some(&other))), Reply::Nothing);
    confirm_all(&mut s, &ticket);
    for w in &s.inbox.notes {
        assert!(
            w.told == ["f.txt"] && w.due.is_empty() && w.said.is_some(),
            "{w:?}"
        );
    }
    assert_eq!(edit(&mut s, loud(None)), Reply::Nothing);
}

#[test]
fn a_hold_whose_process_is_gone_or_overdue_is_said_again() {
    let mut s = DirState::fresh("/w");
    s.put(
        Note::new(CORE, "k", false, vec!["f.txt".into()], "话".into()),
        false,
    );
    let ticket = Ticket::new();
    assert_ne!(edit(&mut s, loud(Some(&ticket))), Reply::Nothing);
    assert!(s.inbox.notes[0].in_flight(now()));
    s.inbox.notes[0].pending.as_mut().unwrap().pid = 0;
    assert!(!s.inbox.notes[0].in_flight(now()), "nobody left to confirm");
    s.inbox.notes[0].pending.as_mut().unwrap().pid = std::process::id();
    s.inbox.notes[0].pending.as_mut().unwrap().until = now().saturating_sub(1);
    assert!(!s.inbox.notes[0].in_flight(now()), "overdue");
    // Said again from `due`, now directly.
    let again = say(&mut s, loud(None), &event(), MAIN, &[], Wait::default);
    assert!(matches!(&again, Reply::Context { text } if text.contains("话")));
    // Said in full: a finished core note is tidied away.
    assert!(s.note(CORE, "k").is_none(), "{:?}", s.inbox.notes);
}

#[test]
fn a_changed_note_does_not_match_its_receipt() {
    let mut s = DirState::fresh("/w");
    s.put(Note::new(CORE, "k", true, vec![], "办这件".into()), false);
    s.inbox.notes[0].due_next_turn = true;
    let ticket = Ticket::new();
    let mut ev = event();
    ev.moment = Moment::TurnStart;
    assert_ne!(
        say(&mut s, loud(Some(&ticket)), &ev, MAIN, &[], Wait::default),
        Reply::Nothing
    );
    let pending = s.inbox.notes[0].pending.clone().unwrap();
    assert!(pending.whole && !s.inbox.notes[0].finished());
    s.inbox.notes[0].text = "办另一件".into();
    assert_ne!(pending.of, fingerprint(&s.inbox.notes[0]));
}
