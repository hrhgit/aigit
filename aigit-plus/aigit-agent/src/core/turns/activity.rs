//! Last activity can change without a new turn. Keep only the session names and
//! last hook times, keyed by the identity of the atomically replaced state file.
use super::store;
use aigit_plugin_kit::{
    fsutil,
    platform::{self, FileStamp},
};
use std::{collections::BTreeMap, fs, path::Path};

type Activity = Vec<(String, u64)>;
type Index = BTreeMap<String, (FileStamp, Activity)>;
type Hooks = BTreeMap<String, BTreeMap<String, u64>>;

fn activity(state: store::ReadResult) -> Activity {
    let store::ReadResult::Ok(state) = state else {
        return Vec::new();
    };
    state
        .session
        .roots()
        .filter_map(|root| {
            let host = root.host.as_deref()?;
            let id = root.id.as_deref()?;
            Some((format!("{host}/{id}"), root.last_hook))
        })
        .collect()
}

fn merge(hooks: &mut Hooks, entries: &Activity) {
    for (identity, at) in entries {
        let last = hooks
            .entry(store::key(identity))
            .or_default()
            .entry(identity.clone())
            .or_default();
        *last = (*last).max(*at);
    }
}

pub(super) fn last_hooks(data: &Path, dir: Option<&str>) -> Hooks {
    let mut hooks = Hooks::new();
    if let Some(dir) = dir {
        if let Ok(state) = store::read(data, dir) {
            merge(&mut hooks, &activity(state));
        }
        return hooks;
    }
    let path = store::home(data).join("turn-activity");
    let mut previous: Index = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut index = Index::new();
    let mut changed = false;
    for (key, file) in store::state_files(data) {
        let stamp = platform::file_stamp(&file);
        let entries = if let Some((old, entries)) = previous.remove(&key)
            && Some(old) == stamp
        {
            entries
        } else {
            changed = true;
            let Ok(state) = store::read_path(&file, None) else {
                continue;
            };
            activity(state)
        };
        merge(&mut hooks, &entries);
        if let Some(stamp) = stamp {
            index.insert(key, (stamp, entries));
        }
    }
    if (changed || !previous.is_empty())
        && let Ok(bytes) = serde_json::to_vec(&index)
    {
        let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
    }
    hooks
}
