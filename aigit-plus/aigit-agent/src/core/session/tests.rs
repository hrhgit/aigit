use super::deferred::SessionGuard;
use super::*;
use crate::contract::{Subagent, SubagentMoment, WakeCapabilities};
use serde_json::Value;

fn binding(version: u32) -> HostBinding {
    HostBinding {
        version,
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
        prompt: None,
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
fn visitor_requires_identified_active_origin_and_compatible_protocol_version() {
    let mut session = Session {
        current: super::super::state::Root {
            id: Some("sa".into()),
            host: Some("demo".into()),
            binding: Some(binding(1)),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut edit = event("demo", Moment::AfterTool, Some("sa"), None);
    let v1 = binding(1);
    let v2 = binding(2);
    assert!(owns_visit(&session, &edit, Some(&v1)));
    assert!(!owns_visit(&session, &edit, Some(&v2)));
    assert!(!owns_visit(&session, &edit, None));
    session.binding = None;
    assert!(owns_visit(&session, &edit, None));
    edit.host = "other".into();
    assert!(!owns_visit(&session, &edit, None));
    edit.host = "demo".into();
    session.ended = Some(123);
    assert!(!owns_visit(&session, &edit, None));
    session.ended = None;
    session.id = None;
    edit.session = None;
    assert!(!owns_visit(&session, &edit, None));
}

#[test]
fn assess_ownership_enforces_native_and_external_binding_boundaries() {
    let mut s = Session {
        current: super::super::state::Root {
            id: Some("s1".into()),
            host: Some("alpha".into()),
            binding: Some(binding(1)),
            ..Default::default()
        },
        ..Default::default()
    };
    let b1 = binding(1);
    let b1_v2 = binding(2);
    let b2 = binding(1);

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
    // Protocol version mismatch or foreign host rejected on mid-session hooks, allowed on SessionStart.
    assert!(
        assess_ownership(
            &s,
            &event("alpha", Moment::BeforeTool, Some("s1"), None),
            Some(&b1_v2)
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
    swapped_bind.session.binding = Some(binding(1));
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
    bound_attach.session.binding = Some(binding(1));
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

#[test]
fn assess_ownership_rejects_null_and_stale_subagent_session_start_on_named_session() {
    let b1 = binding(1);
    let b2 = binding(1);
    let named = Session {
        current: super::super::state::Root {
            id: Some("s2".into()),
            host: Some("alpha".into()),
            binding: Some(b1.clone()),
            ..Default::default()
        },
        ..Default::default()
    };

    // Active named bound session rejects null SessionStart and stale/null subagent SessionStart.
    assert!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionStart, None, None),
            Some(&b1)
        )
        .is_err()
    );
    assert!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionStart, None, Some("sub")),
            Some(&b1)
        )
        .is_err()
    );
    assert!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionStart, Some("s1"), Some("old-sub")),
            Some(&b1)
        )
        .is_err()
    );

    // Controls: genuine new main SessionStart, same-session main SessionStart, foreign named
    // SessionStart, and current-session subagent SessionStart (with existing parent) are admitted.
    let same_host_admit = PreCheck::Admit(Ownership {
        different_host: false,
        changed_boundary: false,
    });
    assert_eq!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionStart, Some("s3"), None),
            Some(&b1)
        )
        .unwrap(),
        same_host_admit
    );
    assert_eq!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionStart, Some("s2"), None),
            Some(&b1)
        )
        .unwrap(),
        same_host_admit
    );
    let mut cur_sub = event("alpha", Moment::SessionStart, Some("s2"), Some("child"));
    cur_sub.subagent.as_mut().unwrap().parent = Some("lead".into());
    assert_eq!(
        assess_ownership(&named, &cur_sub, Some(&b1)).unwrap(),
        same_host_admit
    );
    assert_eq!(
        assess_ownership(
            &named,
            &event("beta", Moment::SessionStart, Some("s2"), None),
            Some(&b2)
        )
        .unwrap(),
        PreCheck::Admit(Ownership {
            different_host: true,
            changed_boundary: true,
        })
    );
}

#[test]
fn assess_ownership_preserves_anonymous_initial_start_and_session_end_rules() {
    let b1 = binding(1);
    let b2 = binding(1);
    let same_host_admit = PreCheck::Admit(Ownership {
        different_host: false,
        changed_boundary: false,
    });

    // Anonymous initial start is admitted on fresh/anonymous dirs, not across foreign hosts.
    let fresh = Session::default();
    assert_eq!(
        assess_ownership(
            &fresh,
            &event("alpha", Moment::SessionStart, None, None),
            Some(&b1)
        )
        .unwrap(),
        same_host_admit
    );
    let anon = Session {
        current: super::super::state::Root {
            host: Some("alpha".into()),
            binding: Some(b1.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        assess_ownership(
            &anon,
            &event("alpha", Moment::SessionStart, None, None),
            Some(&b1)
        )
        .unwrap(),
        same_host_admit
    );
    assert!(
        assess_ownership(
            &anon,
            &event("beta", Moment::SessionStart, None, None),
            Some(&b2)
        )
        .is_err()
    );

    // Old SessionEnd conventions remain intact.
    let named = Session {
        current: super::super::state::Root {
            id: Some("s2".into()),
            host: Some("alpha".into()),
            binding: Some(b1.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionEnd, Some("s2"), None),
            Some(&b1)
        )
        .unwrap(),
        same_host_admit
    );
    assert_eq!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionEnd, Some("s1"), None),
            Some(&b1)
        )
        .unwrap(),
        PreCheck::Ignore
    );
    assert!(
        assess_ownership(
            &named,
            &event("alpha", Moment::SessionEnd, None, None),
            Some(&b1)
        )
        .is_err()
    );
}

#[test]
fn assess_ownership_unbound_guards_active_named_start_without_breaking_native_hosts() {
    let native = Session {
        current: super::super::state::Root {
            id: Some("main-1".into()),
            host: Some("agy".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let same = PreCheck::Admit(Ownership {
        different_host: false,
        changed_boundary: false,
    });

    // Reject null SessionStart and old-session subagent SessionStart on active named session.
    assert!(
        assess_ownership(
            &native,
            &event("agy", Moment::SessionStart, None, None),
            None
        )
        .is_err()
    );
    assert!(
        assess_ownership(
            &native,
            &event(
                "agy",
                Moment::SessionStart,
                Some("old-main"),
                Some("old-sub")
            ),
            None
        )
        .is_err()
    );
    // Native subagent using its own id as event.session (agy/dsh), current-session subagent,
    // new main SessionStart, and native null SessionEnd continue to work.
    assert_eq!(
        assess_ownership(
            &native,
            &event("agy", Moment::SessionStart, Some("sub-1"), Some("sub-1")),
            None
        )
        .unwrap(),
        same
    );
    assert_eq!(
        assess_ownership(
            &native,
            &event("agy", Moment::SessionStart, Some("main-1"), Some("sub-1")),
            None
        )
        .unwrap(),
        same
    );
    assert_eq!(
        assess_ownership(
            &native,
            &event("agy", Moment::SessionStart, Some("main-2"), None),
            None
        )
        .unwrap(),
        same
    );
    assert_eq!(
        assess_ownership(&native, &event("agy", Moment::SessionEnd, None, None), None).unwrap(),
        same
    );
}
