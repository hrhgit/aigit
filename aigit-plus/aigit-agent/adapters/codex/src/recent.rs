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
    collections::HashMap,
    fs::{self, File},
    path::PathBuf,
};

pub(super) fn lookup() -> recent::LogLookup {
    let mut files = Rollouts::default();
    Box::new(move |session| {
        Ok(recent::Log {
            path: files.find(session)?,
            read: |file, last| recent::read(tail(file)?, last, meaning),
        })
    })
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
    File::open(Rollouts::default().find(session)?).map_err(unreadable)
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

/// Pause the newest-first walk at each match. The next session can reuse
/// every file already passed, even if a missing session exhausted the walk.
#[derive(Default)]
struct Rollouts {
    roots: Option<std::array::IntoIter<PathBuf, 2>>,
    pending: Vec<fs::DirEntry>,
    seen: HashMap<String, PathBuf>,
}

impl Rollouts {
    fn find(&mut self, session: &str) -> Result<PathBuf, LaunchError> {
        if !is_session_uuid(session) {
            return Err(unknown_session(session));
        }
        if let Some(path) = self.seen.get(session) {
            return Ok(path.clone());
        }
        if self.roots.is_none() {
            let home = super::history::resolve_home()
                .map_err(|message| LaunchError::new("session_unreadable", message))?;
            self.roots = Some([home.join("sessions"), home.join("archived_sessions")].into_iter());
        }
        loop {
            let Some(entry) = self.pending.pop() else {
                let root = self
                    .roots
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or_else(|| unknown_session(session))?;
                self.visit(root);
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                self.visit(entry.path());
            } else if kind.is_file()
                && let Some(id) = entry.file_name().to_str().and_then(rollout_id)
            {
                let path = self
                    .seen
                    .entry(id.to_owned())
                    .or_insert_with(|| entry.path());
                if id == session {
                    return Ok(path.clone());
                }
            }
        }
    }

    fn visit(&mut self, dir: PathBuf) {
        if let Ok(entries) = fs::read_dir(dir) {
            let start = self.pending.len();
            self.pending.extend(entries.flatten());
            self.pending[start..].sort_by_cached_key(fs::DirEntry::file_name);
        }
    }
}

fn rollout_id(file: &str) -> Option<&str> {
    let stem = file.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(37)?..)?.strip_prefix('-')?;
    is_session_uuid(id).then_some(id)
}

#[test]
fn one_walk_prefers_newer_active_logs_and_reuses_seen_paths() {
    let temp = tempfile::tempdir().unwrap();
    let active = temp.path().join("sessions");
    let archive = temp.path().join("archived_sessions");
    let a = "e6a1402b-b6b5-4013-80d8-000000000001";
    let b = "e6a1402b-b6b5-4013-80d8-000000000002";
    let newer = active.join(format!("2027/rollout-{a}.jsonl"));
    let older = active.join(format!("2026/rollout-{a}.jsonl"));
    let archived = archive.join(format!("rollout-{b}.jsonl"));
    for path in [&newer, &older, &archived] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    let mut files = Rollouts {
        roots: Some([active, archive].into_iter()),
        ..Default::default()
    };
    assert_eq!(files.find(b).unwrap(), archived);
    assert_eq!(files.seen.get(a), Some(&newer));
    assert_eq!(files.find(a).unwrap(), newer);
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
    let said = recent::read(log.as_bytes(), 9, meaning).unwrap();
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
