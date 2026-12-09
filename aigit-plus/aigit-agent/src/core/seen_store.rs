//! Compact head-interned sidecar (`<key>.seen.json`) storing `session.seen`
//! (with per-agent LRU access order) and `writers_order` (LRU order for
//! `session.writers`), keeping `<key>.json` small for `status`, `hold`, and
//! `on-event` (M-10).
//!
//! 兼容过渡：旧版 `<key>.json` 若内联带了 `session.seen` 且尚无 `<key>.seen.json`，
//! 读状态时仍从 `DirState::session.seen` 接过来并在下次保存时迁到侧车文件。
//! 删除条件：确认不再需要读旧版内联 `seen` 状态文件后，把 `Session::seen` 改成
//! `#[serde(skip)]` 并删掉这里的迁移分支。

use super::state::Session;
use super::store::{rename_with_retry, temp_path};
use crate::platform;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SeenFile {
    /// Interned HEAD commit hashes referenced by `seen` indices.
    heads: Vec<String>,
    /// Per-agent ordered `(path, head_index)` pairs in LRU order (oldest first).
    seen: BTreeMap<String, Vec<(String, u32)>>,
    /// Write recency order for `session.writers` (oldest first).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    writers_order: Vec<String>,
}

/// Sidecar path beside `<key>.json`: `<key>.seen.json`.
pub fn sidecar_path(state_path: &Path) -> PathBuf {
    state_path.with_extension("seen.json")
}

/// Load `<key>.seen.json` into `session` if present; otherwise migrate any
/// legacy inline `session.seen` from `<key>.json` into in-memory LRU order.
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
        session.writers_order = file.writers_order;
        session.seen_dirty = false;
        return;
    }
    // 兼容过渡：旧版 `<key>.json` 内联的 `seen` 迁入侧车。
    migrate_inline(session);
}

/// For lock_light callers (`on-event`, `tell`, `hold`): do not read the sidecar,
/// but if a legacy `<key>.json` still carries inline `seen` without a sidecar
/// yet, mark it dirty so saving `<key>.json` migrates instead of dropping it.
pub fn check_legacy_inline(state_path: &Path, session: &mut Session) {
    if !session.seen.is_empty() && !sidecar_path(state_path).exists() {
        migrate_inline(session);
    } else {
        session.seen.clear();
        session.seen_dirty = false;
    }
}

fn migrate_inline(session: &mut Session) {
    if session.seen.is_empty() {
        return;
    }
    session.seen_order.clear();
    for (agent, map) in &session.seen {
        if !map.is_empty() {
            session
                .seen_order
                .insert(agent.clone(), map.keys().cloned().collect());
        }
    }
    session.seen_dirty = true;
}

/// Persist `<key>.seen.json` atomically when `session.seen_dirty` is set
/// (removing the sidecar if both `seen` and `writers_order` are empty).
pub fn save_if_dirty(state_path: &Path, session: &Session, durable: bool) -> Result<(), String> {
    if !session.seen_dirty {
        return Ok(());
    }
    let path = sidecar_path(state_path);
    let has_seen = session.seen.values().any(|m| !m.is_empty());
    if !has_seen && session.writers_order.is_empty() {
        remove(state_path);
        return Ok(());
    }
    let mut head_idx: HashMap<&str, u32> = HashMap::new();
    let mut file = SeenFile {
        writers_order: session.writers_order.clone(),
        ..SeenFile::default()
    };
    for (agent, map) in &session.seen {
        if map.is_empty() {
            continue;
        }
        let mut items = Vec::with_capacity(map.len());
        let mut emitted = std::collections::HashSet::with_capacity(map.len());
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
    let text = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
    let tmp = temp_path(&path);
    let mut out = platform::create_private_file(&tmp)
        .map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    let res = out
        .write_all(&text)
        .and_then(|()| if durable { out.sync_all() } else { Ok(()) });
    drop(out);
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", tmp.display()));
    }
    if let Err(e) = rename_with_retry(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", path.display()));
    }
    if durable && let Some(parent) = path.parent() {
        let _ = File::open(parent).and_then(|d| d.sync_all());
    }
    Ok(())
}

fn intern<'a>(heads: &mut Vec<String>, index: &mut HashMap<&'a str, u32>, head: &'a str) -> u32 {
    if let Some(&idx) = index.get(head) {
        return idx;
    }
    let idx = heads.len() as u32;
    heads.push(head.to_string());
    index.insert(head, idx);
    idx
}

/// Remove `<key>.seen.json` (best-effort; ignores `NotFound`).
pub fn remove(state_path: &Path) {
    let _ = fs::remove_file(sidecar_path(state_path));
}
