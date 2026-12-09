//! Crash-recovery journal for `post-commit` branch moves (`mainhook.json`).
//! Leaf module: has no dependency on `mirror` or `workdir`.
use aigit_core::error::Result;
use aigit_core::store::Store;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;

const JOURNAL: &str = "mainhook.json";

#[derive(Serialize, Deserialize)]
pub(super) struct PendingMove {
    pub branch: String,
    pub from: String,
    pub to: String,
}

pub(super) fn save(store: &Store, move_: &PendingMove) -> Result<()> {
    let path = store.dir.join(JOURNAL);
    let tmp = store.dir.join(format!("{JOURNAL}.tmp"));
    let body = serde_json::to_string(move_)?;
    if let Err(e) = fs::write(&tmp, body).and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub(super) fn clear(store: &Store) {
    let _ = fs::remove_file(store.dir.join(JOURNAL));
}

/// Complete a branch-ref move left unfinished if `main-hook` crashed or hit a
/// transient ref-lock error between `read-tree -m -u` and `update-ref`.
pub(crate) fn recover(store: &Store) -> Result<()> {
    let path = store.dir.join(JOURNAL);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let Ok(pending) = serde_json::from_str::<PendingMove>(&text) else {
        clear(store);
        return Ok(());
    };
    if store.git.ref_commit(&pending.branch)?.as_deref() == Some(pending.from.as_str()) {
        store
            .git
            .update_ref_msg(
                &pending.branch,
                &pending.to,
                Some(&pending.from),
                Some("aigit: main-hook"),
            )
            .map_err(|e| {
                let detail = e.data["detail"].as_str().unwrap_or(e.message.as_str());
                aigit_core::Error::new(
                    "git",
                    format!("恢复主干分支 {} 失败：{detail}", pending.branch),
                )
            })?;
    }
    clear(store);
    Ok(())
}
