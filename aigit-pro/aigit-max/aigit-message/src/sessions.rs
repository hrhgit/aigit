//! Publish a repository's session directory and read live delivery targets.

use crate::store;
use aigit_max_kit::{AgentCapabilities, AgentSession};
use aigit_plugin_kit::{Result, aigit, git::Git, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub fn refresh(git: &Git, start: &Path, machine: &str) -> Result<Vec<Value>> {
    let history = aigit::json(start, &["agent", "sessions", "--json"]);
    let (records, errors, unavailable) = match &history {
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
    let capabilities: BTreeMap<String, AgentCapabilities> = match &history {
        Some((true, reply)) if reply["ok"] == true => {
            serde_json::from_value(reply["capabilities"].clone()).unwrap_or_default()
        }
        _ => BTreeMap::new(),
    };
    let failed_hosts: BTreeSet<_> = errors.iter().filter_map(|e| e["agent"].as_str()).collect();
    let mut sessions = BTreeMap::new();
    let mut titles = BTreeMap::new();
    for entry in records {
        if let Some(title) = &entry.title {
            titles.insert((entry.agent.clone(), entry.session.clone()), title.clone());
        }
        sessions.insert(key(&entry), entry);
    }
    for mut entry in live(start) {
        entry.title = titles
            .get(&(entry.agent.clone(), entry.session.clone()))
            .cloned()
            .or(entry.title);
        sessions.insert(key(&entry), entry);
    }
    store::update(git, &mut |state| {
        let mut capabilities = capabilities.clone();
        if let Some(previous) = state.capabilities.get(machine) {
            if unavailable {
                capabilities = previous.agents.clone();
            } else {
                for agent in &failed_hosts {
                    if let Some(old) = previous.agents.get(*agent) {
                        capabilities.insert((*agent).to_owned(), old.clone());
                    }
                }
            }
        }
        if let Some(previous) = state.sessions.get(machine) {
            for entry in &previous.sessions {
                if unavailable || failed_hosts.contains(entry.agent.as_str()) {
                    let collected = sessions.entry(key(entry)).or_insert_with(|| entry.clone());
                    if collected.title.is_none() {
                        collected.title.clone_from(&entry.title);
                    }
                }
            }
        }
        state.set_sessions_with_capabilities(
            machine.to_owned(),
            sessions.values().cloned().collect(),
            capabilities,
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

/// Shared snapshots may be stale. Look up actual recipients locally.
pub fn steerable(start: &Path) -> Vec<AgentSession> {
    let Some((true, reply)) = aigit::json(start, &["agent", "sessions", "--json"]) else {
        return Vec::new();
    };
    entries(&reply["sessions"], |entry| {
        entry["session_steer"] == true && entry["archived"] != true
    })
}

/// A title match outranks a match on addressing or directory metadata.
pub fn search_rank(entry: &AgentSession, machine: &str, query: Option<&str>) -> Option<u8> {
    let Some(query) = query else {
        return Some(u8::from(entry.title.is_none()));
    };
    if let Some(title) = &entry.title {
        let title = title.to_lowercase();
        if title == query {
            return Some(0);
        }
        if title.starts_with(query) {
            return Some(1);
        }
        if title.contains(query) {
            return Some(2);
        }
    }
    let details = format!("{machine} {}/{} {}", entry.agent, entry.session, entry.dir);
    details.to_lowercase().contains(query).then_some(3)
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
                title: entry["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned),
                idle_since: entry["idle_since"]
                    .as_i64()
                    .or_else(|| entry["idle"].as_i64()),
            })
        })
        .collect()
}
