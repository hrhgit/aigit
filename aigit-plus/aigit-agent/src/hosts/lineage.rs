use crate::contract::Subagent;
use aigit_host_kit::files::{read_json, scan_dir_sorted};
use aigit_plugin_kit::owned::parents_real;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

const MAX_AGY_MESSAGES: usize = 256;

#[derive(Deserialize)]
struct CodexSessionMeta {
    #[serde(rename = "type")]
    kind: String,
    payload: CodexMetaPayload,
}

#[derive(Deserialize)]
struct CodexMetaPayload {
    id: String,
    source: CodexSource,
}

#[derive(Deserialize)]
struct CodexSource {
    subagent: CodexSubagent,
}

#[derive(Deserialize)]
struct CodexSubagent {
    thread_spawn: CodexThreadSpawn,
}

#[derive(Deserialize)]
struct CodexThreadSpawn {
    parent_thread_id: String,
    depth: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyMessage {
    sender: String,
    recipient: String,
    source_metadata: AgySourceMetadata,
}

#[derive(Deserialize)]
struct AgySourceMetadata {
    tool: AgyToolMeta,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyToolMeta {
    tool_call: AgyToolCall,
    conversation_id: String,
}

#[derive(Deserialize)]
struct AgyToolCall {
    name: String,
}

fn valid_id(raw: Option<&str>) -> Option<&str> {
    raw.filter(|id| !id.is_empty() && id.trim() == *id && !id.contains(['\r', '\n', '\0']))
}

fn valid_parent_id<'a>(raw: Option<&'a str>, self_id: &str) -> Option<&'a str> {
    valid_id(raw).filter(|parent| *parent != self_id)
}

fn apply_lineage(actor: &mut Subagent, parent: &str, parent_is_root: bool) {
    actor.parent_is_root = parent_is_root;
    actor.parent = (!parent_is_root).then(|| parent.to_owned());
}

pub(super) fn codex(actor: &mut Subagent, payload: &Value, end: bool) -> Option<()> {
    let id = valid_id(actor.id.as_deref())?;
    let path = payload[if end {
        "agent_transcript_path"
    } else {
        "transcript_path"
    }]
    .as_str()?;
    let header: CodexSessionMeta = read_json(Path::new(path), true)?;
    if header.kind != "session_meta" || header.payload.id != id {
        return None;
    }
    let spawn = header.payload.source.subagent.thread_spawn;
    if spawn.depth == 0 {
        return None;
    }
    let parent = valid_parent_id(Some(spawn.parent_thread_id.as_str()), id)?;
    apply_lineage(actor, parent, spawn.depth == 1);
    Some(())
}

pub(super) fn agy(actor: &mut Subagent, payload: &Value) -> Option<()> {
    let id = valid_id(actor.id.as_deref())?;
    let root = valid_parent_id(payload["rootConversationId"].as_str(), id)?;
    let raw_dir = payload["artifactDirectoryPath"].as_str()?;
    if raw_dir.is_empty() || raw_dir.trim() != raw_dir || raw_dir.contains('\0') {
        return None;
    }
    let directory = Path::new(raw_dir);
    if directory.file_name()?.to_str()? != id {
        return None;
    }
    let parent_dir = directory.parent()?;
    // Check all three directories before scanning. read.json itself is never opened.
    if !parents_real(
        parent_dir,
        &format!("{id}/.system_generated/messages/read.json"),
    ) {
        return None;
    }
    let msg_dir = parent_dir.join(id).join(".system_generated/messages");
    // Check oldest messages first (with deterministic filename tie-break) so the
    // initial dispatch message is found first even on busy subagents with >32 messages.
    let candidates = scan_dir_sorted(&msg_dir, false, Some(MAX_AGY_MESSAGES), |name, _| {
        name != "read.json" && Path::new(name).extension().is_some_and(|e| e == "json")
    })
    .ok()?;

    for path in candidates {
        let Some(msg) = read_json::<AgyMessage>(&path, false) else {
            continue;
        };
        let tool = msg.source_metadata.tool;
        if msg.recipient != id
            || !matches!(
                tool.tool_call.name.as_str(),
                "invoke_subagent" | "swarm" | "run_workflow"
            )
        {
            continue;
        }
        let Some(parent) = valid_parent_id(Some(&tool.conversation_id), id) else {
            continue;
        };
        if msg.sender != parent {
            continue;
        }
        apply_lineage(actor, parent, root == parent);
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

    #[test]
    fn codex_only_accepts_a_consistent_header_for_the_child() {
        let tmp = TestTempDir::new("lineage-codex");
        let path = tmp.path().join("child.jsonl");
        let payload = json!({"transcript_path":path,"agent_transcript_path":path});
        let mut child = actor("child".into(), None, false);
        for (parent, depth) in [
            ("child", "2"),
            ("  ", "2"),
            ("parent", "0"),
            ("parent", "null"),
            ("parent", "-1"),
            ("parent", r#""1""#),
            ("parent", r#"1,"depth":2"#),
            ("parent", "2"),
            ("main", "1"),
        ] {
            let mut header =
                json!({"type":"session_meta","payload":{"id":"child","source":{"subagent":{
                    "thread_spawn":{"parent_thread_id":parent,"depth":"DEPTH"}
                }}}})
                .to_string();
            header = header.replace(r#""DEPTH""#, depth);
            fs::write(&path, format!("{header}\nignored\n")).unwrap();
            let ok = codex(&mut child, &payload, depth == "1");
            if parent == "main" {
                assert!(ok.is_some() && child.parent_is_root && child.parent.is_none());
            } else if parent == "parent" && depth == "2" {
                assert!(ok.is_some() && !child.parent_is_root);
                assert_eq!(child.parent.as_deref(), Some("parent"));
            } else {
                assert!(
                    ok.is_none() && child.parent.is_none() && !child.parent_is_root,
                    "{header}"
                );
            }
        }
    }

    #[test]
    fn agy_parent_requires_distinct_nonblank_ids_and_real_message_directories() {
        let tmp = TestTempDir::new("lineage-agy-child");
        let artifact = tmp.path().join("child");
        let messages = artifact.join(".system_generated/messages");
        fs::create_dir_all(&messages).unwrap();
        let payload = json!({"rootConversationId":"main","artifactDirectoryPath":artifact});
        for parent in ["child", " ", " other", "valid"] {
            let msg = json!({"sender":parent,"recipient":"child","sourceMetadata":{"tool":{
                "conversationId":parent,"toolCall":{"name":"invoke_subagent"}
            }}});
            fs::write(messages.join("dispatch.json"), msg.to_string()).unwrap();
            let mut child = actor("child".into(), None, false);
            assert_eq!(agy(&mut child, &payload).is_some(), parent == "valid");
            assert_eq!(
                child.parent.as_deref(),
                (parent == "valid").then_some(parent)
            );
        }
        #[cfg(unix)]
        for path in [messages, artifact.join(".system_generated"), artifact] {
            let saved = tmp.path().join("saved");
            fs::rename(&path, &saved).unwrap();
            std::os::unix::fs::symlink(&saved, &path).unwrap();
            assert_eq!(agy(&mut actor("child".into(), None, false), &payload), None);
            fs::remove_file(&path).unwrap();
            fs::rename(&saved, &path).unwrap();
        }
    }
}
