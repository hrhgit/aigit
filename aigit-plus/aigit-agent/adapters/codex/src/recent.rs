//! Codex keeps `sessions/<date>/rollout-<time>-<session>.jsonl`, and moves
//! archived ones to `archived_sessions`.

use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    recent::{
        self, MarkerMatch, MarkerWindow, Said, Who, has_marker, millis, seconds, tail,
        unknown_session, unreadable,
    },
};
use aigit_plugin_kit::aigit::SessionRoute;
use serde_json::Value;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

pub(super) fn read(session: &str, last: usize) -> Result<Vec<Said>, LaunchError> {
    let log = tail(open(session)?).map_err(unreadable)?;
    Ok(recent::read(log, last, meaning))
}

pub(super) fn find_marker(
    session: &str,
    marker: &str,
    window: Option<MarkerWindow>,
) -> Result<MarkerMatch, LaunchError> {
    recent::find_marker(open(session)?, marker, delivered, |record| {
        window
            .as_ref()
            .is_some_and(|window| covers_turn(record, window))
    })
}

fn covers_turn(record: &Value, window: &MarkerWindow) -> bool {
    // Native queue entries, including idle wakes through tell, may outlive
    // this turn and only enter the transcript when consumed.
    let for_turn = match window.route {
        Some(SessionRoute::Steer) => window
            .turn
            .as_deref()
            .is_some_and(|turn| record["payload"]["turn_id"].as_str() == Some(turn)),
        Some(SessionRoute::NextTool) => true,
        _ => false,
    };
    for_turn
        && record["type"] == "event_msg"
        && matches!(
            record["payload"]["type"].as_str(),
            Some("task_complete" | "turn_aborted")
        )
        && window.covers(millis(&record["timestamp"]))
}

pub(super) fn open(session: &str) -> Result<File, LaunchError> {
    let home = super::history::resolve_home()
        .map_err(|message| LaunchError::new("session_unreadable", message))?;
    let name = format!("-{session}.jsonl");
    let path = ["sessions", "archived_sessions"]
        .into_iter()
        .filter(|_| is_session_uuid(session))
        .find_map(|dir| find(&home.join(dir), &name))
        .ok_or_else(|| unknown_session(session))?;
    File::open(path).map_err(unreadable)
}

fn delivered(record: &Value, marker: &str) -> bool {
    let payload = &record["payload"];
    let content = match (record["type"].as_str(), payload["type"].as_str()) {
        (Some("response_item"), Some("message"))
            if matches!(payload["role"].as_str(), Some("user" | "developer")) =>
        {
            &payload["content"]
        }
        (Some("event_msg"), Some("item_completed")) if payload["item"]["type"] == "UserMessage" => {
            &payload["item"]["content"]
        }
        _ => return false,
    };
    content
        .as_array()
        .into_iter()
        .flatten()
        .any(|part| has_marker(&part["text"], marker))
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(dir).ok()?.flatten().collect();
    // Date directories: the newest first.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.file_name()));
    entries.into_iter().find_map(|entry| {
        let kind = entry.file_type().ok()?;
        if kind.is_dir() {
            return find(&entry.path(), name);
        }
        let hit = entry.file_name().to_str()?.ends_with(name);
        (hit && kind.is_file()).then(|| entry.path())
    })
}

/// What the user typed comes from the `UserMessage` item; the raw message also
/// carries instructions the host added.
fn meaning(record: &Value) -> Vec<Said> {
    let at = seconds(&record["timestamp"]);
    let payload = &record["payload"];
    let said = match payload["type"].as_str() {
        Some("message") if payload["role"] == "assistant" => {
            Said::text(at, Who::Agent, &joined(&payload["content"]))
        }
        Some("custom_tool_call") => tool(at, payload, "input"),
        Some("function_call") => tool(at, payload, "arguments"),
        Some("item_completed") if payload["item"]["type"] == "UserMessage" => {
            Said::text(at, Who::User, &joined(&payload["item"]["content"]))
        }
        _ => None,
    };
    said.into_iter().collect()
}

fn tool(at: Option<i64>, payload: &Value, args: &str) -> Option<Said> {
    Said::tool(at, payload["name"].as_str()?, &payload[args])
}

fn joined(content: &Value) -> String {
    let parts = content.as_array().into_iter().flatten();
    let texts: Vec<_> = parts.filter_map(|part| part["text"].as_str()).collect();
    texts.join("\n")
}

#[test]
fn reads_what_the_user_typed_the_answer_and_tool_calls() {
    let log = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"rules"}]}}
{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"go"}]}}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"on it"}]}}
{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"ls"}}
{"type":"response_item","payload":{"type":"custom_tool_call_output","output":"files"}}
"#;
    let said = recent::read(log.as_bytes(), 9, meaning);
    let read: Vec<_> = said.iter().map(|s| (s.who, s.text.as_str())).collect();
    assert_eq!(
        read,
        [
            (Who::User, "go"),
            (Who::Agent, "on it"),
            (Who::Tool, "exec ls")
        ]
    );
}

#[test]
fn checks_the_pinned_steer_turn_and_keeps_queue_absence_unknown() {
    let marker = "[aigit-message:a:1]";
    let end_turn = r#"{"timestamp":"1970-01-01T00:00:08Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}"#;
    let mut window = MarkerWindow {
        after: 7500,
        route: Some(SessionRoute::Steer),
        turn: Some("t1".into()),
    };
    let scan = |log: &str, window: &MarkerWindow| {
        recent::find_marker(log.as_bytes(), marker, delivered, |row| {
            covers_turn(row, window)
        })
        .unwrap()
    };
    assert_eq!(scan(end_turn, &window), MarkerMatch::Missing);
    window.turn = Some("t2".into());
    assert_eq!(scan(end_turn, &window), MarkerMatch::Unknown);
    window.route = Some(SessionRoute::NextTool);
    assert_eq!(scan(end_turn, &window), MarkerMatch::Missing);
    window.route = Some(SessionRoute::Queue);
    assert_eq!(scan(end_turn, &window), MarkerMatch::Unknown);
    for role in ["user", "developer", "assistant"] {
        let line = serde_json::json!({
            "type":"response_item","payload":{"type":"message","role":role,"content":[{"text":marker}]}
        });
        let expected = if role == "assistant" {
            MarkerMatch::Unknown
        } else {
            MarkerMatch::Found
        };
        assert_eq!(scan(&line.to_string(), &window), expected);
    }
}
