//! `install` / `uninstall`：登记在 `aigit.preLand`（排在最后）和 `aigit.onEvent`。

use crate::{NAME, Result};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

fn plugin(git: &Git, args: &[&str]) -> Result<Value> {
    let run = crate::run::Runner::new(&git.common_dir);
    let mut full = vec!["plugin"];
    full.extend(args);
    full.push("--json");
    crate::machine::checked(run.aigit(&full))
}

/// 登记。`aigit.preLand` 里已经有、但不在最后时，挪到最后。
pub fn install(git: &Git) -> Result<Value> {
    let pre = git.config_all("aigit.preLand")?;
    let last = pre.last().map(|s| s.trim()) == Some(NAME);
    let mut changed = false;
    if pre.iter().any(|n| n.trim() == NAME) && !last {
        plugin(git, &["remove", NAME, "--pre-land"])?;
        changed = true;
    }
    let v = plugin(git, &["add", NAME, "--pre-land", "--on-event", "--status"])?;
    changed |= v["changed"] == true;
    Ok(json!({"ok": true, "installed": true, "changed": changed}))
}

pub fn uninstall(git: &Git) -> Result<Value> {
    let v = plugin(
        git,
        &["remove", NAME, "--pre-land", "--on-event", "--status"],
    )?;
    let _ = crate::daemon::stop(git);
    Ok(json!({"ok": true, "installed": false, "changed": v["changed"] == true}))
}
