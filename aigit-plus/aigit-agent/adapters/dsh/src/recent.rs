//! DSH keeps `sessions/<project>/<session>/`, with one log per format version.

use crate::sessions::{entries, home, latest_log};
use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    recent::{
        self, MarkerMatch, MarkerWindow, Said, Who, has_marker, tail, unknown_session, unreadable,
    },
};
use aigit_plugin_kit::aigit::SessionRoute;
use serde_json::Value;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(super) fn lookup(session: &str) -> Result<recent::Log, LaunchError> {
    let (path, compressed) = locate(session)?;
    Ok(recent::Log {
        path,
        read: if compressed {
            |file, last| recent::read(zstd::stream::read::Decoder::new(file)?, last, meaning)
        } else {
            |file, last| recent::read(tail(file)?, last, meaning)
        },
    })
}

pub(super) fn find_marker(
    session: &str,
    marker: &str,
    window: Option<MarkerWindow>,
) -> Result<MarkerMatch, LaunchError> {
    let (path, compressed) = locate(session)?;
    let file = File::open(path).map_err(unreadable)?;
    let covers = |record: &Value| {
        window
            .as_ref()
            .is_some_and(|window| covers_turn(record, window))
    };
    if compressed {
        let log = zstd::stream::read::Decoder::new(file).map_err(unreadable)?;
        recent::find_marker(log, marker, delivered, covers)
    } else {
        recent::find_marker(file, marker, delivered, covers)
    }
}

fn covers_turn(record: &Value, window: &MarkerWindow) -> bool {
    matches!(
        window.route,
        Some(SessionRoute::Tell | SessionRoute::NextTool)
    ) && record["type"] == "turn/end"
        && window.covers(record["time"].as_i64())
}

fn delivered(record: &Value, marker: &str) -> bool {
    let data = &record["data"];
    record["type"] == "user/message"
        && data["source"]["kind"] == "aigit"
        && data["content"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|part| part["type"] == "text" && has_marker(&part["text"], marker))
}

fn locate(session: &str) -> Result<(PathBuf, bool), LaunchError> {
    if !session
        .strip_prefix("session-")
        .is_some_and(is_session_uuid)
    {
        return Err(unknown_session(session));
    }
    let root = home().map_err(|message| LaunchError::new("session_unreadable", message))?;
    find(&root, session)
        .map_err(unreadable)?
        .ok_or_else(|| unknown_session(session))
}

fn find(root: &Path, session: &str) -> io::Result<Option<(PathBuf, bool)>> {
    for project in entries(&root.join("sessions"))?.into_iter().flatten() {
        if let Some(log) = latest_log(&project?.path().join(session))? {
            return Ok(Some(log));
        }
    }
    Ok(None)
}

/// Notes injected by the aigit plugin are not something the user said.
fn meaning(record: &Value) -> Vec<Said> {
    let (who, message) = match record["type"].as_str() {
        Some("user/message") => (Who::User, &record["data"]),
        Some("assistant/message") => (Who::Agent, &record["data"]["message"]),
        _ => return vec![],
    };
    if message["source"]["kind"] == "aigit" {
        return vec![];
    }
    let at = record["time"].as_i64().map(|ms| ms / 1000);
    let parts = message["content"].as_array().into_iter().flatten();
    parts
        .filter_map(|part| match part["type"].as_str()? {
            "text" => Said::text(at, who, part["text"].as_str()?),
            "tool-call" => Said::tool(at, part["name"].as_str()?, &part["arguments"]),
            _ => None,
        })
        .collect()
}

#[test]
fn reads_messages_and_tool_calls() {
    let log = r#"{"type":"user/message","time":5000,"data":{"content":[{"type":"text","text":"go"}],"source":{"kind":"user"}}}
{"type":"user/message","data":{"content":[{"type":"text","text":"note"}],"source":{"kind":"aigit"}}}
{"type":"assistant/message","data":{"message":{"content":[{"type":"text","text":"on it"},{"type":"tool-call","name":"bash","arguments":"{}"}]}}}
{"type":"tool/call","data":{"name":"bash"}}
"#;
    let said = recent::read(log.as_bytes(), 9, meaning).unwrap();
    let read: Vec<_> = said.iter().map(|s| (s.who, s.text.as_str())).collect();
    assert_eq!(
        read,
        [
            (Who::User, "go"),
            (Who::Agent, "on it"),
            (Who::Tool, "bash {}")
        ]
    );
    assert_eq!(said[0].at, Some(5));
}

#[test]
fn injected_input_counts_and_absence_needs_a_persisted_turn_end() {
    let marker = "[aigit-message:a:1]";
    let mut record = serde_json::json!({
        "type":"user/message","data":{"source":{"kind":"user"},"content":[{"type":"text","text":marker}]}
    });
    assert!(!delivered(&record, marker));
    record["data"]["source"]["kind"] = serde_json::json!("aigit");
    assert!(delivered(&record, marker));
    let window = MarkerWindow {
        after: 6500,
        route: Some(SessionRoute::Tell),
        turn: None,
    };
    assert!(!covers_turn(&record, &window));
    assert!(covers_turn(
        &serde_json::json!({"type":"turn/end","time":7000}),
        &window
    ));
}
