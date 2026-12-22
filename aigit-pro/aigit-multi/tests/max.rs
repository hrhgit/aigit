//! 共享黑板和点对点消息经多机事实接口在两台机器间传递。
mod common;

use common::{Cluster, MULTI, Machine, Out};
use serde_json::Value;
use std::path::Path;

fn link_max(machine: &Machine) {
    let binary = aigit_plugin_kit::testing::build_bin(Path::new(MULTI), "aigit-max", "aigit-max");
    machine.inner.link_bin(binary, "aigit-max");
}

fn max(machine: &Machine, command: &[&str]) -> Out {
    let mut args = vec!["max"];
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
fn machines_share_board_values_and_direct_messages() {
    let cluster = Cluster::new("max-board-message", &["sender", "receiver"]);
    let sender = &cluster.machines[0];
    let receiver = &cluster.machines[1];
    link_max(sender);
    link_max(receiver);
    sender.install_origin();
    receiver.install_origin();

    assert_ok(&max(sender, &["setup"]));
    assert_ok(&max(receiver, &["setup"]));

    let write = assert_ok(&max(sender, &["board", "write", "plan", "shared-v1"]));
    assert_eq!(write["key"], "plan");
    let first_id = write["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(write["change"]["parents"].as_array().unwrap().len(), 0);
    let write_again = assert_ok(&max(sender, &["board", "write", "plan", "shared-v2"]));
    assert_eq!(write_again["change"]["parents"][0], first_id);
    let read = assert_ok(&max(receiver, &["board", "read", "plan"]));
    assert_eq!(read["value"], "shared-v2");
    assert_eq!(read["fresh"], true);
    let history = assert_ok(&max(receiver, &["board", "log", "plan"]));
    assert_eq!(history["changes"].as_array().unwrap().len(), 2);
    assert_eq!(history["changes"][0]["value"], "shared-v2");
    let past = assert_ok(&max(receiver, &["board", "at", &first_id]));
    assert_eq!(past["board"]["plan"], "shared-v1");

    let restored = assert_ok(&max(receiver, &["board", "restore", &first_id]));
    assert_eq!(restored["restored"], first_id);
    assert_ne!(restored["change"]["id"], first_id);
    let current = assert_ok(&max(receiver, &["board", "read", "plan"]));
    assert_eq!(current["value"], "shared-v1");
    let full_history = assert_ok(&max(receiver, &["board", "log"]));
    assert_eq!(full_history["changes"].as_array().unwrap().len(), 3);

    let recipient = receiver.machine_id();
    let sent = assert_ok(&max(
        sender,
        &["message", "send", &recipient, "Please review the plan"],
    ));
    assert_eq!(sent["message"]["to_machine"], recipient);
    let inbox = assert_ok(&max(receiver, &["message", "inbox"]));
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["body"], "Please review the plan");
    cluster.stop_and_assert_clean();
}
