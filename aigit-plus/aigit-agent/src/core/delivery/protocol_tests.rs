use super::hook::{say, say_read, say_visitor};
use super::note::{MAIN, Note, PerFile, TELL};
use super::premise::Wait;
use super::receipt::Carry;
use crate::contract::{HookEvent, Moment, Reply, ReplyCapabilities};
use crate::core::state::DirState;
use serde_json::Value;

fn event() -> HookEvent {
    HookEvent {
        host: "protocol-test".into(),
        moment: Moment::AfterTool,
        hook_name: "AfterTool".into(),
        session: Some("session-1".into()),
        subagent: None,
        cwd: None,
        tool: None,
        turn_end: None,
        raw: Value::Null,
    }
}

fn carry() -> Carry<'static> {
    Carry {
        replies: ReplyCapabilities {
            context: true,
            ..ReplyCapabilities::default()
        },
        ticket: None,
    }
}

fn capabilities() -> ReplyCapabilities {
    ReplyCapabilities {
        context: true,
        ..ReplyCapabilities::default()
    }
}

fn message(reply: Reply) -> String {
    match reply {
        Reply::Context { text } => text,
        other => panic!("expected a notice, got {other:?}"),
    }
}

#[test]
fn reading_an_attached_file_does_not_deliver_an_ordinary_note() {
    let mut state = DirState::fresh("/w");
    state.put(
        Note::new(
            TELL,
            "read-note",
            false,
            vec!["src/a.rs".into()],
            "先看这条提醒".into(),
        ),
        false,
    );

    let reply = say_read(
        &mut state,
        carry(),
        &event(),
        MAIN,
        &[],
        &["src/a.rs".into()],
        &[],
        false,
        Wait::default,
    );
    assert_eq!(reply, Reply::Nothing);
    assert!(!state.note(TELL, "read-note").unwrap().finished());
    assert!(
        message(say(
            &mut state,
            carry(),
            &event(),
            MAIN,
            &["src/a.rs".into()],
            Wait::default,
        ))
        .contains("先看这条提醒")
    );
    assert!(state.note(TELL, "read-note").unwrap().finished());
    assert_eq!(
        say_read(
            &mut state,
            carry(),
            &event(),
            MAIN,
            &[],
            &["src/a.rs".into()],
            &[],
            false,
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn attached_note_settles_each_file_when_that_file_changes() {
    let mut state = DirState::fresh("/w");
    let mut note = Note::new(
        TELL,
        "batch-note",
        false,
        vec!["src/a.rs".into(), "src/b.rs".into()],
        "".into(),
    );
    note.per_file = Some(PerFile {
        template: "变更文件：{files}".into(),
        ..PerFile::default()
    });
    state.put(note, false);

    let reply = message(say(
        &mut state,
        carry(),
        &event(),
        MAIN,
        &["src/a.rs".into()],
        Wait::default,
    ));
    assert!(reply.contains("src/a.rs"), "{reply}");
    assert!(!reply.contains("src/b.rs"), "{reply}");
    assert!(!state.note(TELL, "batch-note").unwrap().finished());
    let next = message(say(
        &mut state,
        carry(),
        &event(),
        MAIN,
        &["src/b.rs".into()],
        Wait::default,
    ));
    assert!(next.contains("src/b.rs"), "{next}");
    assert!(state.note(TELL, "batch-note").unwrap().finished());
}

#[test]
fn explicit_note_waits_for_a_change_by_its_address() {
    let mut state = DirState::fresh("/w");
    let mut note = Note::new(
        TELL,
        "addressed-note",
        false,
        vec!["src/a.rs".into(), "src/b.rs".into()],
        "只发给目标地址".into(),
    );
    note.per_file = Some(PerFile {
        template: "{files} 只发给目标地址".into(),
        ..PerFile::default()
    });
    note.to_ids(["target-agent"]);
    state.put(note, false);

    assert_eq!(
        say_read(
            &mut state,
            carry(),
            &event(),
            "other-agent",
            &[],
            &["src/a.rs".into()],
            &[],
            false,
            Wait::default
        ),
        Reply::Nothing
    );
    assert_eq!(
        say_read(
            &mut state,
            carry(),
            &event(),
            "target-agent",
            &[],
            &["src/a.rs".into()],
            &[],
            false,
            Wait::default,
        ),
        Reply::Nothing
    );
    let reply = message(say(
        &mut state,
        carry(),
        &event(),
        "target-agent",
        &["src/a.rs".into()],
        Wait::default,
    ));
    assert!(reply.contains("只发给目标地址"));
    assert!(reply.contains("src/a.rs"));
    assert!(!reply.contains("src/b.rs"));
    assert!(
        state
            .note(TELL, "addressed-note")
            .unwrap()
            .was_read_by("target-agent")
    );
    assert_eq!(
        say(
            &mut state,
            carry(),
            &event(),
            "target-agent",
            &["src/b.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn visitor_delivery_uses_the_address_without_consuming_the_note() {
    let mut state = DirState::fresh("/w");
    let mut note = Note::new(
        TELL,
        "visitor-note",
        false,
        vec!["src/a.rs".into()],
        "跨目录提醒".into(),
    );
    note.to_ids(["target-agent"]);
    state.put(note, false);

    assert_eq!(
        say_visitor(
            &mut state,
            "other-agent",
            capabilities(),
            &["src/a.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(
        message(say_visitor(
            &mut state,
            "target-agent",
            capabilities(),
            &["src/a.rs".into()],
            Wait::default
        ))
        .contains("跨目录提醒")
    );
    let note = state.note(TELL, "visitor-note").unwrap();
    assert!(!note.was_read_by("target-agent"));
    assert!(note.told.is_empty());
    assert!(!note.finished());
    assert!(
        message(say_visitor(
            &mut state,
            "target-agent",
            capabilities(),
            &["src/a.rs".into()],
            Wait::default
        ))
        .contains("跨目录提醒")
    );
}

#[test]
fn reading_clears_only_notes_marked_for_silent_read_clearing() {
    let mut state = DirState::fresh("/w");
    let mut note = Note::new(
        TELL,
        "caught-up-test",
        false,
        vec!["src/a.rs".into(), "src/b.rs".into()],
        "主干更新".into(),
    );
    note.read_clears = true;
    note.to_ids([MAIN]);
    state.put(note, false);

    assert_eq!(
        say_read(
            &mut state,
            carry(),
            &event(),
            MAIN,
            &[],
            &["src/a.rs".into()],
            &[],
            false,
            Wait::default,
        ),
        Reply::Nothing
    );
    let note = state.note(TELL, "caught-up-test").unwrap();
    assert!(note.told.contains(&"src/a.rs".into()));
    assert!(!note.told.contains(&"src/b.rs".into()));
    assert!(!note.finished());

    assert_eq!(
        say_read(
            &mut state,
            carry(),
            &event(),
            MAIN,
            &[],
            &["src/b.rs".into()],
            &[],
            false,
            Wait::default,
        ),
        Reply::Nothing
    );
    assert!(state.note(TELL, "caught-up-test").unwrap().finished());
}
