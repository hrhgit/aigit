//! Claude Code keeps `<config>/projects/<project>/<session>.jsonl`.

use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    recent::{
        self, MarkerMatch, MarkerWindow, Said, Who, has_marker, millis, seconds, tail,
        unknown_session, unreadable,
    },
};
use aigit_plugin_kit::aigit::SessionRoute;
use serde_json::Value;
use std::fs::{self, File};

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
    ) && record["isSidechain"] != true
        && record["type"] == "system"
        && (record["subtype"] == "turn_duration"
            || record["subtype"] == "stop_hook_summary" && record["preventedContinuation"] == false)
        && window.covers(millis(&record["timestamp"]))
}

fn open(session: &str) -> Result<File, LaunchError> {
    let path = super::config_dir()
        .filter(|_| is_session_uuid(session))
        .and_then(|dir| find_session_file(&dir, session))
        .ok_or_else(|| unknown_session(session))?;
    File::open(path).map_err(unreadable)
}

pub(super) fn find_session_file(
    config_dir: &std::path::Path,
    session: &str,
) -> Option<std::path::PathBuf> {
    fs::read_dir(config_dir.join("projects"))
        .ok()?
        .flatten()
        .map(|project| project.path().join(format!("{session}.jsonl")))
        .find(|path| path.is_file())
}

fn delivered(record: &Value, marker: &str) -> bool {
    if record["isSidechain"] == true {
        return false;
    }
    let matches = |text: &Value| has_marker(text, marker);
    let input_matches = |content: &Value| {
        matches(content)
            || content
                .as_array()
                .into_iter()
                .flatten()
                .any(|part| part["type"] == "text" && matches(&part["text"]))
    };
    match record["type"].as_str() {
        Some("user") => input_matches(&record["message"]["content"]),
        Some("attachment") => {
            let attachment = &record["attachment"];
            match attachment["type"].as_str() {
                Some("hook_additional_context") => attachment["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(matches),
                Some("hook_blocking_error") => matches(&attachment["blockingError"]),
                Some("queued_command") => input_matches(&attachment["prompt"]),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Subagent records and text the host added on its own are left out.
fn meaning(record: &Value) -> Vec<Said> {
    let who = match record["type"].as_str() {
        Some("user") => Who::User,
        Some("assistant") => Who::Agent,
        _ => return vec![],
    };
    if record["isSidechain"] == true || record["isMeta"] == true {
        return vec![];
    }
    let at = seconds(&record["timestamp"]);
    let content = &record["message"]["content"];
    if let Some(text) = content.as_str() {
        return Said::text(at, who, text).into_iter().collect();
    }
    let parts = content.as_array().into_iter().flatten();
    parts
        .filter_map(|part| match part["type"].as_str()? {
            "text" => Said::text(at, who, part["text"].as_str()?),
            "tool_use" => Said::tool(at, part["name"].as_str()?, &part["input"]),
            _ => None,
        })
        .collect()
}

#[test]
fn reads_text_and_tool_calls_but_not_results_or_subagents() {
    let log = r#"{"type":"user","timestamp":"1970-01-01T00:00:05Z","message":{"content":"go"}}
{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"x"},{"type":"text","text":"on it"},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"files"}]}}
{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"child"}]}}
"#;
    let said = recent::read(log.as_bytes(), 9, meaning);
    let read: Vec<_> = said.iter().map(|s| (s.who, s.text.as_str())).collect();
    assert_eq!(
        read,
        [
            (Who::User, "go"),
            (Who::Agent, "on it"),
            (Who::Tool, r#"Bash {"command":"ls"}"#)
        ]
    );
    assert_eq!(said[0].at, Some(5));
}

#[test]
fn hook_input_counts_and_a_continuing_stop_is_inconclusive() {
    let marker = "[aigit-message:a:1]";
    let mut record = serde_json::json!({
        "type":"attachment","attachment":{"type":"hook_additional_context","content":[marker]}
    });
    assert!(delivered(&record, marker));
    record["isSidechain"] = serde_json::json!(true);
    assert!(!delivered(&record, marker));
    let mut end = serde_json::json!({
        "type":"system","subtype":"stop_hook_summary","timestamp":"1970-01-01T00:00:07Z",
        "preventedContinuation":true
    });
    let window = MarkerWindow {
        after: 6500,
        route: Some(SessionRoute::Tell),
        turn: None,
    };
    assert!(!covers_turn(&end, &window));
    end["preventedContinuation"] = serde_json::json!(false);
    assert!(covers_turn(&end, &window));
}
