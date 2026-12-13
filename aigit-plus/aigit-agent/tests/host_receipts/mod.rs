//! Minimal standalone reproducers (with passing controls) for external v1
//! hook delivery, receipt, premise-change, and session-switch regressions.

mod delivery_gaps;
mod native_turn;
mod premise_change;
mod session_switch;

use crate::wire::Host;
use serde_json::{Value, json};
use std::process::Child;

/// Ensures a spawned `aigit-agent host hook` child is closed and reaped even
/// when a red reproducer panics mid-exchange.
pub(super) struct Guard(pub(super) Child);

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn edit_tool(host: &Host<'_>, id: &str, file: &str, body: &str) -> Value {
    let path = host.scene.write(host.dir, file, body);
    json!({
        "name": "edit",
        "id": id,
        "writes": [path],
        "reads": [],
        "looks": [],
        "command": null,
        "ok": true,
        "background": false
    })
}

pub(super) fn silent_after_edit(
    host: &Host<'_>,
    session: &str,
    id: &str,
    file: &str,
    body: &str,
) -> Value {
    let mut ev = host.request_for("after_tool", session);
    ev["replies"] = json!({});
    ev["event"]["tool"] = edit_tool(host, id, file, body);
    ev
}
