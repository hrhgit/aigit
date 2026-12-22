//! Publish a repository's session directory and read live delivery targets.

use crate::store;
use aigit_max_kit::AgentSession;
use aigit_plugin_kit::{Result, aigit, git::Git, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub fn refresh(git: &Git, start: &Path, machine: &str) -> Result<Vec<Value>> {
    let history = aigit::json(start, &["agent", "sessions", "--json"]);
    let (records, errors, unavailable) = match history {
        Some((true, reply)) if reply["ok"] == true => (
            entries(&reply["sessions"], |_| true),
            reply["errors"].as_array().cloned().unwrap_or_default(),
            false,
        ),
        _ => (
            Vec::new(),
            vec![json!({"error":"agent_history","message":"无法读取 aigit agent sessions"})],
            true,
        ),
    };
    let failed_hosts: BTreeSet<_> = errors.iter().filter_map(|e| e["agent"].as_str()).collect();
    let mut sessions = BTreeMap::new();
    for entry in records.into_iter().chain(live(start)) {
        sessions.insert(key(&entry), entry);
    }
    store::update(git, &mut |state| {
        if let Some(previous) = state.sessions.get(machine) {
            for entry in &previous.sessions {
                if unavailable || failed_hosts.contains(entry.agent.as_str()) {
                    sessions.entry(key(entry)).or_insert_with(|| entry.clone());
                }
            }
        }
        state.set_sessions(
            machine.to_owned(),
            sessions.values().cloned().collect(),
            now(),
        );
        Ok(())
    })?;
    Ok(errors)
}

fn key(entry: &AgentSession) -> (String, String, String) {
    (
        entry.agent.clone(),
        entry.session.clone(),
        entry.dir.clone(),
    )
}

pub fn live(start: &Path) -> Vec<AgentSession> {
    let Some((true, status)) = aigit::json(start, &["agent", "status", "--json"]) else {
        return Vec::new();
    };
    entries(&status["dirs"], |entry| entry["session_ended"].is_null())
}

fn entries(source: &Value, include: impl Fn(&Value) -> bool) -> Vec<AgentSession> {
    source
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| include(entry))
        .filter_map(|entry| {
            let session = entry["session"].as_str()?;
            let agent = entry["agent"].as_str()?;
            let dir = entry["dir"].as_str()?;
            if session.trim().is_empty() || agent.trim().is_empty() || dir.trim().is_empty() {
                return None;
            }
            Some(AgentSession {
                agent: agent.into(),
                session: session.into(),
                dir: dir.into(),
                idle_since: entry["idle_since"]
                    .as_i64()
                    .or_else(|| entry["idle"].as_i64()),
            })
        })
        .collect()
}
