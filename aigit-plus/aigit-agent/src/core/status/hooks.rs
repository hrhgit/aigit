//! A silent adapter never creates a DirState. Start from connected directories,
//! then compare the host's own activity with received sessions and turn logs.
use super::{DirReport, DirState, Place, dir_json};
use crate::core::{config_cache, turns};
use crate::extension;
use aigit_plugin_kit::center;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

// A new checkout can reuse an old path. Its persistent id is written once at
// connection. A sibling session's last hook says nothing about this session.
fn connected_at(dir: &str) -> Option<u64> {
    let place = Place::locate_at(Path::new(dir))?;
    let id = place.gitdir.join("aigit-dir-id").metadata().ok()?;
    let created = id.created().or_else(|_| id.modified()).ok()?;
    Some(created.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub(super) fn append(
    place: &Place,
    states: &[DirState],
    dir_status: Option<&Value>,
    entries: &mut Vec<DirReport>,
    now: u64,
) -> Result<(), String> {
    let registry = config_cache::read_local_hosts(&place.root)?;
    let Some(program) = registry.entry("codex") else {
        return Ok(());
    };
    let program = program.map_err(str::to_owned)?;
    let connected;
    let dirs = match dir_status {
        Some(view) => view,
        None => {
            connected = center::command_json(&place.root, &["dirs"]).map_err(|e| e.message)?;
            &connected
        }
    };
    let data = place.data();
    let since: BTreeMap<_, _> = dirs["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["dir"].as_str())
        .map(|dir| (dir, connected_at(dir).unwrap_or(0)))
        .collect();
    if since.is_empty() {
        return Ok(());
    }
    let seen: BTreeSet<_> = states
        .iter()
        .flat_map(|state| state.session.roots())
        .filter(|root| root.host.as_deref() == Some("codex"))
        .filter_map(|root| root.id.as_deref())
        .collect();
    let request = json!({"dirs":since, "received":seen});
    let reply = extension::session_activity(&place.root, "codex", program, &request)?;
    for row in reply["sessions"].as_array().unwrap() {
        let (Some(dir), Some(id), Some(at)) = (
            row["dir"].as_str(),
            row["session"].as_str(),
            row["updated_at"].as_u64(),
        ) else {
            continue;
        };
        if !since.contains_key(dir)
            || seen.contains(id)
            || turns::has_record(&data, &format!("codex/{id}"))
        {
            continue;
        }
        let action = match row["activity"].as_str() {
            Some("turn_complete") => "已结束一轮",
            Some("file_change") => "已修改文件",
            _ => continue,
        };
        let index = entries
            .iter()
            .position(|entry| entry.json["dir"] == dir)
            .unwrap_or_else(|| {
                entries.push(dir_json(
                    place,
                    &DirState::fresh(dir.into()),
                    None,
                    false,
                    None,
                    now,
                ));
                entries.len() - 1
            });
        entries[index].json["alarms"].as_array_mut().unwrap().push(json!({
            "kind":"missing_hooks", "agent":"codex", "session":id, "since":at,
            "activity":row["activity"],
            "text":format!("Codex 会话 {id} {action}，aigit 未收到该会话的任何 hook。运行 aigit setup --check --host codex 核对启动命令和信任状态，按提示修复后重开会话。")
        }));
    }
    Ok(())
}
