//! Crash-recovery journal for `post-commit` branch moves (`mainhook.json`).
use crate::mirror::branch::{Advance, AdvanceOutcome, Who, advance};
use aigit_core::error::{Error, Result};
use aigit_core::store::Store;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;

const JOURNAL: &str = "mainhook.json";

#[derive(Serialize, Deserialize)]
pub(crate) struct PendingMove {
    pub branch: String,
    pub from: String,
    pub to: String,
}

pub(crate) fn save(store: &Store, move_: &PendingMove) -> Result<()> {
    let path = store.dir.join(JOURNAL);
    let tmp = store.dir.join(format!("{JOURNAL}.tmp"));
    let body = serde_json::to_string(move_)?;
    if let Err(e) = fs::write(&tmp, body).and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn clear(store: &Store) {
    let _ = fs::remove_file(store.dir.join(JOURNAL));
}

/// Complete a branch-ref move left unfinished if `main-hook` crashed or hit a
/// transient ref-lock error between `read-tree -m -u` and `update-ref`.
/// Caller holds `branch.lock`.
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
    match advance(
        store,
        Advance {
            branch: &pending.branch,
            from: &pending.from,
            to: &pending.to,
            checkout: None,
            who: Who::User,
            message: "aigit: main-hook",
            sync_seen: false,
            lock_held: true,
        },
    )? {
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere | AdvanceOutcome::Moved { .. } => {
            clear(store);
            Ok(())
        }
        AdvanceOutcome::Busy { detail } | AdvanceOutcome::Blocked { why: detail, .. } => {
            Err(Error::new(
                "git",
                format!("恢复主干分支 {} 失败：{detail}", pending.branch),
            ))
        }
    }
}
