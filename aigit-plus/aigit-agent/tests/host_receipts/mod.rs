//! Minimal standalone reproducers (with passing controls) for external v1
//! hook delivery, receipt, premise-change, and session-switch regressions.

mod delivery_gaps;
mod native_turn;
mod premise_change;
mod session_switch;
mod visitor;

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

pub(super) fn broken_stdout(
    scene: &crate::common::Scene,
    host: &str,
    event: &str,
    payload: &Value,
) {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = crate::common::hook_command(host, event);
    scene.env(&mut cmd);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Close stdout before writing stdin so the native reply fails to flush.
    drop(child.stdout.take());
    writeln!(child.stdin.take().unwrap(), "{payload}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(if matches!(host, "claude" | "codex") {
            "原生输出写入失败"
        } else {
            "stdout"
        }),
        "{out:?}"
    );
}
