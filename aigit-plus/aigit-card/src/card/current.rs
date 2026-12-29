//! 写工具只问有没有开着的卡。提示只存卡号，每次都读回卡片核对归属和状态。
//! 同名卡的先后、替换以及选择具体哪张卡，仍由 Cards::current 判断。
use super::{Card, Cards, read};
use aigit_plugin_kit::{fsutil, hash::sha256_hex};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn hint(root: &Path, owner: &str) -> PathBuf {
    root.join("current").join(sha256_hex(owner.as_bytes()))
}

impl Card {
    pub(crate) fn remember_current(&self, root: &Path) {
        let owner = self.agent.as_deref().unwrap_or(&self.dir);
        if owner.is_empty() || self.ephemeral || self.machine.is_some() || self.plan.on.is_some() {
            return;
        }
        let file = hint(root, owner);
        let matches = fs::read_to_string(&file).ok().as_ref() == Some(&self.id);
        if self.closed() {
            if matches {
                let _ = fs::remove_file(file);
            }
        } else if !matches {
            let _ = fsutil::write_atomic(&file, self.id.as_bytes(), false, false);
        }
    }
}

impl Cards {
    pub(crate) fn current_confirmed(root: &Path, agent: Option<&str>, dir: &str) -> bool {
        agent.into_iter().chain([dir]).any(|owner| {
            let Ok(id) = fs::read_to_string(hint(root, owner)) else {
                return false;
            };
            id.len() == 8
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && read(&root.join(format!("{id}.json")))
                    .is_ok_and(|card| !card.closed() && card.owns(agent, dir))
        })
    }
}
