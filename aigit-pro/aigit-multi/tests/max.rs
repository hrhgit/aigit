//! 共享黑板和点对点消息分别经各自的多机事实插件传递。
mod common;

use common::{Cluster, MULTI, Machine, Out};
use serde_json::Value;
use std::path::Path;

fn link_plugins(machine: &Machine) {
    for (package, bin) in [
        ("aigit-board", "aigit-board"),
        ("aigit-message", "aigit-message"),
    ] {
        let binary = aigit_plugin_kit::testing::build_bin(Path::new(MULTI), package, bin);
        machine.inner.link_bin(binary, bin);
    }
}

fn run(machine: &Machine, name: &str, command: &[&str]) -> Out {
    let mut args = vec![name];
    args.extend_from_slice(command);
    args.push("--json");
    machine
        .inner
        .aigit_plain(machine.repo(), &args, &[("AIGIT_NO_RUNNER", "1")], None)
}

fn assert_ok(output: &Out) -> Value {
    assert_eq!(output.code, 0, "{} {}", output.out, output.err);
    assert_eq!(output.json["ok"], true, "{}", output.out);
    output.json.clone()
}

#[test]
fn background_sync_exchanges_new_history_in_both_directions() {
    let cluster = Cluster::new("max-session-history", &["first", "second"]);
    for (index, machine) in cluster.machines.iter().enumerate() {
        link_plugins(machine);
        machine.install_origin();
        assert_ok(&run(machine, "message", &["setup"]));
        let history = serde_json::json!({
            "ok": true, "errors": [],
            "sessions": [{
                "dir": machine.repo(), "agent": "codex", "session": format!("history-{index}"),
                "ended_at": 123,
                "title": if index == 0 { "History-1" } else { "Other title" }
            }]
        });
        let status = serde_json::json!({
            "ok": true, "dirs": [{
                "dir": machine.repo(), "agent": "codex", "session": format!("history-{index}"),
                "idle": 456
            }]
        });
        machine.inner.write_exec(
            &machine.inner.bin_dir.join("aigit-agent"),
            &format!(
                "#!/bin/sh\ncase \"$1\" in\nsessions) printf '%s\\n' '{}' ;;\nstatus) printf '%s\\n' '{}' ;;\nesac\n",
                history, status
            ),
        );
        machine.start_sync();
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if cluster.machines.iter().all(|machine| {
            let path = machine.repo().join(".git/aigit/message/state.json");
            let snapshot = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            snapshot.is_some_and(|state| {
                state["sessions"].as_object().is_some_and(|machines| {
                    (0..2).all(|index| {
                        machines.values().any(|snapshot| {
                            snapshot["sessions"].as_array().is_some_and(|sessions| {
                                sessions.iter().any(|session| {
                                    session["session"] == format!("history-{index}")
                                        && session["title"]
                                            == if index == 0 {
                                                "History-1"
                                            } else {
                                                "Other title"
                                            }
                                        && session["idle_since"] == 456
                                })
                            })
                        })
                    })
                })
            })
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "历史未双向同步");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let destination = &cluster.machines[1];
    let found = assert_ok(&run(
        destination,
        "message",
        &["sessions", "--search", "HISTORY-1"],
    ));
    let entries = found["sessions"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["session"], "history-0");
    assert_eq!(entries[0]["title"], "History-1");
    assert_eq!(entries[0]["local"], false);
    assert_eq!(entries[1]["session"], "history-1");
    cluster.stop_and_assert_clean();
}

#[test]
fn machines_share_board_values_and_direct_messages() {
    let cluster = Cluster::new("max-board-message", &["sender", "receiver"]);
    let sender = &cluster.machines[0];
    let receiver = &cluster.machines[1];
    link_plugins(sender);
    link_plugins(receiver);
    sender.install_origin();
    receiver.install_origin();

    for machine in [sender, receiver] {
        assert_ok(&run(machine, "board", &["setup"]));
        assert_ok(&run(machine, "message", &["setup"]));
    }

    let write = assert_ok(&run(sender, "board", &["write", "plan", "shared-v1"]));
    assert_eq!(write["key"], "plan");
    let first_id = write["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(write["change"]["parents"].as_array().unwrap().len(), 0);
    let write_again = assert_ok(&run(sender, "board", &["write", "plan", "shared-v2"]));
    assert_eq!(write_again["change"]["parents"][0], first_id);
    let read = assert_ok(&run(receiver, "board", &["read", "plan"]));
    assert_eq!(read["value"], "shared-v2");
    assert_eq!(read["fresh"], true);
    let history = assert_ok(&run(receiver, "board", &["log", "plan"]));
    assert_eq!(history["changes"].as_array().unwrap().len(), 2);
    assert_eq!(history["changes"][0]["value"], "shared-v2");
    let past = assert_ok(&run(receiver, "board", &["at", &first_id]));
    assert_eq!(past["board"]["plan"], "shared-v1");

    let restored = assert_ok(&run(receiver, "board", &["restore", &first_id]));
    assert_eq!(restored["restored"], first_id);
    assert_ne!(restored["change"]["id"], first_id);
    let current = assert_ok(&run(receiver, "board", &["read", "plan"]));
    assert_eq!(current["value"], "shared-v1");
    let full_history = assert_ok(&run(receiver, "board", &["log"]));
    assert_eq!(full_history["changes"].as_array().unwrap().len(), 3);

    let recipient = receiver.machine_id();
    let sent = assert_ok(&run(
        sender,
        "message",
        &["send", &recipient, "Please review the plan"],
    ));
    assert_eq!(sent["message"]["to_machine"], recipient);
    let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["body"], "Please review the plan");
    cluster.stop_and_assert_clean();
}

#[test]
fn message_inbox_uses_the_common_agent_tell_entrypoint() {
    let cluster = Cluster::new("max-message-tell", &["sender", "receiver"]);
    let sender = &cluster.machines[0];
    let receiver = &cluster.machines[1];
    link_plugins(sender);
    link_plugins(receiver);
    sender.install_origin();
    receiver.install_origin();
    for machine in [sender, receiver] {
        assert_ok(&run(machine, "message", &["setup"]));
    }

    let session = "session-b";
    let status = serde_json::json!({
        "ok": true,
        "installed": true,
        "dirs": [
            {"dir": receiver.repo(), "agent": "codex", "session": session, "session_ended": null, "idle": 123},
            {"dir": receiver.repo().join("elsewhere"), "agent": "claude", "session": session},
            {"dir": receiver.repo().join("busy"), "agent": "codex", "session": "busy"},
            {"dir": receiver.repo().join("closed"), "agent": "codex", "session": session, "session_ended": 456},
            {"dir": receiver.repo().join("empty"), "agent": "codex", "session": null}
        ],
        "alarms": [],
        "held": []
    });
    let tell = serde_json::json!({
        "ok": true,
        "dir": receiver.repo(),
        "key": "aigit-message",
        "todo": true,
        "waiting": true,
        "confirmed": false
    });
    let agent = receiver.inner.bin_dir.join("aigit-agent");
    receiver.inner.write_exec(
        &agent,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\nstatus) printf '%s\\n' '{}' ;;\ntell) printf '%s\\n' '{}' ;;\nesac\n",
            status, tell
        ),
    );

    let recipient = receiver.machine_id();
    let local = assert_ok(&run(
        receiver,
        "message",
        &["sessions", "--machine", &recipient],
    ));
    assert_eq!(local["sessions"].as_array().unwrap().len(), 3);
    let sessions = assert_ok(&run(
        sender,
        "message",
        &[
            "sessions",
            "--machine",
            &recipient,
            "--agent",
            "codex",
            "--search",
            "SESSION-B",
        ],
    ));
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(sessions["sessions"][0]["machine"], recipient);
    assert_eq!(sessions["sessions"][0]["agent"], "codex");
    assert_eq!(sessions["sessions"][0]["to_agent"], "codex/session-b");
    assert_eq!(sessions["sessions"][0]["idle_since"], 123);
    assert_eq!(sessions["sessions"][0]["local"], false);
    assert_ok(&run(
        sender,
        "message",
        &[
            "send",
            &recipient,
            "Please review the plan",
            "--to-agent",
            "codex",
            "--to-session",
            "session-b",
        ],
    ));
    let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
    let attempts = inbox["deliveries"][0]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["dir"], serde_json::json!(receiver.repo()));
    assert_eq!(attempts[0]["agent"], "codex");
    assert_eq!(attempts[0]["session"], session);
    assert_eq!(
        inbox["deliveries"][0]["attempts"][0]["outcome"]["status"],
        "delivered"
    );
    cluster.stop_and_assert_clean();
}
