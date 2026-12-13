use crate::contract::Subagent;
use aigit_host_kit::files::{read_json, scan_dir_sorted};
use serde_json::Value;
use std::path::Path;
const MAX_AGY_MESSAGES: usize = 256;

pub(super) fn codex(actor: &mut Subagent, payload: &Value, end: bool) -> Option<()> {
    let path = payload[if end {
        "agent_transcript_path"
    } else {
        "transcript_path"
    }]
    .as_str()?;
    let header: Value = read_json(Path::new(path), true)?;
    if header["type"] != "session_meta"
        || header["payload"]["id"].as_str()? != actor.id.as_deref()?
    {
        return None;
    }
    let spawn = header.pointer("/payload/source/subagent/thread_spawn")?;
    let parent = spawn["parent_thread_id"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    actor.parent_is_root = spawn["depth"] == 1;
    if !actor.parent_is_root {
        actor.parent = Some(parent.to_owned());
    }
    Some(())
}

pub(super) fn agy(actor: &mut Subagent, payload: &Value) -> Option<()> {
    let id = actor.id.as_deref()?;
    let directory = Path::new(payload["artifactDirectoryPath"].as_str()?);
    if directory.file_name()?.to_str()? != id {
        return None;
    }
    // Check oldest messages first (with deterministic filename tie-break) so the
    // initial dispatch message is found first even on busy subagents with >32 messages.
    let candidates = scan_dir_sorted(
        &directory.join(".system_generated/messages"),
        false,
        Some(MAX_AGY_MESSAGES),
        |name, _| name != "read.json" && Path::new(name).extension().is_some_and(|e| e == "json"),
    )
    .ok()?;

    for path in candidates {
        let Some(msg) = read_json::<Value>(&path, false) else {
            continue;
        };
        let Some("invoke_subagent" | "swarm" | "run_workflow") = msg
            .pointer("/sourceMetadata/tool/toolCall/name")
            .and_then(Value::as_str)
        else {
            continue;
        };
        if msg["recipient"] != id {
            continue;
        }
        let Some(parent) = msg
            .pointer("/sourceMetadata/tool/conversationId")
            .and_then(Value::as_str)
        else {
            continue;
        };
        if msg["sender"] != parent || parent.is_empty() {
            continue;
        }
        actor.parent_is_root = payload["rootConversationId"] == parent;
        if !actor.parent_is_root {
            actor.parent = Some(parent.to_owned());
        }
        return Some(());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::util::TestTempDir;
    use super::*;
    use aigit_host_kit::fields::actor;
    use serde_json::json;
    use std::fs;

    #[test]
    fn agy_lineage_skips_system_and_other_messages_to_find_parent() {
        // Run across several file layouts so filesystem read_dir order cannot
        // accidentally visit the spawn message first in every case.
        for case in 0..4 {
            let tmp = TestTempDir::new("lineage-agy");
            let child_id = format!("child-{case}");
            let parent_id = "parent-conv";
            let root_id = if case == 0 { parent_id } else { "root-conv" };
            let artifact_dir = tmp.0.join(&child_id);
            let msg_dir = artifact_dir.join(".system_generated/messages");
            fs::create_dir_all(&msg_dir).unwrap();

            // Write system / peer messages (no toolCall.name, send_message, missing conversationId,
            // read.json, and a subdirectory) alongside the real invoke_subagent dispatch.
            fs::write(msg_dir.join("read.json"), "{}").unwrap();
            fs::create_dir_all(msg_dir.join("nested.json")).unwrap();
            for i in 0..8 {
                let sys = json!({
                    "sender": "system",
                    "recipient": child_id,
                    "content": format!("system notice {i}")
                });
                fs::write(
                    msg_dir.join(format!("00-sys-{i}.json")),
                    serde_json::to_vec(&sys).unwrap(),
                )
                .unwrap();
            }
            let peer = json!({
                "sender": "peer-conv",
                "recipient": child_id,
                "sourceMetadata": {
                    "tool": {
                        "toolCall": { "name": "send_message" },
                        "conversationId": "peer-conv"
                    }
                }
            });
            fs::write(
                msg_dir.join("01-peer.json"),
                serde_json::to_vec(&peer).unwrap(),
            )
            .unwrap();
            let malformed_spawn = json!({
                "sender": parent_id,
                "recipient": child_id,
                "sourceMetadata": {
                    "tool": {
                        "toolCall": { "name": "invoke_subagent" }
                    }
                }
            });
            fs::write(
                msg_dir.join("02-incomplete-spawn.json"),
                serde_json::to_vec(&malformed_spawn).unwrap(),
            )
            .unwrap();

            let dispatch = json!({
                "sender": parent_id,
                "recipient": child_id,
                "sourceMetadata": {
                    "tool": {
                        "toolCall": { "name": "invoke_subagent" },
                        "conversationId": parent_id
                    }
                }
            });
            fs::write(
                msg_dir.join(format!("zz-dispatch-{case}.json")),
                serde_json::to_vec(&dispatch).unwrap(),
            )
            .unwrap();

            let mut sub = actor(child_id.clone(), None, false);
            let payload = json!({
                "conversationId": child_id,
                "rootConversationId": root_id,
                "artifactDirectoryPath": artifact_dir,
            });
            assert_eq!(
                agy(&mut sub, &payload),
                Some(()),
                "case {case}: must find dispatching parent despite earlier system messages"
            );
            if case == 0 {
                assert!(sub.parent_is_root);
                assert_eq!(sub.parent, None);
            } else {
                assert!(!sub.parent_is_root);
                assert_eq!(sub.parent.as_deref(), Some(parent_id));
            }
        }
    }

    #[test]
    fn agy_lineage_recognizes_swarm_and_run_workflow_past_32_messages() {
        for tool_name in ["swarm", "run_workflow"] {
            let tmp = TestTempDir::new(tool_name);
            let child_id = format!("worker-{tool_name}");
            let parent_id = "coord-conv";
            let artifact_dir = tmp.0.join(&child_id);
            let msg_dir = artifact_dir.join(".system_generated/messages");
            fs::create_dir_all(&msg_dir).unwrap();

            // Write 40 noise messages (exceeding the old `.take(32)` cap) alongside the dispatch.
            for i in 0..40 {
                let sys = json!({
                    "sender": "system",
                    "recipient": child_id,
                    "content": format!("notice {i}")
                });
                fs::write(
                    msg_dir.join(format!("m-{i:03}.json")),
                    serde_json::to_vec(&sys).unwrap(),
                )
                .unwrap();
            }
            let dispatch = json!({
                "sender": parent_id,
                "recipient": child_id,
                "sourceMetadata": {
                    "tool": {
                        "toolCall": { "name": tool_name },
                        "conversationId": parent_id
                    }
                }
            });
            fs::write(
                msg_dir.join("zzz-dispatch.json"),
                serde_json::to_vec(&dispatch).unwrap(),
            )
            .unwrap();

            let mut sub = actor(child_id.clone(), None, false);
            let payload = json!({
                "conversationId": child_id,
                "rootConversationId": "root-conv",
                "artifactDirectoryPath": artifact_dir,
            });
            assert_eq!(agy(&mut sub, &payload), Some(()), "tool {tool_name}");
            assert!(!sub.parent_is_root);
            assert_eq!(sub.parent.as_deref(), Some(parent_id));
        }
    }
}
