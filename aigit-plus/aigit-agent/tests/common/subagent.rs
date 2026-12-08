//! Claude Code shaped payloads from a subagent: `agent_id` on the payload,
//! and the subagent's meta file next to the session's transcript, where
//! the adapter finds its superior.

use super::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::fs;

/// A subagent: its id and its superior (`None`: the main agent).
#[derive(Clone, Copy)]
pub struct Sub<'a> {
    pub id: &'a str,
    pub parent: Option<&'a str>,
}

impl Scene {
    /// `payload` as sent by the subagent `sub`.
    pub fn sent_by(&self, mut payload: Value, sub: Sub) -> Value {
        let session = payload["session_id"].as_str().unwrap().to_string();
        let transcripts = self.root.join("transcripts");
        let metas = transcripts.join(&session).join("subagents");
        fs::create_dir_all(&metas).unwrap();
        let depth = if sub.parent.is_some() { 2 } else { 1 };
        let meta = json!({"parentAgentId": sub.parent.unwrap_or(""), "spawnDepth": depth});
        fs::write(
            metas.join(format!("agent-{}.meta.json", sub.id)),
            meta.to_string(),
        )
        .unwrap();
        payload["transcript_path"] = json!(transcripts.join(format!("{session}.jsonl")));
        payload["agent_id"] = json!(sub.id);
        payload["agent_type"] = json!("general-purpose");
        payload
    }

    /// The subagent wrote `file` with the Edit tool.
    pub fn sub_edit(&self, dir: &str, session: &str, sub: Sub, file: &str, text: &str) -> Value {
        let path = self.write(dir, file, text);
        let payload = post_tool(&self.dir(dir), session, "Edit", json!({"file_path": path}));
        self.hook(&self.sent_by(payload, sub))
    }

    /// The subagent read `file`.
    pub fn sub_read(&self, dir: &str, session: &str, sub: Sub, file: &str) -> Value {
        let input = json!({"file_path": self.dir(dir).join(file)});
        let payload = post_tool(&self.dir(dir), session, "Read", input);
        self.hook(&self.sent_by(payload, sub))
    }

    /// SubagentStop: the subagent is done. `active`: it was already kept going.
    pub fn sub_stop(&self, dir: &str, session: &str, sub: Sub, active: bool) -> Value {
        let mut payload = base(&self.dir(dir), session, "SubagentStop");
        payload["stop_hook_active"] = json!(active);
        self.hook(&self.sent_by(payload, sub))
    }
}
