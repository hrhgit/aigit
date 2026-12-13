use super::*;
use crate::contract::{HookEvent, Moment, TurnEnd, TurnOutcome};
use crate::core::delivery::hook::{say, say_read};
use crate::core::delivery::note::{CORE, MAIN, PerFile, TELL};
use crate::core::delivery::premise::Wait;
use crate::core::delivery::turn;
use crate::core::peer::{PeerActivity, PeerMeta};
use serde_json::Value;

fn moment_event(moment: Moment) -> HookEvent {
    HookEvent {
        host: "demo".into(),
        moment,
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

fn release_ticket(s: &mut DirState, ticket: &Ticket) {
    for w in &mut s.inbox.notes {
        let _ = w.pending.take_if(|p| p.id == ticket.id);
    }
}

fn try_confirm_all(s: &mut DirState, ticket: &Ticket) -> bool {
    let session_gen = s.session.session_gen;
    let mut all = true;
    for (from, key) in ticket.marked.borrow().iter() {
        let Some(i) = s.find(from, key) else {
            all = false;
            continue;
        };
        let w = &mut s.inbox.notes[i];
        let Some(p) = w.pending.take_if(|p| p.id == ticket.id) else {
            all = false;
            continue;
        };
        if p.can_confirm(w, session_gen) {
            w.apply_delivered(&p.told, p.whole, 1);
        } else {
            all = false;
        }
    }
    s.tidy();
    all
}

fn two_file_caught_up() -> Note {
    let paths = vec!["f.txt".into(), "g.txt".into()];
    let mut w = Note::new(
        CORE,
        "caught-up",
        false,
        paths,
        "`f.txt`、`g.txt` 变了".into(),
    );
    w.owner = Some(MAIN.into());
    w.read_clears = true;
    w.per_file = Some(PerFile {
        template: "{files} 变了".into(),
        ..PerFile::default()
    });
    w
}

fn inflight_v1_state() -> (DirState, Ticket) {
    let mut s = DirState::fresh("/w");
    s.repo.version_tree = Some("t1".into());
    let mut v1 = Note::new(TELL, "k", false, vec!["f.txt".into()], "旧提示".into());
    v1.premise_mut().version = Some("v1".into());
    v1.premise_mut().version_tree = Some("t1".into());
    s.set_last_files(MAIN, vec!["f.txt".into()]);
    s.put(v1, false);
    let t1 = Ticket::new();
    let r = say(
        &mut s,
        loud(Some(&t1)),
        &moment_event(Moment::BeforeModel),
        MAIN,
        &[],
        Wait::default,
    );
    assert_ne!(r, Reply::Nothing);
    (s, t1)
}

#[test]
fn inflight_multifile_caught_up_keeps_second_file_on_confirm_and_release() {
    let mut base = DirState::fresh("/w");
    base.put(two_file_caught_up(), false);
    let after = moment_event(Moment::AfterTool);
    let t1 = Ticket::new();
    let r1 = say(
        &mut base,
        loud(Some(&t1)),
        &after,
        MAIN,
        &["f.txt".into()],
        Wait::default,
    );
    assert!(
        matches!(&r1, Reply::Context { text } if text.contains("f.txt") && !text.contains("g.txt"))
    );
    // In-flight edits never repeat the note, while recording g.txt into `due`.
    for file in ["f.txt", "g.txt"] {
        assert_eq!(
            say(
                &mut base,
                loud(Some(&Ticket::new())),
                &after,
                MAIN,
                &[file.into()],
                Wait::default,
            ),
            Reply::Nothing
        );
    }

    // Confirming f.txt settles only f.txt and leaves g.txt for the next BeforeModel.
    let mut ok = base.clone();
    assert!(try_confirm_all(&mut ok, &t1));
    let bm = say(
        &mut ok,
        loud(None),
        &moment_event(Moment::BeforeModel),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(
        matches!(&bm, Reply::Context { text } if text.contains("g.txt") && !text.contains("f.txt")),
        "{bm:?}"
    );
    assert!(ok.note(CORE, "caught-up").is_none());

    // Losing f.txt's receipt leaves both f.txt and g.txt due.
    let mut lost = base.clone();
    release_ticket(&mut lost, &t1);
    let bm = say(
        &mut lost,
        loud(None),
        &moment_event(Moment::BeforeModel),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(
        matches!(&bm, Reply::Context { text } if text.contains("f.txt") && text.contains("g.txt")),
        "{bm:?}"
    );
}

#[test]
fn inflight_caught_up_read_clears_other_file_without_breaking_pending_receipt() {
    let mut s = DirState::fresh("/w");
    s.put(two_file_caught_up(), false);
    let after = moment_event(Moment::AfterTool);
    let t1 = Ticket::new();
    assert_ne!(
        say(
            &mut s,
            loud(Some(&t1)),
            &after,
            MAIN,
            &["f.txt".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    // Full read of g.txt clears g.txt; reading pending f.txt keeps the note until t1 settles.
    assert_eq!(
        say_read(
            &mut s,
            loud(None),
            &after,
            MAIN,
            &[],
            &["f.txt".into(), "g.txt".into()],
            &[],
            false,
            Wait::default,
        ),
        Reply::Nothing
    );
    assert!(try_confirm_all(&mut s, &t1));
    assert!(s.note(CORE, "caught-up").is_none());
}

#[test]
fn inflight_multifile_peer_keeps_second_file_after_first_receipt_confirms() {
    let mut s = DirState::fresh("/wt/me");
    let mut w = Note::new(
        CORE,
        "peer:11111111aaaa",
        false,
        vec!["f.txt".into(), "g.txt".into()],
        String::new(),
    );
    w.keep = true;
    w.peer = Some(PeerMeta {
        change: "11111111aaaa".into(),
        dir: Some("/wt/a".into()),
        dir_gone: false,
        activity: PeerActivity::Active,
    });
    s.put(w, false);

    let after = moment_event(Moment::AfterTool);
    let t1 = Ticket::new();
    assert!(matches!(
        say(&mut s, loud(Some(&t1)), &after, MAIN, &["f.txt".into()], Wait::default),
        Reply::Context { text } if text.contains("f.txt") && !text.contains("g.txt")
    ));
    assert_eq!(
        say(
            &mut s,
            loud(Some(&Ticket::new())),
            &after,
            MAIN,
            &["g.txt".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(try_confirm_all(&mut s, &t1));
    let bm = say(
        &mut s,
        loud(None),
        &moment_event(Moment::BeforeModel),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(
        matches!(&bm, Reply::Context { text } if text.contains("g.txt") && !text.contains("f.txt")),
        "{bm:?}"
    );
}

#[test]
fn boundary_todo_external_receipt_retries_on_loss_and_clears_on_confirm() {
    let mut s = DirState::fresh("/w");
    s.put(
        Note::new(
            CORE,
            "land-failed:1",
            true,
            vec!["f.txt".into()],
            "检查失败".into(),
        ),
        false,
    );
    let t_start = Ticket::new();
    let r = say(
        &mut s,
        loud(Some(&t_start)),
        &moment_event(Moment::SessionStart),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(matches!(&r, Reply::Context { text } if text.contains("检查失败")));
    assert!(s.note(CORE, "land-failed:1").unwrap().due_next_turn);
    // In flight: TurnStart does not emit a second copy.
    assert_eq!(
        say(
            &mut s,
            loud(None),
            &moment_event(Moment::TurnStart),
            MAIN,
            &[],
            Wait::default
        ),
        Reply::Nothing
    );

    let mut confirmed = s.clone();
    assert!(try_confirm_all(&mut confirmed, &t_start));
    assert!(confirmed.note(CORE, "land-failed:1").is_none());

    release_ticket(&mut s, &t_start);
    let retry = say(
        &mut s,
        loud(None),
        &moment_event(Moment::TurnStart),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(
        matches!(&retry, Reply::Context { text } if text.contains("检查失败")),
        "{retry:?}"
    );

    // Commit boundary delivery with external receipt also retries on BeforeModel if lost.
    let mut commit_dir = DirState::fresh("/w");
    commit_dir.put(
        Note::new(
            CORE,
            "land-failed:2",
            true,
            vec!["f.txt".into()],
            "提交边界失败".into(),
        ),
        false,
    );
    let t_commit = Ticket::new();
    assert_ne!(
        say_read(
            &mut commit_dir,
            loud(Some(&t_commit)),
            &moment_event(Moment::AfterTool),
            MAIN,
            &[],
            &[],
            &[],
            true,
            Wait::default,
        ),
        Reply::Nothing
    );
    release_ticket(&mut commit_dir, &t_commit);
    let bm = say(
        &mut commit_dir,
        loud(None),
        &moment_event(Moment::BeforeModel),
        MAIN,
        &[],
        Wait::default,
    );
    assert!(
        matches!(&bm, Reply::Context { text } if text.contains("提交边界失败")),
        "{bm:?}"
    );
}

#[test]
fn inflight_reedit_updates_due_tree_and_replacement_scopes_due_and_premise() {
    let (mut s, t1) = inflight_v1_state();
    // Re-editing f.txt to t2 while in flight refreshes due_tree without breaking t1.
    s.repo.version_tree = Some("t2".into());
    assert_eq!(
        say(
            &mut s,
            loud(Some(&Ticket::new())),
            &moment_event(Moment::AfterTool),
            MAIN,
            &["f.txt".into()],
            Wait::default,
        ),
        Reply::Nothing
    );
    let mut ok = s.clone();
    assert!(
        try_confirm_all(&mut ok, &t1),
        "original receipt still confirms"
    );

    let mut lost = s.clone();
    release_ticket(&mut lost, &t1);
    assert_eq!(
        say(
            &mut lost,
            loud(None),
            &moment_event(Moment::BeforeModel),
            MAIN,
            &[],
            || Wait {
                confirm: 60,
                check: 600
            },
        ),
        Reply::Nothing,
        "stale v1 must wait after due_tree moved to t2"
    );

    // Replacing with an unrelated file must not spill f.txt's due onto h.txt.
    let mut unrelated = s.clone();
    unrelated.set_last_files(MAIN, vec!["g.txt".into()]);
    unrelated.put(
        Note::new(TELL, "k", false, vec!["h.txt".into()], "无关文件".into()),
        false,
    );
    assert!(!try_confirm_all(&mut unrelated, &t1));
    assert_eq!(
        say(
            &mut unrelated,
            loud(None),
            &moment_event(Moment::BeforeModel),
            MAIN,
            &[],
            Wait::default,
        ),
        Reply::Nothing
    );

    // Adding an untracked path h.txt drops old due_tree so stale v1 waits.
    let mut expanded = s.clone();
    expanded.inbox.notes[0].set_due_tree(Some("t1".into()));
    expanded.set_last_files(MAIN, vec!["g.txt".into()]);
    let mut stale = Note::new(
        TELL,
        "k",
        false,
        vec!["f.txt".into(), "h.txt".into()],
        "扩路径".into(),
    );
    stale.premise_mut().version = Some("v1".into());
    stale.premise_mut().version_tree = Some("t1".into());
    expanded.put(stale, false);
    assert_eq!(
        say(
            &mut expanded,
            loud(None),
            &moment_event(Moment::BeforeModel),
            MAIN,
            &[],
            || Wait {
                confirm: 60,
                check: 600
            },
        ),
        Reply::Nothing
    );
}

#[test]
fn withdrawn_or_downgraded_notes_never_resurrect_or_leak_due_next_turn() {
    let (mut cleared, t1) = inflight_v1_state();
    cleared.set_last_files(MAIN, vec!["g.txt".into()]);
    assert!(cleared.withdraw(TELL, "k"));
    cleared.put(
        Note::new(TELL, "k", false, vec!["f.txt".into()], "撤后重挂".into()),
        false,
    );
    assert!(!try_confirm_all(&mut cleared, &t1));
    assert_eq!(
        say(
            &mut cleared,
            loud(None),
            &moment_event(Moment::BeforeModel),
            MAIN,
            &[],
            Wait::default,
        ),
        Reply::Nothing
    );

    let mut todo_dir = DirState::fresh("/w");
    todo_dir.put(Note::new(TELL, "t", true, vec![], "旧待办".into()), false);
    let mut stop = moment_event(Moment::TurnEnd);
    stop.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        continued: false,
    });
    let tt = Ticket::new();
    let cont = Carry {
        replies: ReplyCapabilities {
            continue_turn: true,
            ..ReplyCapabilities::default()
        },
        ticket: Some(&tt),
    };
    assert_ne!(
        turn::hand_over(&mut todo_dir, cont, &stop, |_| true, Wait::default()),
        Reply::Nothing
    );

    // Replacing todo with new todo keeps due_next_turn; downgrading to plain note drops it.
    let mut replaced_todo = todo_dir.clone();
    replaced_todo.put(Note::new(TELL, "t", true, vec![], "新待办".into()), false);
    assert!(!try_confirm_all(&mut replaced_todo, &tt));
    assert!(matches!(
        say(&mut replaced_todo, loud(None), &moment_event(Moment::TurnStart), MAIN, &[], Wait::default),
        Reply::Context { text } if text.contains("新待办")
    ));

    let mut downgraded = todo_dir;
    downgraded.put(
        Note::new(TELL, "t", false, vec!["h.txt".into()], "改成附注".into()),
        false,
    );
    assert!(!try_confirm_all(&mut downgraded, &tt));
    assert_eq!(
        say(
            &mut downgraded,
            loud(None),
            &moment_event(Moment::TurnStart),
            MAIN,
            &[],
            Wait::default,
        ),
        Reply::Nothing
    );
}

// Use an existing file and a path beneath that file, which cannot exist.
// The fixture is read-only, including when multiple test binaries run together.
fn receipt_over_missing_path() -> (DirState, Ticket) {
    let mut s = DirState::fresh(env!("CARGO_MANIFEST_DIR"));
    let paths = vec!["Cargo.toml".into(), "Cargo.toml/missing".into()];
    s.put(
        Note::new(CORE, "change", false, paths, "files changed".into()),
        false,
    );
    let ticket = Ticket::new();
    s.mark_said(0, Some(&ticket), &["Cargo.toml".into()], false, now());
    (s, ticket)
}

#[test]
fn missing_path_is_not_pruned_while_write_receipt_is_in_flight() {
    let (mut s, ticket) = receipt_over_missing_path();
    s.prune_missing_note_paths();
    assert_eq!(s.inbox.notes[0].paths.len(), 2);
    assert!(try_confirm_all(&mut s, &ticket));
    assert_eq!(s.inbox.notes[0].told, ["Cargo.toml"]);
    s.prune_missing_note_paths();
    assert_eq!(s.inbox.notes[0].paths, ["Cargo.toml"]);
    assert!(s.inbox.notes[0].finished());
}

#[test]
fn invalid_receipt_does_not_preserve_missing_paths() {
    for reason in ["expired", "gone", "session", "replaced"] {
        let (mut s, ticket) = receipt_over_missing_path();
        let w = &mut s.inbox.notes[0];
        match reason {
            "expired" => w.pending.as_mut().unwrap().until = now(),
            "gone" => w.pending.as_mut().unwrap().pid = 0,
            "session" => s.session.session_gen += 1,
            _ => w.text.push('!'),
        }
        s.prune_missing_note_paths();
        let w = &s.inbox.notes[0];
        assert_eq!(w.paths, ["Cargo.toml"], "{reason}");
        assert!(w.pending.is_none(), "{reason}");
        assert_eq!(w.due, ["Cargo.toml"], "{reason}");
        assert!(!try_confirm_all(&mut s, &ticket), "{reason}");
    }
}

#[test]
fn wake_lease_holds_paths_without_claiming_a_write_receipt() {
    let (mut s, ticket) = receipt_over_missing_path();
    release_ticket(&mut s, &ticket);
    s.inbox.notes[0].waking_until = Some(now() + IN_FLIGHT_SECS);
    s.prune_missing_note_paths();
    let w = &s.inbox.notes[0];
    assert!(w.in_flight(s.session.session_gen, now()));
    assert!(!w.has_live_receipt(s.session.session_gen, now()));
    assert_eq!(w.paths.len(), 2);
    s.inbox.notes[0].waking_until = Some(now());
    s.prune_missing_note_paths();
    assert_eq!(s.inbox.notes[0].paths, ["Cargo.toml"]);
}
