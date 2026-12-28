use super::*;
use serde_json::json;

fn sample_tool(background: bool) -> Tool {
    cmd_tool("cargo test", Some(true), Some(background))
}

fn cmd_tool(command: &str, ok: Option<bool>, background: Option<bool>) -> Tool {
    Tool {
        name: "Bash".into(),
        id: Some("t1".into()),
        writes: None,
        whole_file_writes: vec![],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: Some(command.into()),
        ok,
        background,
        task_id: None,
    }
}

#[test]
fn verified_check_requires_before_tool_snapshot_and_unchanged_version() {
    let snap = Snapshot {
        version: Some("v1".into()),
        ..Snapshot::default()
    };
    let step = Step::default();
    let fg = sample_tool(false);
    let bg = sample_tool(true);
    let fg_chk = analyze_tool_check(&fg, || &[]);
    let bg_chk = analyze_tool_check(&bg, || &[]);
    assert!(!is_verified_check(&fg, &step, &snap, None, fg_chk.as_ref()));
    assert!(!is_verified_check(
        &fg,
        &step,
        &snap,
        Some(""),
        fg_chk.as_ref()
    ));
    assert!(!is_verified_check(
        &bg,
        &step,
        &snap,
        Some("v1"),
        bg_chk.as_ref()
    ));
    // Concurrent write produced v2 != start_ver v1 -> not verified.
    let snap_v2 = Snapshot {
        version: Some("v2".into()),
        ..Snapshot::default()
    };
    assert!(!is_verified_check(
        &fg,
        &step,
        &snap_v2,
        Some("v1"),
        fg_chk.as_ref()
    ));
    assert!(is_verified_check(
        &fg,
        &step,
        &snap,
        Some("v1"),
        fg_chk.as_ref()
    ));
    let catch_up_step = Step {
        before: Some("v1".into()),
        catch_up_only: true,
        ..Step::default()
    };
    assert!(is_verified_check(
        &fg,
        &catch_up_step,
        &snap_v2,
        Some("v1"),
        fg_chk.as_ref()
    ));
}

#[test]
fn update_check_outcome_handles_compound_pass_ambiguous_fail_and_unknown() {
    let snap_v1 = Snapshot {
        change: Some("c1".into()),
        version: Some("v1".into()),
        version_seq: 1,
        ..Snapshot::default()
    };
    let step_v1 = Step {
        snapshot: Some(snap_v1),
        ..Step::default()
    };
    let mut state = DirState::default();
    state.repo.change = Some("c1".into());
    state.repo.version = Some("v1".into());
    state.landing.mark_check_failed("cargo test", None, None);
    state.landing.mark_check_failed("cargo clippy", None, None);

    // Unknown exit status (`ok == None`) leaves check_failed untouched.
    let unk = cmd_tool("cargo test && cargo clippy", None, Some(false));
    let unk_chk = analyze_tool_check(&unk, || &[]);
    assert!(!update_check_outcome(
        &mut state,
        &unk,
        &step_v1,
        None,
        Some("v1"),
        unk_chk.as_ref(),
        None
    ));
    assert_eq!(state.landing.check_failed.len(), 2);

    // Compound pass clears BOTH kinds regardless of order.
    let pass_both = cmd_tool("cargo test && cargo clippy", Some(true), Some(false));
    let pass_chk = analyze_tool_check(&pass_both, || &[]);
    assert!(!update_check_outcome(
        &mut state,
        &pass_both,
        &step_v1,
        None,
        Some("v1"),
        pass_chk.as_ref(),
        None
    ));
    assert!(state.landing.check_failed.is_empty());

    // Ambiguous compound failure clears checked_version/idle_steps without marking check_failed.
    state.landing.checked_version = Some("v1".into());
    state.landing.idle_steps = 4;
    let fail_both = cmd_tool("cargo test && cargo clippy", Some(false), Some(false));
    let fail_chk = analyze_tool_check(&fail_both, || &[]);
    assert!(update_check_outcome(
        &mut state,
        &fail_both,
        &step_v1,
        None,
        Some("v1"),
        fail_chk.as_ref(),
        None
    ));
    assert!(state.landing.checked_version.is_none());
    assert_eq!(state.landing.idle_steps, 0);
    assert!(state.landing.check_failed.is_empty());
}

#[test]
fn update_check_outcome_ignores_stale_and_missing_start_checks() {
    let snap_v1 = Snapshot {
        change: Some("c1".into()),
        version: Some("v1".into()),
        version_seq: 1,
        ..Snapshot::default()
    };
    let step_v1 = Step {
        snapshot: Some(snap_v1),
        ..Step::default()
    };
    let mut state = DirState::default();
    state.repo.change = Some("c1".into());
    state.repo.version = Some("v1".into());

    // Stale v1 failure arriving on v2 (even if it touched files creating v3) does not poison v3.
    let snap_v3 = Snapshot {
        change: Some("c1".into()),
        version: Some("v3".into()),
        version_seq: 3,
        ..Snapshot::default()
    };
    let step_v3 = Step {
        snapshot: Some(snap_v3),
        before: Some("v2".into()),
        touched: true,
        ..Step::default()
    };
    let fail_one = cmd_tool("cargo test", Some(false), Some(false));
    let fail_one_chk = analyze_tool_check(&fail_one, || &[]);
    assert!(!update_check_outcome(
        &mut state,
        &fail_one,
        &step_v3,
        None,
        Some("v1"),
        fail_one_chk.as_ref(),
        None
    ));
    assert!(state.landing.check_failed.is_empty());

    // Stale clean-start (`""`) or missing-start (`None`) check on v1 does not clear v1 failure.
    state.landing.mark_check_failed("cargo test", None, None);
    let pass_one = cmd_tool("cargo test", Some(true), Some(false));
    let pass_one_chk = analyze_tool_check(&pass_one, || &[]);
    for start in [Some(""), None] {
        assert!(!update_check_outcome(
            &mut state,
            &pass_one,
            &step_v1,
            None,
            start,
            pass_one_chk.as_ref(),
            None
        ));
    }
    assert!(state.landing.check_failed.contains("cargo test"));
}

#[test]
fn may_land_allows_independent_actor_roles_at_all_moments() {
    let helper = ActorRole::Helper("sub-1".into());
    let lead = ActorRole::Lead {
        id: String::new(),
        is_subagent: false,
    };
    for moment in [Moment::AfterTool, Moment::TurnEnd] {
        let ev = HookEvent {
            host: "claude".into(),
            moment,
            hook_name: "PostToolUse".into(),
            session: Some("s1".into()),
            subagent: None,
            cwd: None,
            tool: None,
            prompt: None,
            turn_end: None,
            raw: json!({}),
        };
        assert!(may_land(&helper, &ev));
        assert!(may_land(&lead, &ev));
    }
}
