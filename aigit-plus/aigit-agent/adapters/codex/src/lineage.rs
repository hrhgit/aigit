//! Resolve the immediate parent only when the base requests evidence for this child.

use aigit_host_kit::contract::HookEvent;
use aigit_host_kit::files::read_json;
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct SessionMeta {
    #[serde(rename = "type")]
    kind: String,
    payload: MetaPayload,
}

#[derive(Deserialize)]
struct MetaPayload {
    id: String,
    source: Source,
}

#[derive(Deserialize)]
struct Source {
    subagent: Subagent,
}

#[derive(Deserialize)]
struct Subagent {
    thread_spawn: ThreadSpawn,
}

#[derive(Deserialize)]
struct ThreadSpawn {
    parent_thread_id: String,
    depth: u64,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.contains(['\r', '\n', '\0'])
}

/// The rollout file of the thread this hook is about.
pub(super) fn own_transcript(event: &HookEvent) -> Option<&Path> {
    // SubagentStop is emitted by the parent. Its own transcript cannot prove
    // who spawned this child, even when the child's transcript is missing.
    let field = if event.hook_name == "SubagentStop" {
        "agent_transcript_path"
    } else {
        "transcript_path"
    };
    event.raw[field].as_str().map(Path::new)
}

pub(super) fn resolve(event: &HookEvent) -> Option<(Option<String>, bool)> {
    let id = event
        .subagent
        .as_ref()?
        .id
        .as_deref()
        .filter(|id| valid_id(id))?;
    let header: SessionMeta = read_json(own_transcript(event)?, true)?;
    if header.kind != "session_meta" || header.payload.id != id {
        return None;
    }
    let spawn = header.payload.source.subagent.thread_spawn;
    let parent = spawn.parent_thread_id;
    if spawn.depth == 0 || !valid_id(&parent) || parent == id {
        return None;
    }
    let root = spawn.depth == 1;
    Some(((!root).then_some(parent), root))
}

#[cfg(test)]
mod tests {
    use crate::Codex;
    use aigit_host_kit::contract::Host;
    use aigit_host_kit::{client, frame};
    use serde_json::{Value, json};
    use std::fs;

    #[test]
    fn codex_only_accepts_a_consistent_header_for_the_child() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("child.jsonl");
        let event = Codex
            .parse(
                Some("PostToolUse"),
                &json!({
                    "session_id":"main", "agent_id":"child", "tool_name":"read_file",
                    "transcript_path":path
                }),
            )
            .unwrap()
            .unwrap();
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
            let expected = match (parent, depth) {
                ("main", "1") => Some((None, true)),
                ("parent", "2") => Some((Some("parent".into()), false)),
                _ => None,
            };
            assert_eq!(Codex.resolve_lineage(&event), expected, "{header}");
        }
    }

    #[test]
    fn subagent_stop_uses_the_child_transcript_and_accepts_a_late_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sessions").join("child.jsonl");
        let mut event = Codex
            .parse(
                Some("SubagentStop"),
                &json!({
                    "session_id":"root", "agent_id":"child", "agent_transcript_path":path,
                    "transcript_path":tmp.path().join("sessions/root.jsonl")
                }),
            )
            .unwrap()
            .unwrap();
        assert!(event.is_subagent_end());
        assert_eq!(Codex.resolve_lineage(&event), None);
        // The child's log can appear between parsing and the base's lazy lookup.
        fs::create_dir(path.parent().unwrap()).unwrap();
        let header = json!({"type":"session_meta","payload":{"id":"child","source":{"subagent":{
            "thread_spawn":{"parent_thread_id":"parent","depth":2}
        }}}});
        fs::write(&path, header.to_string()).unwrap();
        let mut input = concat!(
            "{\"version\":1,\"ok\":true,\"lookup\":\"lineage\"}\n",
            "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"continue\",\"reason\":\"fix\"},\"ack\":true}\n",
            "{\"version\":1,\"ok\":true,\"confirmed\":false}\n"
        ).as_bytes();
        let mut wire = Vec::new();
        let mut output = Vec::new();
        let code = client::exchange(
            &Codex,
            Codex.name(),
            &event,
            &mut input,
            &mut wire,
            &mut output,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({"decision":"block","reason":"fix"})
        );
        let mut frames = wire.as_slice();
        let request: Value = frame::read_line(&mut frames, "request").unwrap();
        assert_eq!(request["event"]["session"], "root");
        assert_eq!(request["event"]["subagent"]["id"], "child");
        assert!(request["event"]["raw"].is_null());
        assert_eq!(request["wake_witness"], json!({"kind":"keep"}));
        assert_eq!(request["lookups"], json!(["lineage", "ended_tools"]));
        let answer: Value = frame::read_line(&mut frames, "answer").unwrap();
        assert_eq!(answer["result"]["parent"], "parent");
        let ack: Value = frame::read_line(&mut frames, "ack").unwrap();
        assert_eq!(ack, json!({"version":1,"written":true}));
        assert!(frames.is_empty() && input.is_empty());

        event.raw["transcript_path"] = json!(path);
        event.raw["agent_transcript_path"] = Value::Null;
        assert_eq!(Codex.resolve_lineage(&event), None);
        event.raw["agent_transcript_path"] = json!(path);
        event.subagent.as_mut().unwrap().id = Some("another-child".into());
        assert_eq!(Codex.resolve_lineage(&event), None);
    }
}
