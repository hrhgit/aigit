use super::*;
use serde_json::json;

fn sample_tool(background: bool) -> Tool {
    Tool {
        name: "Bash".into(),
        id: Some("t1".into()),
        writes: None,
        whole_file_writes: vec![],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: Some("cargo test".into()),
        ok: Some(true),
        background: Some(background),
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
    assert!(!is_verified_check(
        &sample_tool(false),
        &step,
        &snap,
        None,
        || &[]
    ));
    assert!(!is_verified_check(
        &sample_tool(true),
        &step,
        &snap,
        Some("v1"),
        || &[]
    ));
    // Concurrent write produced v2 != start_ver v1 -> not verified.
    let snap_v2 = Snapshot {
        version: Some("v2".into()),
        ..Snapshot::default()
    };
    assert!(!is_verified_check(
        &sample_tool(false),
        &step,
        &snap_v2,
        Some("v1"),
        || &[]
    ));
    assert!(is_verified_check(
        &sample_tool(false),
        &step,
        &snap,
        Some("v1"),
        || &[]
    ));
    let catch_up_step = Step {
        before: Some("v1".into()),
        catch_up_only: true,
        ..Step::default()
    };
    assert!(is_verified_check(
        &sample_tool(false),
        &catch_up_step,
        &snap_v2,
        Some("v1"),
        || &[]
    ));
}

#[test]
fn may_land_blocks_helper_at_all_moments() {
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
            turn_end: None,
            raw: json!({}),
        };
        assert!(!may_land(&helper, &ev));
        assert!(may_land(&lead, &ev));
    }
}
