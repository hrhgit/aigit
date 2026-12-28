//! DSH keeps `sessions/<project>/<session>/`, with one log per format version.

use crate::sessions::{entries, home, latest_log};
use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    recent::{self, Said, Who, tail, unknown_session, unreadable},
};
use serde_json::Value;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(super) fn read(session: &str, last: usize) -> Result<Vec<Said>, LaunchError> {
    if !session
        .strip_prefix("session-")
        .is_some_and(is_session_uuid)
    {
        return Err(unknown_session(session));
    }
    let root = home().map_err(|message| LaunchError::new("session_unreadable", message))?;
    let (log, compressed) = find(&root, session)
        .map_err(unreadable)?
        .ok_or_else(|| unknown_session(session))?;
    let file = File::open(log).map_err(unreadable)?;
    Ok(if compressed {
        let log = zstd::stream::read::Decoder::new(file).map_err(unreadable)?;
        recent::read(log, last, meaning)
    } else {
        recent::read(tail(file).map_err(unreadable)?, last, meaning)
    })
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
    let said = recent::read(log.as_bytes(), 9, meaning);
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
