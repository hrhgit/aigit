use super::{assert_ok, run};
use crate::common::{Cluster, multi_bin};
use aigit_test_kit::build_bin;
use serde_json::Value;
use std::{fs, path::Path};

#[test]
fn native_sender_is_saved_and_received_with_a_reply_address() {
    let cluster = Cluster::new("max-sender-identity", &["sender", "receiver"]);
    let sender = &cluster.machines[0];
    let receiver = &cluster.machines[1];
    for machine in [sender, receiver] {
        let bin = build_bin(Path::new(multi_bin()), "aigit-message", "aigit-message");
        machine.inner.link_bin(bin, "aigit-message");
        machine.install_origin();
        assert_ok(&run(machine, "message", &["setup"]));
    }
    sender.inner.link_bin(
        build_bin(Path::new(multi_bin()), "aigit-agent", "aigit-agent"),
        "aigit-agent",
    );
    let adapter = build_bin(
        Path::new(multi_bin()),
        "aigit-host-codex",
        "aigit-agent-codex",
    );
    sender.inner.link_bin(&adapter, "aigit-agent-codex");
    sender
        .inner
        .config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
    let native = "019c0000-0000-7000-8000-000000000001";
    let native_address = format!("codex/{native}");
    let recipient = receiver.machine_id();
    let sender_id = sender.machine_id();
    let codex_home = sender.inner.root.join("codex");
    fs::create_dir(&codex_home).unwrap();
    let send = |extra: &[&str], env: &[(&str, &str)]| {
        let args = [
            &[
                "message",
                "send",
                "--wait",
                &recipient,
                "check",
                "--to-agent",
                "codex",
            ][..],
            extra,
        ]
        .concat();
        let env = [
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("CODEX_HOME", codex_home.to_str().unwrap()),
            ][..],
            env,
        ]
        .concat();
        assert_ok(&sender.inner.aigit_raw(sender.repo(), &args, &env, None))["message"].clone()
    };

    let sent = send(&[], &[("CODEX_THREAD_ID", native), ("AIGIT_AGENT", "")]);
    let id = sent["id"].as_str().unwrap();
    assert_eq!(sent["from_agent"], native_address);
    assert_eq!(sent["from_machine"], sender_id);
    assert_eq!(sent["to_agent"], "codex");
    assert_eq!(sent["to_session"], "@new:v1");
    let saved: Value =
        serde_json::from_slice(&fs::read(sender.data_dir().join("message/state.json")).unwrap())
            .unwrap();
    assert_eq!(saved["messages"][id], sent);
    let incoming = assert_ok(&run(receiver, "message", &["inbox"]));
    assert_eq!(incoming["messages"][0], sent);

    let reply = assert_ok(&run(
        receiver,
        "message",
        &[
            "send",
            &sender_id,
            "received",
            "--to-agent",
            &native_address,
        ],
    ));
    assert_eq!(reply["message"]["to_agent"], native_address);
    assert_eq!(reply["message"]["to_session"], Value::Null);
    let inbox = assert_ok(&run(
        sender,
        "message",
        &["inbox", "--agent", &native_address],
    ));
    assert_eq!(inbox["messages"][0], reply["message"]);

    let inherited = [
        ("CODEX_THREAD_ID", native),
        ("AIGIT_AGENT", "claude/provided"),
    ];
    assert_eq!(
        send(&["--from-agent", "dsh/picked"], &inherited)["from_agent"],
        "dsh/picked"
    );
    assert_eq!(send(&[], &inherited)["from_agent"], "claude/provided");
    assert!(send(&["--from-agent", ""], &inherited)["from_agent"].is_null());
    assert!(send(&[], &[("CODEX_THREAD_ID", ""), ("AIGIT_AGENT", "")])["from_agent"].is_null());
    cluster.stop_and_assert_clean();
}
