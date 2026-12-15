use aigit_host_claude::Claude;
use aigit_host_kit::contract::{HookEvent, Host};
use serde_json::json;
use std::{fs, path::Path};

fn hook(root: &Path) -> HookEvent {
    Claude
        .parse(
            Some("SubagentStop"),
            &json!({
                "session_id": "s1", "agent_id": "child", "transcript_path": root.join("s1.jsonl"),
            }),
        )
        .unwrap()
        .unwrap()
}

#[test]
fn only_consistent_parent_evidence_can_receive_a_childs_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let event = hook(tmp.path());
    let dir = tmp.path().join("s1/subagents");
    fs::create_dir_all(&dir).unwrap();
    for (meta, expected) in [
        (r#"{"spawnDepth":1}"#, Some((None, true))),
        (
            r#"{"parentAgentId":"lead","spawnDepth":2}"#,
            Some((Some("lead".into()), false)),
        ),
        (
            r#"{"parentAgentId":"lead"}"#,
            Some((Some("lead".into()), false)),
        ),
        (r#"{"parentAgentId":"lead","spawnDepth":1}"#, None),
        (r#"{"parentAgentId":"lead","spawnDepth":"2"}"#, None),
        (r#"{"parentAgentId":"leaf","parentAgentId":"lead"}"#, None),
        (r#"{"parentAgentId":"child","spawnDepth":2}"#, None),
        (r#"{"parentAgentId":"  ","spawnDepth":2}"#, None),
        (r#"{"parentAgentId":true,"spawnDepth":1}"#, None),
        (r#"{"spawnDepth":2}"#, None),
    ] {
        fs::write(dir.join("agent-child.meta.json"), meta).unwrap();
        assert_eq!(Claude.resolve_lineage(&event), expected, "{meta}");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_session_tree_still_resolves_parent_evidence() {
    use std::os::unix::fs::symlink;
    for rel in ["s1/subagents/agent-child.meta.json", "s1/subagents", "s1"] {
        let tmp = tempfile::tempdir().unwrap();
        let event = hook(tmp.path());
        let root = tmp.path();
        fs::create_dir_all(root.join("s1/subagents")).unwrap();
        fs::write(
            root.join("s1/subagents/agent-child.meta.json"),
            r#"{"parentAgentId":"other"}"#,
        )
        .unwrap();
        fs::rename(root.join(rel), root.join("elsewhere")).unwrap();
        symlink(root.join("elsewhere"), root.join(rel)).unwrap();
        assert_eq!(
            Claude.resolve_lineage(&event),
            Some((Some("other".into()), false)),
            "{rel}"
        );
    }
}
