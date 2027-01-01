//! Compact interned sidecar (`<key>.seen.json`) storing `session.seen`
//! (with per-agent LRU access order) and `session.writers` (with LRU write
//! order), keeping `<key>.json` small for `status`, `hold`, and `on-event`
//! (M-10).
//!
//! Each sidecar records `(session, session_gen)` matching the owning
//! [`Session`], and is written or removed *before* `<key>.json` is updated so
//! a crash or torn delete never attaches an older session's `seen`/`writers`
//! to a newer session (S-18, S-19). Non-`NotFound` IO errors propagate instead
//! of silently returning empty state (S-20).

use super::state::Session;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SeenFile {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    origins: Vec<super::origin::Origin>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    introduced: super::origin::Introduced,
    /// Session id owning this sidecar (`None` for standalone subagent dirs).
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    /// Monotonic generation matching `Session::session_gen` (S-18).
    #[serde(skip_serializing_if = "is_zero")]
    session_gen: u64,
    /// Interned HEAD commit hashes referenced by `seen` indices.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    heads: Vec<String>,
    /// Per-agent ordered `(path, head_index)` pairs in LRU order (oldest first).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    seen: BTreeMap<String, Vec<(String, u32)>>,
    /// Interned agent names referenced by `writers` indices (`""` = main agent).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    agents: Vec<String>,
    /// Ordered `(path, agent_index)` pairs in LRU write order (oldest first).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    writers: Vec<(String, u32)>,
    /// Path to the agent whose command it changed under (`Session::during`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    during: BTreeMap<String, String>,
}

/// Sidecar path beside `<key>.json`: `<key>.seen.json`.
pub fn sidecar_path(state_path: &Path) -> PathBuf {
    state_path.with_extension("seen.json")
}

/// Load `<key>.seen.json` into `session`.
///
/// Returns `Ok(true)` when the sidecar contained corrupt JSON and was discarded
/// (caller should set `state.recovered = true`), `Ok(false)` otherwise.
/// Non-`NotFound` IO errors return `Err` so transient read failures never
/// overwrite live sidecar data with empty state (S-20).
pub fn load(state_path: &Path, session: &mut Session) -> Result<bool, String> {
    let path = sidecar_path(state_path);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            session.reset_file_context(Vec::new(), false);
            return Ok(false);
        }
        Err(e) => return Err(format!("没能读 {}：{e}", path.display())),
    };
    let file = match serde_json::from_slice::<SeenFile>(&bytes) {
        Ok(file) => file,
        Err(_) => {
            session.reset_file_context(Vec::new(), true);
            return Ok(true);
        }
    };
    if &file.session != session.sidecar_id() || file.session_gen != session.session_gen {
        // S-18: stale sidecar from a different session or generation — ignore
        // it and schedule overwrite/removal on next save.
        session.reset_file_context(Vec::new(), true);
        return Ok(false);
    }
    apply_sidecar(file, session);
    Ok(false)
}

fn apply_sidecar(file: SeenFile, session: &mut Session) {
    session.reset_file_context(file.origins, false);
    session.introduced = file.introduced;
    session.during = file.during;
    for (agent, items) in file.seen {
        let mut map = BTreeMap::new();
        let mut order = Vec::with_capacity(items.len());
        for (rel, idx) in items {
            let Some(head) = file.heads.get(idx as usize) else {
                continue;
            };
            if map.insert(rel.clone(), head.clone()).is_none() {
                order.push(rel);
            }
        }
        if !map.is_empty() {
            session.seen.insert(agent.clone(), map);
            session.seen_order.insert(agent, order);
        }
    }
    for (rel, idx) in file.writers {
        let Some(agent) = file.agents.get(idx as usize) else {
            continue;
        };
        if session.writers.insert(rel.clone(), agent.clone()).is_none() {
            session.writers_order.push(rel);
        }
    }
}

/// Persist `<key>.seen.json` atomically when `session.seen_dirty` is set
/// (removing the sidecar if both `seen` and `writers` are empty).
pub fn save_if_dirty(
    state_path: &Path,
    session: &Session,
    sync_file: bool,
    sync_parent: bool,
) -> Result<(), String> {
    if !session.seen_dirty {
        return Ok(());
    }
    let path = sidecar_path(state_path);
    let has_seen = session.seen.values().any(|m| !m.is_empty());
    if !has_seen
        && session.writers.is_empty()
        && session.during.is_empty()
        && session.origins.is_empty()
        && session.introduced.is_empty()
    {
        return remove(state_path, sync_parent);
    }
    let mut head_idx: HashMap<&str, u32> = HashMap::new();
    let mut agent_idx: HashMap<&str, u32> = HashMap::new();
    let mut file = SeenFile {
        origins: session.origins.clone(),
        introduced: session.introduced.clone(),
        during: session.during.clone(),
        session: session.sidecar_id().clone(),
        session_gen: session.session_gen,
        ..SeenFile::default()
    };
    for (agent, map) in &session.seen {
        if map.is_empty() {
            continue;
        }
        let mut items = Vec::with_capacity(map.len());
        let mut emitted = HashSet::with_capacity(map.len());
        if let Some(order) = session.seen_order.get(agent) {
            for rel in order {
                if let Some(head) = map.get(rel)
                    && emitted.insert(rel.as_str())
                {
                    let idx = intern(&mut file.heads, &mut head_idx, head);
                    items.push((rel.clone(), idx));
                }
            }
        }
        for (rel, head) in map {
            if emitted.insert(rel.as_str()) {
                let idx = intern(&mut file.heads, &mut head_idx, head);
                items.push((rel.clone(), idx));
            }
        }
        if !items.is_empty() {
            file.seen.insert(agent.clone(), items);
        }
    }
    if !session.writers.is_empty() {
        let mut emitted = HashSet::with_capacity(session.writers.len());
        for rel in &session.writers_order {
            if let Some(agent) = session.writers.get(rel)
                && emitted.insert(rel.as_str())
            {
                let idx = intern(&mut file.agents, &mut agent_idx, agent);
                file.writers.push((rel.clone(), idx));
            }
        }
        for (rel, agent) in &session.writers {
            if emitted.insert(rel.as_str()) {
                let idx = intern(&mut file.agents, &mut agent_idx, agent);
                file.writers.push((rel.clone(), idx));
            }
        }
    }
    let text = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
    fsutil::write_private_atomic(&path, &text, sync_file, sync_parent)
        .map_err(|e| format!("没能写 {}：{e}", path.display()))
}

fn intern<'a>(table: &mut Vec<String>, index: &mut HashMap<&'a str, u32>, val: &'a str) -> u32 {
    if let Some(&idx) = index.get(val) {
        return idx;
    }
    let idx = table.len() as u32;
    table.push(val.to_string());
    index.insert(val, idx);
    idx
}

/// Remove `<key>.seen.json`, retrying briefly on transient Windows sharing
/// violations and syncing the parent directory when `sync_parent` is true.
/// Ignores `NotFound`; propagates all other IO errors (S-18).
pub fn remove(state_path: &Path, sync_parent: bool) -> Result<(), String> {
    let path = sidecar_path(state_path);
    fsutil::remove_file_with_retry(&path).map_err(|e| format!("没能删 {}：{e}", path.display()))?;
    if sync_parent
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fsutil::sync_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::state::DirState;
    use serde_json::json;

    #[test]
    fn reload_and_new_session_replace_file_context_and_preserve_their_save_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut state = DirState::fresh("/w");
        state.note_seen("a", "head", &["old".into()]);
        state.wrote("a", &["old".into()]);
        let session = &mut state.session;
        let file = json!({
            "session_gen": session.session_gen,
            "origins": [{"id":"source","local":true,"paths":{"new":"Added"}}],
            "heads": ["base"], "seen": {"b":[["new",0]]},
            "agents": ["b"], "writers": [["new",0]]
        });
        fs::write(sidecar_path(&path), serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(!load(&path, session).unwrap());
        assert!(session.has_origins && session.origins.len() == 1);
        assert_eq!(session.seen.len(), 1);
        assert_eq!(session.seen["b"]["new"], "base");
        assert_eq!(session.seen_order.len(), 1);
        assert_eq!(session.seen_order["b"], ["new"]);
        assert_eq!(session.writers.len(), 1);
        assert_eq!(session.writers["new"], "b");
        assert_eq!(session.writers_order, ["new"]);
        assert!(!session.seen_dirty);

        let mut missing = session.clone();
        assert!(!load(&dir.path().join("absent.json"), &mut missing).unwrap());
        assert!(!missing.seen_dirty);
        let mut stale = session.clone();
        stale.session_gen += 1;
        assert!(!load(&path, &mut stale).unwrap());
        assert!(stale.seen_dirty);
        let mut corrupt = session.clone();
        fs::write(sidecar_path(&path), b"{").unwrap();
        assert!(load(&path, &mut corrupt).unwrap());
        assert!(corrupt.seen_dirty);
        session.reset_session_generation();
        assert!(session.seen_dirty);
        for cleared in [&missing, &stale, &corrupt, &*session] {
            assert!(!cleared.has_origins && cleared.origins.is_empty());
            assert!(cleared.seen.is_empty() && cleared.seen_order.is_empty());
            assert!(cleared.writers.is_empty() && cleared.writers_order.is_empty());
        }
    }
}
