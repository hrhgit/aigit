//! Publish a repository's session directory and read live delivery targets.

use crate::{store, turns};
use aigit_max_kit::{AgentCapabilities, AgentSession, Directory, valid_agent_type};
use aigit_plugin_kit::aigit::SessionDelivery;
use aigit_plugin_kit::{Result, aigit, git::Git, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub fn refresh(git: &Git, start: &Path, machine: &str) -> Result<Vec<Value>> {
    let started_at = now();
    let (history, live, turns) = std::thread::scope(|scope| {
        let history = scope.spawn(|| aigit::json(start, &["agent", "sessions", "--json"]));
        let turns = scope.spawn(|| turns::recent(start, started_at));
        let live = live(start);
        (history.join().unwrap(), live, turns.join().unwrap())
    });
    let (records, mut errors, unavailable, capabilities, recent_batch) = match &history {
        Some((true, reply)) if reply["ok"] == true => (
            reply["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(entry)
                .collect(),
            reply["errors"].as_array().cloned().unwrap_or_default(),
            false,
            serde_json::from_value::<BTreeMap<String, AgentCapabilities>>(
                reply["capabilities"].clone(),
            )
            .unwrap_or_default(),
            reply["recent_batch"] == true,
        ),
        _ => (
            Vec::new(),
            vec![json!({"error":"agent_history","message":"无法读取 aigit agent sessions"})],
            true,
            BTreeMap::new(),
            false,
        ),
    };
    let activity =
        crate::recent::collect(start, git, machine, &live, turns.as_deref(), recent_batch)?;
    let default_agent = match git.config("aigit-message.defaultAgent")? {
        Some(agent) if !valid_agent_type(&agent) => {
            errors.push(
                json!({"error":"config","message":"aigit-message.defaultAgent 请只填 Agent 类型"}),
            );
            None
        }
        agent => agent,
    };
    let failed_hosts: BTreeSet<_> = errors.iter().filter_map(|e| e["agent"].as_str()).collect();
    store::update(git, &mut |state| {
        let seen_at = now();
        state.update_default_agent(machine, seen_at, default_agent.clone());
        if let Some(turns) = &turns {
            state.update_history(machine, seen_at, turns.clone());
        }
        if !activity.is_empty() {
            state.update_entries("activity", machine, seen_at, |entries| {
                for (address, snapshot) in &activity {
                    if entries
                        .get(address)
                        .is_none_or(|old| old["seen_at"].as_i64() <= snapshot["seen_at"].as_i64())
                    {
                        entries.insert(address.clone(), snapshot.clone());
                    }
                }
            });
        }
        state.update_capabilities(machine, seen_at, |previous| {
            if unavailable {
                return previous.clone();
            }
            let mut next = capabilities.clone();
            for (agent, old) in previous {
                if failed_hosts.contains(agent.as_str()) {
                    next.insert(agent.clone(), old.clone());
                }
            }
            next
        });
        state.update_sessions(machine, seen_at, |previous| {
            let retained = previous
                .iter()
                .filter(|entry| unavailable || failed_hosts.contains(entry.agent.as_str()));
            by_address(retained.chain(&records).chain(&live).cloned())
        });
        Ok(())
    })?;
    Ok(errors)
}

/// Delivery identifies a session by host and ID within one machine. The live
/// directory wins even if history used a different spelling or an old path.
fn by_address(entries: impl IntoIterator<Item = AgentSession>) -> Vec<AgentSession> {
    let mut sessions = BTreeMap::<_, AgentSession>::new();
    for mut entry in entries {
        let address = (entry.agent.clone(), entry.session.clone());
        if entry.title.is_none()
            && let Some(previous) = sessions.get_mut(&address)
        {
            entry.title = previous.title.take();
        }
        sessions.insert(address, entry);
    }
    sessions.into_values().collect()
}

/// Apply the same rule to snapshots already received from other machines.
pub fn directory(git: &Git) -> Result<Directory> {
    let mut state = store::read(git)?.directory();
    for snapshot in state.sessions.values_mut() {
        snapshot.sessions = by_address(std::mem::take(&mut snapshot.sessions));
    }
    Ok(state)
}

pub fn live(start: &Path) -> Vec<AgentSession> {
    live_rows(start, &["agent", "status", "--summary", "--json"])
        .into_iter()
        .filter(|row| row.get("session_ended").is_none_or(Value::is_null))
        .filter_map(|row| entry(&row))
        .collect()
}

fn live_rows(start: &Path, args: &[&str]) -> Vec<Value> {
    match aigit::json(start, args) {
        Some((true, status)) if status["ok"] == true => {
            status["dirs"].as_array().cloned().unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// An old idle observation, a saved session index, or a pending local note
/// cannot authorize a replay after a lost handoff.
pub fn retry_target(
    start: &Path,
    agent: &str,
    session: &str,
    dir: &str,
    key: &str,
    attempted_at: i64,
) -> Option<AgentSession> {
    let rows = live_rows(start, &["agent", "status", "--json"]);
    let mut matches = rows.iter().filter(|row| {
        row["agent"] == agent && row["session"] == session && row["session_ended"].is_null()
    });
    let row = matches.next()?;
    if matches.next().is_some()
        || row["dir"] != dir
        || row["idle_confirmed"] != true
        || row["idle"].as_i64().is_none_or(|idle| idle < attempted_at)
        || row["held"]
            .as_array()?
            .iter()
            .any(|note| note["from"] == "tell" && note["key"] == key)
    {
        return None;
    }
    entry(row)
}

/// Shared snapshots may be stale. Look up actual recipients locally.
pub fn direct(start: &Path) -> Vec<(AgentSession, SessionDelivery)> {
    let Some((true, reply)) = aigit::json(start, &["agent", "sessions", "--json"]) else {
        return Vec::new();
    };
    reply["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((entry(row)?, SessionDelivery::from_session(row)?)))
        .collect()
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

fn entry(entry: &Value) -> Option<AgentSession> {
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
}
