use super::hook::{say, say_read, say_visitor};
use super::note::{CORE, MAIN, Note, PerFile, TELL};
use super::premise::{Wait, stale_suffix};
use super::refresh::is_publish_settled;
use super::select;
use super::wake;
use crate::contract::{HookEvent, Moment, Reply, ReplyCapabilities};
use crate::core::run::now;
use crate::core::snapshot::Snapshot;
use crate::core::state::DirState;
use crate::core::texts;
use serde_json::json;

fn caps(can_carry: bool) -> ReplyCapabilities {
    ReplyCapabilities {
        context: can_carry,
        ..ReplyCapabilities::default()
    }
}

fn event() -> HookEvent {
    HookEvent {
        host: "stub".into(),
        moment: Moment::AfterTool,
        hook_name: "PostToolUse".into(),
        session: Some("s1".into()),
        subagent: None,
        cwd: None,
        tool: None,
        prompt: None,
        turn_end: None,
        raw: json!({}),
    }
}

fn text(reply: Reply) -> String {
    match reply {
        Reply::Context { text } => text,
        Reply::Nothing => String::new(),
        Reply::Rewrite { .. } => panic!("unexpected command rewrite"),
        Reply::Deny { reason } | Reply::Continue { reason } => reason,
    }
}

#[test]
fn first_touch_delivers_all_files_in_a_per_file_note() {
    let mut s = DirState::fresh("/w");
    let paths = vec!["a.rs".into(), "b.rs".into(), "c.rs".into()];
    let template = "{files} 变了";
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "k",
        false,
        paths.clone(),
        texts::fill_at(template, &paths, &Default::default()),
    );
    w.per_file = Some(PerFile {
        template: template.into(),
        spots: Default::default(),
        hunks: Default::default(),
        ..Default::default()
    });
    s.put(w, false);

    // First call cannot carry: queues a.rs as due.
    let silent = caps(false);
    assert_eq!(
        say(
            &mut s,
            silent,
            &event(),
            MAIN,
            &["a.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );

    // Next call can carry and touches c.rs: the complete attached group is delivered.
    let loud = caps(true);
    let got = text(say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["c.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 附注）`a.rs`、`b.rs`、`c.rs` 变了");

    // One access marks the whole note as read for this accessor.
    let got = say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["b.rs".into()],
        Wait::default,
    );
    assert_eq!(got, Reply::Nothing);
    assert!(s.note(CORE, "k").is_none());
}

#[test]
fn multi_recipient_note_is_read_once_by_each_address() {
    let mut s = DirState::fresh("/w");
    let mut note = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "multi",
        false,
        vec!["src/lib.rs".into()],
        "请看这处".into(),
    );
    note.to_ids(["ended-agent", "worker-2"]);
    s.put(note, false);

    let first = say(
        &mut s,
        caps(true),
        &event(),
        "ended-agent",
        &["src/lib.rs".into()],
        Wait::default,
    );
    assert!(matches!(first, Reply::Context { ref text } if text.contains("请看这处")));
    assert!(!s.note(TELL, "multi").unwrap().finished());

    let second = say(
        &mut s,
        caps(true),
        &event(),
        "worker-2",
        &["src/lib.rs".into()],
        Wait::default,
    );
    assert!(matches!(second, Reply::Context { ref text } if text.contains("请看这处")));
    assert!(s.note(TELL, "multi").unwrap().finished());
}

#[test]
fn same_key_and_text_with_new_recipient_delivers_to_new_address() {
    let mut s = DirState::fresh("/w");
    let mut first = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "k",
        false,
        vec!["a.rs".into()],
        "同一段话".into(),
    );
    first.to_ids(["old-agent"]);
    s.put(first, false);

    assert!(matches!(
        say(&mut s, caps(true), &event(), "old-agent", &["a.rs".into()], Wait::default),
        Reply::Context { ref text } if text.contains("同一段话")
    ));
    assert!(s.note(TELL, "k").unwrap().finished());

    let mut second = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "k",
        false,
        vec!["a.rs".into()],
        "同一段话".into(),
    );
    second.to_ids(["new-agent"]);
    assert!(s.put(second, false));
    assert_eq!(
        say(
            &mut s,
            caps(true),
            &event(),
            "old-agent",
            &["a.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(matches!(
        say(&mut s, caps(true), &event(), "new-agent", &["a.rs".into()], Wait::default),
        Reply::Context { ref text } if text.contains("同一段话")
    ));
    assert!(s.note(TELL, "k").unwrap().finished());
}

#[test]
fn deferred_explicit_note_is_delivered_only_to_its_recipient() {
    let mut s = DirState::fresh("/w");
    let mut note = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "deferred",
        false,
        vec!["a.rs".into(), "b.rs".into()],
        "延后通知".into(),
    );
    note.per_file = Some(PerFile {
        template: "{files} 延后通知".into(),
        ..PerFile::default()
    });
    note.to_ids(["target"]);
    s.put(note, false);

    // Partial read when host cannot carry context queues `due`.
    assert_eq!(
        say_read(
            &mut s,
            caps(false),
            &event(),
            "target",
            &[],
            &[],
            &[("a.rs".into(), 1, 5)],
            false,
            Wait::default,
        ),
        Reply::Nothing
    );
    // Unaddressed actor cannot consume the deferred note.
    assert_eq!(
        say(&mut s, caps(true), &event(), "other", &[], Wait::default),
        Reply::Nothing
    );
    // Target receives the full file group once.
    let got = text(say(
        &mut s,
        caps(true),
        &event(),
        "target",
        &["b.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 转交）`a.rs`、`b.rs` 延后通知");
    assert!(s.note(TELL, "deferred").unwrap().finished());
}

#[test]
fn core_main_reminder_matches_named_session_but_not_independent_subagent() {
    let mut s = DirState::fresh("/w");
    let mut core_note = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "internal",
        false,
        vec!["a.rs".into()],
        "内部提醒".into(),
    );
    core_note.to_ids([MAIN]);
    s.put(core_note, false);

    let mut tell_empty = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "empty",
        false,
        vec!["a.rs".into()],
        "空地址".into(),
    );
    tell_empty.to_ids([MAIN]);
    s.put(tell_empty, false);

    let mut sub_event = event();
    sub_event.session = Some("root".into());
    sub_event.subagent = Some(crate::contract::Subagent {
        id: Some("worker".into()),
        kind: None,
        parent: None,
        parent_is_root: false,
        moment: None,
    });
    assert_eq!(
        say(
            &mut s,
            caps(true),
            &sub_event,
            "worker",
            &["a.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );

    let mut root_event = event();
    root_event.session = Some("root".into());
    let got = text(say(
        &mut s,
        caps(true),
        &root_event,
        "root",
        &["a.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 附注）内部提醒");
    assert!(s.note(CORE, "internal").is_none());
    assert!(!s.note(TELL, "empty").unwrap().finished());
}

#[test]
fn note_with_read_clears_is_cleared_silently_on_read_and_warns_only_on_edit() {
    let mut s = DirState::fresh("/w");
    let paths = vec!["a.rs".into(), "b.rs".into()];
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "caught-up",
        false,
        paths.clone(),
        texts::caught_up(&paths, &Default::default()),
    );
    w.read_clears = true;
    w.per_file = Some(PerFile {
        template: texts::CAUGHT_UP_TEMPLATE.into(),
        spots: Default::default(),
        hunks: Default::default(),
        ..Default::default()
    });
    s.put(w, false);
    let other = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "o",
        false,
        vec!["a.rs".into()],
        "别的".into(),
    );
    s.put(other, false);

    let loud = caps(true);
    let read_a = ["a.rs".to_string()];
    // Reading a.rs silently clears a.rs from caught-up while delivering the ordinary note.
    let got = text(say_read(
        &mut s,
        loud,
        &event(),
        MAIN,
        &[],
        &read_a,
        &[],
        false,
        Wait::default,
    ));
    assert_eq!(got, "（aigit 附注）别的");
    // Editing a.rs afterwards says neither caught-up nor the already-read ordinary note.
    assert_eq!(
        say(&mut s, loud, &event(), MAIN, &read_a, Wait::default),
        Reply::Nothing
    );
    // Editing b.rs (never re-read) warns with CAUGHT_UP_TEMPLATE and finishes the note.
    let got = text(say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["b.rs".into()],
        Wait::default,
    ));
    assert!(
        got.contains("`b.rs` 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。"),
        "{got}"
    );
    assert!(s.note(CORE, "caught-up").is_none());
}

#[test]
fn directory_prefix_note_matches_files_under_directory_not_siblings() {
    let mut s = DirState::fresh("/w");
    let w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "tests",
        false,
        vec!["a".into()],
        "aigit-test：a 目录下有回归".into(),
    );
    s.put(w, false);

    let loud = caps(true);
    // Sibling prefix `ab/x.rs` must NOT match `a`.
    assert_eq!(
        say(
            &mut s,
            loud,
            &event(),
            MAIN,
            &["ab/x.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    // File inside `a/` matches and marks `"a"` told.
    let got = text(say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["a/sub/x.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 转交）aigit-test：a 目录下有回归");
    // Told once: another file under `a/` does not repeat it.
    assert_eq!(
        say(
            &mut s,
            loud,
            &event(),
            MAIN,
            &["a/other.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn maybe_stale_distinguishes_files_main_and_both_premises() {
    let mut s = DirState::fresh("/w");
    s.repo.version_tree = Some("t1".into());
    s.repo.main = Some("m1".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "k",
        true,
        vec![],
        "请修".into(),
    );
    {
        let p = w.premise_mut();
        p.version = Some("v1".into());
        p.version_tree = Some("t1".into());
        p.main = Some("m1".into());
    }
    s.inbox.notes.push(w);

    // Only main moved on: must say main moved, not files.
    s.repo.main = Some("m2".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE_MAIN);

    // Both files and main moved on: must mention both.
    s.repo.version_tree = Some("t2".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE_BOTH);

    // Only files moved on: must say files moved.
    s.repo.main = Some("m1".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE);
}

#[test]
fn once_plain_note_finishes_all_paths_on_first_delivery() {
    let mut s = DirState::fresh("/w");
    let loud = caps(true);
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        CORE,
        "check-failed",
        false,
        vec!["a.rs".into(), "b.rs".into()],
        texts::CHECK_FAILED_NO_AUTO_LAND.into(),
    );
    w.keep = true;
    w.once = true;
    s.inbox.notes.push(w);

    // Unrelated edit stays silent and leaves the note unfinished.
    assert_eq!(
        say(
            &mut s,
            loud,
            &event(),
            MAIN,
            &["c.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(!s.note(CORE, "check-failed").unwrap().finished());

    // First matching edit delivers once and finishes the entire note.
    let got = text(say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["a.rs".into()],
        Wait::default,
    ));
    assert!(got.contains(texts::CHECK_FAILED_NO_AUTO_LAND), "{got}");
    assert!(s.note(CORE, "check-failed").unwrap().finished());

    // Editing the other file does not repeat it.
    assert_eq!(
        say(
            &mut s,
            loud,
            &event(),
            MAIN,
            &["b.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn truncated_handover_only_finishes_notices_in_the_message() {
    use crate::core::{reverted, snapshot::RevertedItem};
    let mut state = DirState::fresh("work");
    state.session.id = Some("s1".into());
    state.session.host = Some("claude".into());
    reverted::notify(&mut state, &[], 0);
    let items = (0..20)
        .map(|i| RevertedItem {
            landing: format!("{i:040x}"),
            revert_commit: format!("r{i}"),
            author: Some("claude/s1".into()),
            title: format!("change {i}"),
            reason: "长".repeat(900),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    reverted::notify(&mut state, &items, items.len());
    let mut told = std::collections::BTreeSet::new();
    while let Some((indices, text)) =
        select::pick_handover(&state, |_| true, Default::default(), 1, false)
    {
        assert!(indices.len() < 20);
        for i in &indices {
            let key = &state.inbox.notes[*i].key;
            assert!(text.contains(&format!("git show {}", key.rsplit(':').next().unwrap())));
            assert!(told.insert(key.clone()));
        }
        let picked = wake::snapshot_picked(&state, &indices);
        wake::finish_picked(&mut state, &picked, 1);
    }
    assert_eq!(told.len(), 20);
    assert!(state.inbox.notes.is_empty());
    reverted::notify(&mut state, &items[10..], 10);
    assert_eq!(state.inbox.reverted_seen.unwrap().len(), 10);
}

#[test]
fn revert_touched_at_a_silent_tool_waits_for_a_boundary_or_the_same_path() {
    let mut s = DirState::fresh("/w");
    let paths = vec!["f".into()];
    s.put(
        Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            CORE,
            "reverted:1",
            true,
            paths.clone(),
            "撤回".into(),
        ),
        false,
    );
    assert_eq!(
        say(&mut s, caps(false), &event(), MAIN, &paths, Wait::default),
        Reply::Nothing
    );
    let loud = caps(true);
    assert_eq!(
        say(&mut s, loud, &event(), MAIN, &["g".into()], Wait::default),
        Reply::Nothing
    );
    assert!(text(say(&mut s, loud, &event(), MAIN, &paths, Wait::default)).contains("撤回"));
    let mut next = event();
    next.moment = Moment::TurnStart;
    assert_eq!(
        say(&mut s, loud, &next, MAIN, &[], Wait::default),
        Reply::Nothing
    );
}

#[test]
fn peer_notes_on_same_file_merge_into_one_sentence_even_across_due_delivery() {
    use crate::core::peer::{PeerActivity, PeerMeta};
    let mut s = DirState::fresh("/wt/me");
    let make_peer = |id: &str, dir: &str, activity: PeerActivity| {
        let mut w = Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            CORE,
            &format!("peer:{id}"),
            false,
            vec!["f.txt".into()],
            String::new(),
        );
        w.keep = true;
        w.peer = Some(PeerMeta {
            change: id.into(),
            dir: Some(dir.into()),
            dir_gone: false,
            activity,
        });
        w
    };
    s.put(
        make_peer("11111111aaaa", "/wt/a", PeerActivity::Active),
        false,
    );
    s.put(
        make_peer("22222222bbbb", "/wt/b", PeerActivity::Active),
        false,
    );

    // Silent hook queues `f.txt` into `due` on both peer notes.
    let silent = caps(false);
    assert_eq!(
        say(
            &mut s,
            silent,
            &event(),
            MAIN,
            &["f.txt".into()],
            Wait::default
        ),
        Reply::Nothing
    );

    // Next loud hook delivers both peers merged into a single sentence.
    let loud = caps(true);
    let got = text(say(
        &mut s,
        loud,
        &event(),
        MAIN,
        &["f.txt".into()],
        Wait::default,
    ));
    assert_eq!(got.lines().count(), 1, "must merge into one line: {got}");
    assert_eq!(
        got,
        "（aigit 附注）目录 a、b 也在改 `f.txt`，它们还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。"
    );
    // Both peer notes recorded `f.txt` as told, so re-editing stays silent.
    assert_eq!(
        say(
            &mut s,
            loud,
            &event(),
            MAIN,
            &["f.txt".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn publish_settled_requires_positive_evidence() {
    let base_clean = || Snapshot {
        base: Some("m1".into()),
        main: Some("m1".into()),
        ..Default::default()
    };

    // Clean at main with no open change or blockers -> settled.
    assert!(is_publish_settled(&base_clean(), false, true));

    // Fresh publish (even with open change) -> settled unless git busy or missed landing.
    let mut from_pub = base_clean();
    from_pub.change = Some("c1".into());
    from_pub.from_publish = true;
    assert!(is_publish_settled(&from_pub, false, false));
    assert!(!is_publish_settled(&from_pub, true, false));
    from_pub.missed_landing = Some("l1".into());
    assert!(!is_publish_settled(&from_pub, false, false));

    // Without fresh publish, any missing positive evidence keeps publish-failed.
    assert!(!is_publish_settled(&base_clean(), true, true));
    assert!(!is_publish_settled(&base_clean(), false, false));

    let mut open_change = base_clean();
    open_change.change = Some("c1".into());
    assert!(!is_publish_settled(&open_change, false, true));

    let mut behind = base_clean();
    behind.base = Some("m0".into());
    assert!(!is_publish_settled(&behind, false, true));

    let mut unfinished = base_clean();
    unfinished.unfinished_write = true;
    assert!(!is_publish_settled(&unfinished, false, true));

    let mut merging = base_clean();
    merging.merging = Some("m1".into());
    assert!(!is_publish_settled(&merging, false, true));

    let mut following = base_clean();
    following.following = Some("m1".into());
    assert!(!is_publish_settled(&following, false, true));

    let mut unresolved = base_clean();
    unresolved.unresolved = vec!["f.txt".into()];
    assert!(!is_publish_settled(&unresolved, false, true));
}

#[test]
fn idle_without_work_is_false_while_task_hold_is_open() {
    use crate::core::state::{BgState, Hold, HoldKind};
    let mut s = DirState::fresh("/wt/me");
    s.session.last_hook = 100;
    s.session.idle = crate::core::state::IdleState::Idle {
        since: 100,
        confirmed: true,
    };
    assert!(s.is_idle_without_work(None, 5000, || 1800));
    let mut sources = std::collections::BTreeMap::new();
    sources.insert("bg1".into(), BgState::Confirmed);
    s.session.holds.push(Hold {
        agent: MAIN.into(),
        key: "agent-bg".into(),
        kind: HoldKind::Background {
            sources,
            task_ids: Default::default(),
            source_until: Default::default(),
        },
        since: 100,
        until: 10_000,
    });
    assert!(!s.is_idle_without_work(None, 5000, || 1800));
}

#[test]
fn due_next_turn_todo_waits_while_premise_unconfirmed_and_delivers_once_confirmed() {
    let mut s = DirState::fresh("/w");
    s.repo.main = Some("m2".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "tests",
        true,
        vec!["f.txt".into()],
        "请修测试".into(),
    );
    w.since = now();
    w.due_next_turn = true;
    w.premise_mut().main = Some("m1".into());
    w.premise_mut().checking = Some(now());
    s.inbox.notes.push(w);

    let wait = || Wait {
        confirm: 60,
        check: 600,
    };
    let mut turn_start = event();
    turn_start.moment = Moment::TurnStart;

    // While `--checking` (and within `checkWait`), TurnStart must NOT deliver it prematurely.
    assert_eq!(
        say(&mut s, caps(true), &turn_start, MAIN, &[], wait),
        Reply::Nothing
    );
    let held = s.note(TELL, "tests").expect("todo remains held");
    assert!(!held.finished() && held.due_next_turn);

    // Control: once the teller confirms the new main, TurnStart delivers it cleanly without stale suffix.
    assert_eq!(
        s.confirm(TELL, "tests", None, Some("m2".into())),
        Some(true)
    );
    let got = text(say(&mut s, caps(true), &turn_start, MAIN, &[], wait));
    assert_eq!(got, "aigit 转交：请修测试");
    assert!(s.note(TELL, "tests").unwrap().finished());
}

#[test]
fn say_visitor_checks_premise_lazily_only_on_matching_files() {
    let mut s = DirState::fresh("/w");
    s.repo.main = Some("m2".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "n",
        false,
        vec!["a.rs".into()],
        "注意 a".into(),
    );
    w.since = now();
    w.premise_mut().main = Some("m1".into());
    s.inbox.notes.push(w);

    let mut wait_calls = 0usize;
    assert_eq!(
        say_visitor(&mut s, MAIN, caps(true), &["unrelated.rs".into()], || {
            wait_calls += 1;
            Wait {
                confirm: 60,
                check: 600,
            }
        }),
        Reply::Nothing
    );
    assert_eq!(
        wait_calls, 0,
        "unrelated visitor write must not load wait config"
    );

    // Matching file while unconfirmed waits; with zero wait delivers with stale suffix.
    assert_eq!(
        say_visitor(&mut s, MAIN, caps(true), &["a.rs".into()], || {
            wait_calls += 1;
            Wait {
                confirm: 60,
                check: 600,
            }
        }),
        Reply::Nothing
    );
    assert_eq!(wait_calls, 1);
    let got = text(say_visitor(
        &mut s,
        MAIN,
        caps(true),
        &["a.rs".into()],
        Wait::default,
    ));
    assert!(
        got.contains("注意 a") && got.contains(texts::MAYBE_STALE_MAIN),
        "{got}"
    );
}
