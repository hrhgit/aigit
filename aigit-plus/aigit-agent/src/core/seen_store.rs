//! Compact interned sidecar (`<key>.seen.json`) storing `session.seen`
//! (with per-agent LRU access order) and `session.writers` (with LRU write
//! order), keeping `<key>.json` small for `status`, `hold`, and `on-event`
//! (M-10).
//!
//! 兼容过渡：旧版 `<key>.json` 若内联带了 `session.seen` 或 `session.writers`，
//! 读状态时仍从 `DirState::session` 接过来并在下次保存时迁到侧车文件；旧版侧车
//! 文件里的 `writers_order` 也继续只读迁入。
//! 删除条件：确认不再需要读旧版内联 `seen`/`writers` 状态文件后，把
//! `Session::seen` 与 `Session::writers` 改成 `#[serde(skip)]` 并删掉这里的迁移分支。

use super::state::Session;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SeenFile {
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
    /// Legacy write recency order from pre-sidecar-writers files (read-only).
    #[serde(skip_serializing)]
    writers_order: Vec<String>,
}

/// Sidecar path beside `<key>.json`: `<key>.seen.json`.
pub fn sidecar_path(state_path: &Path) -> PathBuf {
    state_path.with_extension("seen.json")
}

/// Load `<key>.seen.json` into `session` if present; otherwise migrate any
/// legacy inline `session.seen` / `session.writers` from `<key>.json`.
pub fn load(state_path: &Path, session: &mut Session) {
    let path = sidecar_path(state_path);
    if let Ok(bytes) = fs::read(&path)
        && let Ok(file) = serde_json::from_slice::<SeenFile>(&bytes)
    {
        session.seen.clear();
        session.seen_order.clear();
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
        if !file.writers.is_empty() {
            session.writers.clear();
            session.writers_order.clear();
            for (rel, idx) in file.writers {
                let Some(agent) = file.agents.get(idx as usize) else {
                    continue;
                };
                if session.writers.insert(rel.clone(), agent.clone()).is_none() {
                    session.writers_order.push(rel);
                }
            }
            session.seen_dirty = false;
        } else if !session.writers.is_empty() {
            // 兼容过渡：旧版 `<key>.json` 仍内联 `writers`，而侧车只存了 `seen`/`writers_order`。
            session.writers_order = if !file.writers_order.is_empty() {
                file.writers_order
            } else {
                session.writers.keys().cloned().collect()
            };
            session.seen_dirty = true;
        } else {
            session.writers.clear();
            session.writers_order.clear();
            session.seen_dirty = false;
        }
        return;
    }
    // 兼容过渡：旧版 `<key>.json` 内联的 `seen`/`writers` 迁入侧车。
    migrate_inline(session);
}

/// For `lock_light` callers: skip reading `<key>.seen.json` on migrated files
/// (0 syscalls), but if a legacy `<key>.json` still carries inline `seen` or
/// `writers`, load + mark dirty once so saving `<key>.json` migrates cleanly.
pub fn check_legacy_inline(state_path: &Path, session: &mut Session) {
    if !session.seen.is_empty() || !session.writers.is_empty() {
        load(state_path, session);
    } else {
        session.seen_dirty = false;
    }
}

fn migrate_inline(session: &mut Session) {
    let mut dirty = false;
    if !session.seen.is_empty() {
        session.seen_order.clear();
        for (agent, map) in &session.seen {
            if !map.is_empty() {
                session
                    .seen_order
                    .insert(agent.clone(), map.keys().cloned().collect());
            }
        }
        dirty = true;
    }
    if !session.writers.is_empty() {
        session.writers_order = session.writers.keys().cloned().collect();
        dirty = true;
    }
    session.seen_dirty = dirty;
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
    if !has_seen && session.writers.is_empty() {
        remove(state_path);
        return Ok(());
    }
    let mut head_idx: HashMap<&str, u32> = HashMap::new();
    let mut agent_idx: HashMap<&str, u32> = HashMap::new();
    let mut file = SeenFile::default();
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

/// Remove `<key>.seen.json` (best-effort; ignores `NotFound`).
pub fn remove(state_path: &Path) {
    let _ = fs::remove_file(sidecar_path(state_path));
}
