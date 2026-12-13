use super::super::session_deferred::SessionGuard;
use super::*;
use crate::contract::{Subagent, SubagentMoment, WakeCapabilities};
use serde_json::{Value, json};

fn stamp(len: u64, id: u64) -> FileStamp {
    serde_json::from_value(json!({"id": {"a": 1, "b": id}, "len": len, "modified": 0})).unwrap()
}

fn binding(path: &str, len: u64, inode: u64) -> HostBinding {
    HostBinding {
        program: PathBuf::from(path),
        stamp: stamp(len, inode),
        wake: WakeCapabilities::default(),
    }
}

fn event(host: &str, moment: Moment, session: Option<&str>, sub: Option<&str>) -> HookEvent {
    HookEvent {
        host: host.into(),
        moment,
        hook_name: "hook".into(),
        session: session.map(str::to_string),
        subagent: sub.map(|id| Subagent {
            id: Some(id.into()),
            kind: None,
            parent: None,
            parent_is_root: false,
            moment: None,
        }),
        cwd: None,
        tool: None,
        turn_end: None,
        raw: Value::Null,
    }
}

#[test]
fn agent_env_validates_host_and_session_and_falls_back_to_event() {
    let mut ev = event("claude", Moment::AfterTool, Some(" s1 "), None);
    assert_eq!(
        agent_env(&ev, ev.session.as_deref()).as_deref(),
        Some("claude/s1")
    );
    assert_eq!(agent_env(&ev, Some("   ")), None);
    assert_eq!(agent_env(&ev, Some("bad\nid")), None);
    ev.host = "../bad".into();
    assert_eq!(agent_env(&ev, Some("s1")), None);

    let mut st = DirState::fresh("/tmp/d");
    ev.host = "agy".into();
    assert_eq!(agent_env_for(&st, &ev).as_deref(), Some("agy/s1"));
    st.session.id = Some("main-id".into());
    assert_eq!(agent_env_for(&st, &ev).as_deref(), Some("agy/main-id"));
}

#[test]
fn is_late_after_end_filters_only_matching_ended_host_and_moments() {
    let mut st = DirState::fresh("/tmp/d");
    st.session.id = Some("s1".into());
    st.session.host = Some("claude".into());
    st.session.ended = Some(100);

    assert!(is_late_after_end(
        &st,
        &event("claude", Moment::AfterTool, Some("s1"), None)
    ));
    assert!(is_late_after_end(
        &st,
        &event("claude", Moment::TurnEnd, None, None)
    ));
    assert!(is_late_after_end(
        &st,
        &event("claude", Moment::AfterTool, Some("other"), Some("sub1"))
    ));
    // SessionStart, TurnStart, SessionEnd, different session, or different host are not late-after-end.
    assert!(!is_late_after_end(
        &st,
        &event("claude", Moment::SessionStart, Some("s1"), None)
    ));
    assert!(!is_late_after_end(
        &st,
        &event("claude", Moment::TurnStart, Some("s1"), None)
    ));
    assert!(!is_late_after_end(
        &st,
        &event("claude", Moment::SessionEnd, Some("s1"), None)
    ));
    assert!(!is_late_after_end(
        &st,
        &event("claude", Moment::AfterTool, Some("s2"), None)
    ));
    assert!(!is_late_after_end(
        &st,
        &event("other", Moment::AfterTool, Some("s1"), None)
    ));

    // Standalone subagent worktree (session.id == None) reopens instead of dropping.
    st.session.id = None;
    assert!(!is_late_after_end(
        &st,
        &event("claude", Moment::AfterTool, None, Some("sub1"))
    ));
}

#[test]
fn assess_ownership_enforces_native_and_external_binding_boundaries() {
    let mut s = Session {
        id: Some("s1".into()),
        host: Some("alpha".into()),
        binding: Some(binding("/bin/alpha", 10, 1)),
        ..Session::default()
    };
    let b1 = binding("/bin/alpha", 10, 1);
    let b1_replaced = binding("/bin/alpha", 20, 2);
    let b2 = binding("/bin/beta", 10, 3);

    // Same bound host + session admitted.
    assert_eq!(
        assess_ownership(
            &s,
            &event("alpha", Moment::BeforeTool, Some("s1"), None),
            Some(&b1)
        )
        .unwrap(),
        PreCheck::Admit(Ownership {
            different_host: false,
            changed_boundary: false,
        })
    );
    // Stale SessionEnd from different host or session is ignored quietly.
    assert_eq!(
        assess_ownership(
            &s,
            &event("beta", Moment::SessionEnd, Some("s1"), None),
            Some(&b2)
        )
        .unwrap(),
        PreCheck::Ignore
    );
    assert_eq!(
        assess_ownership(
            &s,
            &event("alpha", Moment::SessionEnd, Some("old"), None),
            Some(&b1)
        )
        .unwrap(),
        PreCheck::Ignore
    );
    // Changed session without SessionStart rejected for bound host.
    assert!(
        assess_ownership(
            &s,
            &event("alpha", Moment::BeforeTool, Some("s2"), None),
            Some(&b1)
        )
        .is_err()
    );
    // Replaced binary or foreign host rejected on mid-session hooks, allowed on SessionStart.
    assert!(
        assess_ownership(
            &s,
            &event("alpha", Moment::BeforeTool, Some("s1"), None),
            Some(&b1_replaced)
        )
        .is_err()
    );
    assert!(
        assess_ownership(
            &s,
            &event("beta", Moment::AfterTool, Some("s1"), Some("sub")),
            Some(&b2)
        )
        .is_err()
    );
    assert_eq!(
        assess_ownership(
            &s,
            &event("beta", Moment::SessionStart, Some("s1"), None),
            Some(&b2)
        )
        .unwrap(),
        PreCheck::Admit(Ownership {
            different_host: true,
            changed_boundary: true,
        })
    );
    // Native-to-native mid-session shim preserves existing compatibility (`changed_boundary = false`).
    s.binding = None;
    assert_eq!(
        assess_ownership(
            &s,
            &event("claude", Moment::AfterTool, Some("s1"), None),
            None
        )
        .unwrap(),
        PreCheck::Admit(Ownership {
            different_host: true,
            changed_boundary: false,
        })
    );
}

#[test]
fn session_guard_checks_host_binding_generation_and_attach_rules() {
    let mut st = DirState::fresh("/tmp/d");
    st.session.id = Some("s1".into());
    st.session.host = Some("agy".into());
    st.session.session_gen = 3;
    let exact = SessionGuard::capture(&st);
    let ev_agy = event("agy", Moment::TurnStart, Some("s1"), None);
    assert!(exact.matches(&st, &ev_agy, None, false));

    let mut swapped_host = st.clone();
    swapped_host.session.host = Some("claude".into());
    assert!(!exact.matches(&swapped_host, &ev_agy, None, false));

    let mut swapped_bind = st.clone();
    swapped_bind.session.binding = Some(binding("/bin/agy", 1, 1));
    assert!(!exact.matches(&swapped_bind, &ev_agy, None, false));

    let mut bumped_gen = st.clone();
    bumped_gen.session.session_gen = 4;
    assert!(!exact.matches(&bumped_gen, &ev_agy, None, false));

    // Unowned fresh directory captured before deferred lineage:
    let fresh = DirState::fresh("/tmp/d");
    let attach_guard = SessionGuard::capture(&fresh);
    let sub_a = event("host-a", Moment::AfterTool, Some("sa"), Some("sub1"));

    let mut same_attach = fresh.clone();
    same_attach.session.host = Some("host-a".into());
    same_attach.session.id = Some("sa".into());
    assert!(attach_guard.matches(&same_attach, &sub_a, None, true));
    assert!(!attach_guard.matches(&same_attach, &sub_a, None, false));

    let mut foreign_host = fresh.clone();
    foreign_host.session.host = Some("host-b".into());
    foreign_host.session.id = Some("sa".into());
    assert!(!attach_guard.matches(&foreign_host, &sub_a, None, true));

    let mut wrong_sess = fresh.clone();
    wrong_sess.session.host = Some("host-a".into());
    wrong_sess.session.id = Some("sb".into());
    assert!(!attach_guard.matches(&wrong_sess, &sub_a, None, true));

    let mut bound_attach = same_attach.clone();
    bound_attach.session.binding = Some(binding("/bin/host-a", 1, 1));
    assert!(!attach_guard.matches(&bound_attach, &sub_a, None, true));
}

#[test]
fn standalone_subagent_reopen_resets_looklog_only_on_agent_change() {
    let mut st = DirState::fresh("/tmp/d");
    st.session.ended = Some(50);
    st.session.look_agent = Some("sub-old".into());
    st.session.look_log = 120;

    let mut end_ev = event("claude", Moment::TurnEnd, None, Some("sub-new"));
    end_ev.subagent.as_mut().unwrap().moment = Some(SubagentMoment::End);
    reopen_standalone_subagent(&mut st, &end_ev);
    assert_eq!(st.session.ended, Some(50));

    let resume_ev = event("claude", Moment::AfterTool, None, Some("sub-new"));
    reopen_standalone_subagent(&mut st, &resume_ev);
    assert_eq!(st.session.ended, None);
    assert_eq!(st.session.look_agent.as_deref(), Some("sub-new"));
    assert_eq!(st.session.look_log, 0);
    assert!(st.session.looklog_reset);
}
