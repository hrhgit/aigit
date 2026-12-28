//! Antigravity keeps `<app>/brain/<session>/.system_generated/logs/transcript.jsonl`.

use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    recent::{
        self, MarkerMatch, MarkerWindow, Said, Who, has_marker, millis, seconds, tail,
        unknown_session, unreadable,
    },
};
use aigit_plugin_kit::aigit::SessionRoute;
use serde_json::Value;
use std::fs::File;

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
    matches!(
        window.route,
        Some(SessionRoute::Tell | SessionRoute::NextTool)
    ) && record["type"] == "PLANNER_RESPONSE"
        && record["status"] == "DONE"
        && (record["tool_calls"].is_null()
            || record["tool_calls"].as_array().is_some_and(Vec::is_empty))
        && window.covers(millis(&record["created_at"]))
}

fn delivered(record: &Value, marker: &str) -> bool {
    matches!(
        record["type"].as_str(),
        Some("USER_INPUT" | "SYSTEM_MESSAGE")
    ) && has_marker(&record["content"], marker)
}

fn open(session: &str) -> Result<File, LaunchError> {
    let gemini = aigit_plugin_kit::platform::home_dir().map(|home| home.join(".gemini"));
    let path = ["antigravity-cli", "antigravity"]
        .into_iter()
        .filter(|_| is_session_uuid(session))
        .filter_map(|app| Some(gemini.as_ref()?.join(app).join("brain").join(session)))
        .map(|brain| brain.join(".system_generated/logs/transcript.jsonl"))
        .find(|path| path.is_file())
        .ok_or_else(|| unknown_session(session))?;
    File::open(path).map_err(unreadable)
}

fn meaning(record: &Value) -> Vec<Said> {
    let who = match record["type"].as_str() {
        Some("USER_INPUT") => Who::User,
        Some("PLANNER_RESPONSE") => Who::Agent,
        _ => return vec![],
    };
    let at = seconds(&record["created_at"]);
    let text = record["content"].as_str().unwrap_or_default();
    let calls = record["tool_calls"].as_array().into_iter().flatten();
    Said::text(at, who, text)
        .into_iter()
        .chain(calls.filter_map(|call| Said::tool(at, call["name"].as_str()?, &call["args"])))
        .collect()
}

#[test]
fn reads_messages_and_tool_calls() {
    let log = r#"{"type":"USER_INPUT","content":"go"}
{"type":"SYSTEM_MESSAGE","content":"note"}
{"type":"PLANNER_RESPONSE","content":"on it","tool_calls":[{"name":"run_command","args":{"c":"ls"}}]}
{"type":"GENERIC","source":"MODEL","content":"files"}
"#;
    let said = recent::read(log.as_bytes(), 9, meaning);
    let read: Vec<_> = said.iter().map(|s| (s.who, s.text.as_str())).collect();
    assert_eq!(
        read,
        [
            (Who::User, "go"),
            (Who::Agent, "on it"),
            (Who::Tool, r#"run_command {"c":"ls"}"#)
        ]
    );
}

#[test]
fn input_and_hook_context_count_as_delivery_after_a_finished_response() {
    let marker = "[aigit-message:a:1]";
    for kind in ["SYSTEM_MESSAGE", "USER_INPUT", "PLANNER_RESPONSE"] {
        let record = serde_json::json!({"type":kind,"content":format!("context\n{marker}\nbody")});
        assert_eq!(delivered(&record, marker), kind != "PLANNER_RESPONSE");
    }
    let response = serde_json::json!({
        "type":"PLANNER_RESPONSE","status":"DONE","created_at":"1970-01-01T00:00:07Z"
    });
    let mut window = MarkerWindow {
        after: 6500,
        route: Some(SessionRoute::Tell),
        turn: None,
    };
    assert!(covers_turn(&response, &window));
    window.after = 8000;
    assert!(!covers_turn(&response, &window));
}
