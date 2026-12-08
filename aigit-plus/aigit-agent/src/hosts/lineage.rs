use crate::contract::{Subagent, SubagentMoment};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

const LIMIT: u64 = 64 * 1024;

fn json(path: &Path, first_line: bool) -> Option<Value> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut reader = BufReader::new(file.take(LIMIT + 1));
    let mut bytes = Vec::new();
    if first_line {
        reader.read_until(b'\n', &mut bytes).ok()?;
    } else {
        reader.read_to_end(&mut bytes).ok()?;
    }
    (bytes.len() <= LIMIT as usize).then(|| serde_json::from_slice(&bytes).ok())?
}

pub(super) fn actor(id: String, kind: Option<String>, end: bool) -> Subagent {
    Subagent {
        id: Some(id),
        kind,
        parent: None,
        parent_is_root: false,
        moment: end.then_some(SubagentMoment::End),
    }
}

pub(super) fn claude(actor: &mut Subagent, payload: &Value) -> Option<()> {
    let id = actor.id.as_deref()?;
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    let transcript = Path::new(payload["transcript_path"].as_str()?);
    if transcript.extension()? != "jsonl"
        || transcript.file_stem()?.to_str()? != payload["session_id"].as_str()?
    {
        return None;
    }
    let meta = json(
        &transcript
            .with_extension("")
            .join("subagents")
            .join(format!("agent-{id}.meta.json")),
        false,
    )?;
    actor.parent = meta["parentAgentId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    actor.parent_is_root = actor.parent.is_none() && meta["spawnDepth"] == 1;
    Some(())
}

pub(super) fn codex(actor: &mut Subagent, payload: &Value, end: bool) -> Option<()> {
    let path = payload[if end {
        "agent_transcript_path"
    } else {
        "transcript_path"
    }]
    .as_str()?;
    let header = json(Path::new(path), true)?;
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
    let entries = directory
        .join(".system_generated/messages")
        .read_dir()
        .ok()?;
    for entry in entries.take(32) {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json")
            || path.file_name()? == "read.json"
            || !entry.file_type().ok()?.is_file()
        {
            continue;
        }
        let Some(msg) = json(&path, false) else {
            continue;
        };
        if msg["recipient"] != id
            || msg
                .pointer("/sourceMetadata/tool/toolCall/name")?
                .as_str()?
                != "invoke_subagent"
        {
            continue;
        }
        let parent = msg
            .pointer("/sourceMetadata/tool/conversationId")?
            .as_str()?;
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
