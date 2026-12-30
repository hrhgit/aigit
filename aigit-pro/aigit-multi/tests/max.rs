//! 共享黑板和点对点消息分别经各自的多机事实插件传递。

use crate::common::{Cluster, Machine, Out, multi_bin};
use serde_json::Value;
use std::net::TcpListener;
use std::path::Path;
use std::thread::JoinHandle;
use tungstenite::Message;

mod identity;

fn request(socket: &mut tungstenite::WebSocket<std::net::TcpStream>) -> Value {
    let frame = socket.read().unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

fn app_server(listener: TcpListener, session: &str, body: &str) -> JoinHandle<()> {
    let session = session.to_owned();
    let body = body.to_owned();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        let initialize = request(&mut socket);
        assert_eq!(initialize["method"], "initialize");
        socket
            .send(Message::text(
                serde_json::json!({"id":initialize["id"],"result":{}}).to_string(),
            ))
            .unwrap();
        assert_eq!(request(&mut socket)["method"], "initialized");
        let turns = request(&mut socket);
        assert_eq!(turns["method"], "thread/turns/list");
        assert_eq!(turns["params"]["threadId"], session);
        socket
            .send(Message::text(
                serde_json::json!({
                    "id":turns["id"],
                    "result":{"data":[{"id":"current-turn","status":"inProgress"}]}
                })
                .to_string(),
            ))
            .unwrap();
        let stop = request(&mut socket);
        assert_eq!(stop["method"], "turn/interrupt");
        assert_eq!(
            stop["params"],
            serde_json::json!({"threadId":session,"turnId":"current-turn"})
        );
        socket
            .send(Message::text(
                serde_json::json!({"id":stop["id"],"result":{}}).to_string(),
            ))
            .unwrap();
        let check = request(&mut socket);
        assert_eq!(check["method"], "thread/turns/list");
        assert_eq!(check["params"], turns["params"]);
        socket.send(Message::text(serde_json::json!({"id":check["id"],"result":{"data":[{"id":"current-turn","status":"interrupted"}]}}).to_string())).unwrap();
        let terminals = request(&mut socket);
        assert_eq!(terminals["method"], "thread/backgroundTerminals/list");
        assert_eq!(terminals["params"]["threadId"], session);
        socket
            .send(Message::text(
                serde_json::json!({"id":terminals["id"],"result":{"data":[]}}).to_string(),
            ))
            .unwrap();
        let start = request(&mut socket);
        assert_eq!(start["method"], "turn/start");
        assert_eq!(start["params"]["threadId"], session);
        assert_eq!(start["params"]["input"][0]["text"], body);
        socket.send(Message::text(serde_json::json!({"id":start["id"],"result":{"turn":{"id":"new-turn","status":"inProgress"}}}).to_string())).unwrap();
    })
}

fn link_plugins(machine: &Machine) {
    for (package, bin) in [
        ("aigit-board", "aigit-board"),
        ("aigit-message", "aigit-message"),
    ] {
        let binary = aigit_test_kit::build_bin(Path::new(multi_bin()), package, bin);
        machine.inner.link_bin(binary, bin);
    }
}

fn run(machine: &Machine, name: &str, command: &[&str]) -> Out {
    let mut args = vec![name];
    args.extend_from_slice(command);
    // 这些用例在没有常驻同步服务的临时仓库里验证一次完整的交换。
    match command.first().copied() {
        Some("send" | "write" | "restore" | "delete") => args.push("--wait"),
        Some("sessions" | "status" | "inbox" | "read" | "log" | "list") => args.push("--refresh"),
        _ => {}
    }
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
            machine.inner.bin_dir.join("aigit-agent"),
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
    sender.config("aigit-message.defaultAgent", "claude");
    let refused = run(
        sender,
        "message",
        &["send", &recipient, "missing recipient"],
    );
    assert_ne!(refused.code, 0, "{refused:?}");
    assert_eq!(refused.json["error"], "to_agent_required");
    receiver.config("aigit-message.defaultAgent", "codex");
    assert_ok(&run(receiver, "message", &["sessions"]));
    let sent = assert_ok(&run(
        sender,
        "message",
        &["send", &recipient, "Please review the plan"],
    ));
    assert_eq!(sent["message"]["to_machine"], recipient);
    assert_eq!(sent["message"]["clock"], 1);
    assert_eq!(sent["message"]["to_agent"], "codex");
    assert_eq!(sent["message"]["to_session"], "@new:v1");
    let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["body"], "Please review the plan");
    let attempt = &inbox["deliveries"][0]["attempts"][0];
    assert_eq!(attempt["outcome"]["code"], "no_dispatcher", "{attempt}");
    let explicit = assert_ok(&run(
        sender,
        "message",
        &["send", "receiver", "check", "--to-agent", "demo"],
    ));
    assert_eq!(explicit["message"]["to_agent"], "demo");
    assert_eq!(explicit["message"]["to_session"], "@new:v1");
    receiver.config_unset("aigit-message.defaultAgent");
    assert_ok(&run(receiver, "message", &["sessions"]));
    let removed = run(
        sender,
        "message",
        &["send", &recipient, "no longer configured"],
    );
    assert_eq!(removed.json["error"], "to_agent_required", "{removed:?}");
    let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 2);
    cluster.stop_and_assert_clean();
}

#[test]
fn messages_resolve_machine_names_and_session_titles() {
    let cluster = Cluster::new("max-message-named-target", &["sender", "receiver"]);
    let sender = &cluster.machines[0];
    let receiver = &cluster.machines[1];
    for (index, machine) in [sender, receiver].into_iter().enumerate() {
        link_plugins(machine);
        machine.install_origin();
        let agent = machine.inner.bin_dir.join("aigit-agent");
        let title = if index == 0 {
            "Sender session"
        } else {
            "Remote communication test"
        };
        let history = serde_json::json!({
            "ok": true,
            "errors": [],
            "sessions": [{
                "dir": machine.repo().join("earlier-directory"),
                "agent": "codex",
                "session": "session-named",
                "ended_at": 123,
                "title": title
            }]
        });
        let status = serde_json::json!({
            "ok": true,
            "dirs": [{
                "dir": machine.repo(),
                "agent": "codex",
                "session": "session-named",
                "session_ended": null,
                "idle": 456
            }]
        });
        machine.inner.write_exec(
            &agent,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\nsessions) printf '%s\\n' '{}' ;;\nstatus) printf '%s\\n' '{}' ;;\nesac\n",
                history, status
            ),
        );
        assert_ok(&run(machine, "message", &["setup"]));
    }
    sender.run_once_ok();
    receiver.run_once_ok();
    sender.run_once_ok();

    let found = assert_ok(&run(
        sender,
        "message",
        &["sessions", "--search", "Remote communication test"],
    ));
    let records = found["sessions"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["dir"], receiver.repo().to_str().unwrap());
    assert_eq!(records[0]["idle_since"], 456);

    let receiver_id = receiver.machine_id();
    for machine in ["receiver", receiver_id.as_str()] {
        let filtered = assert_ok(&run(sender, "message", &["sessions", "--machine", machine]));
        let sessions = filtered["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{filtered}");
        assert_eq!(sessions[0]["machine"], receiver_id);
        assert_eq!(sessions[0]["title"], "Remote communication test");
    }

    let title = "Remote communication test";
    for args in [
        &["send", title, "title only"][..],
        &["send", "receiver", "by title", "--to-session", title][..],
        &[
            "send",
            &receiver_id,
            "by id",
            "--to-session",
            "session-named",
        ][..],
    ] {
        let missing = run(sender, "message", args);
        assert_eq!(missing.json["error"], "to_agent_required", "{missing:?}");
    }
    receiver.config("aigit-message.defaultAgent", "claude");
    assert_ok(&run(receiver, "message", &["sessions"]));
    let mismatch = run(sender, "message", &["send", title, "wrong agent"]);
    assert_eq!(mismatch.json["error"], "to_agent_required", "{mismatch:?}");
    let wrong_host = run(
        sender,
        "message",
        &[
            "send",
            &receiver_id,
            "wrong session",
            "--to-session",
            "session-named",
        ],
    );
    assert_eq!(
        wrong_host.json["error"], "to_agent_required",
        "{wrong_host:?}"
    );
    let explicit = assert_ok(&run(
        sender,
        "message",
        &["send", title, "override", "--to-agent", "codex"],
    ));
    assert_eq!(explicit["message"]["to_session"], "session-named");
    receiver.config("aigit-message.defaultAgent", "codex");
    assert_ok(&run(receiver, "message", &["sessions"]));
    let named = assert_ok(&run(
        sender,
        "message",
        &[
            "send",
            "receiver",
            "你好",
            "--to-session",
            "Remote communication test",
        ],
    ));
    assert_eq!(named["message"]["to_machine"], receiver.machine_id());
    assert_eq!(named["message"]["to_agent"], "codex");
    assert_eq!(named["message"]["to_session"], "session-named");

    let title_only = assert_ok(&run(
        sender,
        "message",
        &["send", "Remote communication test", "你好 again"],
    ));
    assert_eq!(title_only["message"]["to_machine"], receiver.machine_id());
    assert_eq!(title_only["message"]["to_agent"], "codex");
    assert_eq!(title_only["message"]["to_session"], "session-named");
    cluster.stop_and_assert_clean();
}

#[test]
fn only_the_addressed_machine_can_confirm_receipt() {
    let cluster = Cluster::new("max-receipt", &["sender", "native", "wsl"]);
    for machine in &cluster.machines {
        link_plugins(machine);
        machine.install_origin();
        assert_ok(&run(machine, "message", &["setup"]));
    }
    let [sender, native, wsl] = cluster.machines.as_slice() else {
        unreachable!()
    };
    let dest = native.machine_id();
    let sent = assert_ok(&run(
        sender,
        "message",
        &["send", &dest, "test", "--to-agent", "demo/s1"],
    ));
    let id = sent["message"]["id"].as_str().unwrap();
    let status = || assert_ok(&run(sender, "message", &["status", id]));
    wsl.run_once_ok();
    wsl.run_once_ok();
    let before = status();
    assert_eq!(before["fresh"], true);
    assert_eq!(before["status"], "unconfirmed");
    assert_eq!(before["to_machine"], dest);
    assert_eq!(before["to_session"], "s1");
    native.run_once_ok();
    native.run_once_ok();
    let after = status();
    assert_eq!(after["status"], "machine_received", "{after}");
    assert!(after["target_fact"].is_string());
    assert_ne!(before["target_fact"], after["target_fact"]);
    cluster.stop_and_assert_clean();
}

fn saved_thread(machine: &mut Machine, id: &str) {
    link_plugins(machine);
    machine.install_origin();
    for (package, bin) in [
        ("aigit-agent", "aigit-agent"),
        ("aigit-host-codex", "aigit-agent-codex"),
    ] {
        let binary = aigit_test_kit::build_bin(Path::new(multi_bin()), package, bin);
        machine.inner.link_bin(binary, bin);
    }
    let home = machine.inner.root.join("saved-threads");
    machine.inner.set_env("CODEX_HOME", home.to_str().unwrap());
    let old_dir = machine.inner.root.join("former-worktree");
    machine.config(
        "aigit-agent.host.codex.historyRoot",
        old_dir.to_str().unwrap(),
    );
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    let header = serde_json::json!({"type":"session_meta", "payload":{"cwd":old_dir, "id":id}});
    std::fs::write(home.join("sessions/thread.jsonl"), header.to_string()).unwrap();
    assert_ok(&run(machine, "message", &["setup"]));
}

fn install_queue_recorder(receiver: &Machine) {
    let executable = receiver
        .inner
        .bin_dir
        .join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    let mut compiler = std::process::Command::new("rustc");
    aigit_test_kit::isolate_test_env(&mut compiler);
    let source = aigit_test_kit::manifest_dir().join("tests/max/queue.rs");
    assert!(
        compiler
            .arg(source)
            .arg("-o")
            .arg(executable)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn saved_session_without_control_connection_queues_once_during_sync() {
    let mut cluster = Cluster::new("max-saved-session", &["sender", "receiver"]);
    let [sender, receiver] = cluster.machines.as_mut_slice() else {
        unreachable!()
    };
    link_plugins(sender);
    sender.install_origin();
    assert_ok(&run(sender, "message", &["setup"]));
    let session = "019f05d4-7bd4-7612-8e27-487bd87f0e43";
    install_queue_recorder(receiver);
    saved_thread(receiver, session);
    let dest = receiver.machine_id();
    let sent = assert_ok(&run(
        sender,
        "message",
        &[
            "send",
            &dest,
            "下一轮",
            "--to-agent",
            "codex",
            "--to-session",
            session,
        ],
    ));

    receiver.run_once_ok();
    let log = receiver.inner.root.join("saved-threads/queue.log");
    assert!(log.is_file(), "sync did not queue the message");
    receiver.run_once_ok();
    for _ in 0..2 {
        let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
        let attempt = &inbox["deliveries"][0]["attempts"][0];
        assert_eq!(attempt["outcome"]["status"], "queued", "{attempt}");
        assert_eq!(attempt["answer"]["queued"], true);
        assert_eq!(attempt["steer_error"], "server_unavailable");
    }
    let body = message_text(sender, &sent, "下一轮");
    let args = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        args,
        format!("queue\n--thread\n{session}\n--message\n{body}\n--resume\n")
    );
    cluster.stop_and_assert_clean();
}

#[test]
fn busy_session_without_control_reports_failure_instead_of_deferring() {
    let mut cluster = Cluster::new("max-busy-hook", &["sender", "receiver"]);
    let [sender, receiver] = cluster.machines.as_mut_slice() else {
        unreachable!()
    };
    link_plugins(sender);
    sender.install_origin();
    assert_ok(&run(sender, "message", &["setup"]));
    let session = "019f05d4-7bd4-7612-8e27-487bd87f0e44";
    saved_thread(receiver, session);
    install_queue_recorder(receiver);
    let dir = receiver.connect("busy");
    receiver.inner.link_bin(&receiver.inner.aigit, "aigit");
    let bin = |name: &str| {
        receiver
            .inner
            .bin_dir
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    };
    let adapter = bin("aigit-agent-codex");
    receiver.config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
    let hook = |name: &str| {
        let event = serde_json::json!({
            "cwd":dir, "session_id":session, "hook_event_name":name,
            "tool_name":"Bash", "tool_input":{"command":"pwd"}, "tool_response":"ok",
            "prompt":"start", "stop_hook_active":false
        });
        let out = receiver.inner.exec(
            &adapter,
            &dir,
            &["hook", name],
            &[
                ("AIGIT_AGENT_BIN", bin("aigit-agent").to_str().unwrap()),
                ("AIGIT_NO_RUNNER", "1"),
            ],
            Some(event.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        if out.out.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&out.out).unwrap()
        }
    };
    hook("UserPromptSubmit");
    let dest = receiver.machine_id();
    let text = "立即补充细节";
    assert_ok(&run(
        sender,
        "message",
        &[
            "send",
            &dest,
            text,
            "--to-agent",
            "codex",
            "--to-session",
            session,
        ],
    ));
    receiver.run_once_ok();
    let check = || {
        let inbox = assert_ok(&run(receiver, "message", &["inbox"]));
        let attempt = &inbox["deliveries"][0]["attempts"][0];
        assert_eq!(attempt["outcome"]["status"], "failed", "{attempt}");
        assert_eq!(attempt["outcome"]["code"], "server_unavailable");
        assert_eq!(attempt["dir"], serde_json::json!(dir));
    };
    check();
    assert!(hook("PostToolUse").is_null());
    hook("Stop");
    receiver.run_once_ok();
    check();
    assert!(hook("PostToolUse").is_null());
    assert!(hook("Stop").is_null());
    assert!(!receiver.inner.root.join("saved-threads/queue.log").exists());
    cluster.stop_and_assert_clean();
}

#[test]
fn direct_messages_interrupt_then_restart_during_sync_once_each_way() {
    let mut cluster = Cluster::new("max-direct-steer", &["first", "second"]);
    let ids = [
        "019f05d4-7bd4-7612-8e27-487bd87f0e41",
        "019f05d4-7bd4-7612-8e27-487bd87f0e42",
    ];
    let mut servers = Vec::new();
    for (machine, id) in cluster.machines.iter_mut().zip(ids) {
        saved_thread(machine, id);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        machine
            .inner
            .set_env("AIGIT_CODEX_APP_SERVER", format!("ws://{address}"));
        servers.push(Some(listener));
    }
    for (index, text) in ["ping", "pong"].into_iter().enumerate() {
        let sender = &cluster.machines[index];
        let receiver = &cluster.machines[1 - index];
        let target = ids[1 - index];
        let address = format!("codex/{target}");
        let dest = receiver.machine_id();
        let args = if index == 0 {
            vec![
                "send",
                &dest,
                text,
                "--to-agent",
                "codex",
                "--to-session",
                target,
            ]
        } else {
            vec!["send", &dest, text, "--to-agent", &address]
        };
        let sent = assert_ok(&run(sender, "message", &args));
        assert_eq!(sent["sync_after"], Value::Null);
        let body = message_text(sender, &sent, text);
        let server = app_server(servers[1 - index].take().unwrap(), target, &body);
        receiver.run_once_ok();
        server.join().unwrap();
        receiver.run_once_ok();
        let inbox = assert_ok(&run(receiver, "message", &["inbox", "--agent", &address]));
        assert_eq!(
            inbox["deliveries"][0]["attempts"][0]["outcome"]["status"],
            "steered"
        );
        assert_eq!(
            inbox["deliveries"][0]["attempts"][0]["answer"]["turn"],
            "new-turn"
        );
    }
    cluster.stop_and_assert_clean();
}

fn message_text(sender: &Machine, sent: &Value, text: &str) -> String {
    let id = sent["message"]["id"].as_str().unwrap();
    format!(
        "来自 {} 的跨机器消息：\n[aigit-message:{id}]\n{text}",
        sender.machine_id()
    )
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

#[test]
fn async_file_note_reaches_only_the_named_session_and_reports_back() {
    let cluster = Cluster::new("max-file-note", &["sender", "receiver"]);
    let [sender, receiver] = cluster.machines.as_slice() else {
        unreachable!()
    };
    for machine in [sender, receiver] {
        link_plugins(machine);
        machine.install_origin();
        assert_ok(&run(machine, "message", &["setup"]));
    }
    let status = serde_json::json!({"ok":true,"dirs":[{"dir":receiver.repo(),"agent":"demo","session":"s1"}]});
    receiver.inner.write_exec(receiver.inner.bin_dir.join("aigit-agent"),&format!(r#"#!/bin/sh
case "$1" in
status) echo '{status}' ;;
tell)
    test "$4 $5 $6 $7" = "--to s1 --paths-from -" || exit 42
    cat >> received-paths
    echo '{{"ok":true,"confirmed":false}}'
    ;;
recent)
    if test "$4" = --find; then
        echo '{{"ok":true,"agent":"demo","session":"s1","marker_match":"found"}}'
    else
        echo '{{"ok":true,"agent":"demo","session":"s1","recent":[{{"at":54,"who":"tool","text":"check"}}]}}'
    fi
    ;;
esac
"#));
    let cached = |machine: &Machine, args: &[&str]| {
        assert_ok(&machine.inner.aigit_plain(
            machine.repo(),
            args,
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        ))
    };
    assert_ok(&run(receiver, "message", &["sessions"]));
    sender.run_once_ok();
    let recipient = receiver.machine_id();
    let short = &recipient[..12];
    let recent = cached(
        sender,
        &["message", "recent", "demo", "s1", "--on", short, "--json"],
    );
    assert_eq!(recent["recent"][0]["text"], "check");
    let sent = cached(
        sender,
        &[
            "message",
            "send",
            short,
            "look here",
            "--to-agent",
            "demo/s1",
            "--path",
            "file with spaces.rs",
            "--json",
        ],
    );
    assert_eq!(sent["pending"], true);
    let id = sent["message"]["id"].as_str().unwrap();
    let inbox = || {
        cached(
            receiver,
            &["message", "inbox", "--agent", "demo/s1", "--json"],
        )
    };
    assert_eq!(inbox()["messages"], serde_json::json!([]));
    sender.run_once_ok();
    assert_eq!(inbox()["messages"], serde_json::json!([]));
    receiver.run_once_ok();
    assert_eq!(inbox()["messages"][0]["id"], id);
    assert_ok(&run(receiver, "message", &["inbox", "--agent", "demo/s1"]));
    receiver.run_once_ok();
    sender.run_once_ok();
    let receipt = cached(sender, &["message", "status", id, "--json"]);
    assert_eq!(receipt["fresh"], false);
    assert_eq!(receipt["status"], "machine_received");
    assert_eq!(
        receipt["deliveries"][0]["outcome"]["evidence"], "session_record",
        "{receipt}"
    );
    assert_eq!(
        receiver.inner.read(receiver.repo(), "received-paths"),
        "file with spaces.rs\n"
    );
    cluster.stop_and_assert_clean();
}
