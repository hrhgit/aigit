use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;

fn agent_dsh_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent-dsh")
}

fn wake_request(address: &str) -> Value {
    json!({
        "version": 1,
        "id": "dsh",
        "session": "session-1",
        "dir": std::env::current_dir().unwrap(),
        "address": address,
        "text": "please continue",
    })
}

fn run_wake(request: Value) -> Value {
    let mut child = Command::new(agent_dsh_bin())
        .arg("wake")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{request}\n").as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn endpoint(listener: &TcpListener) -> String {
    serde_json::json!({
        "port": listener.local_addr().unwrap().port(),
        "token": "wake-secret",
    })
    .to_string()
}

#[test]
fn wake_cli_emits_v1_delivered_receipt_after_local_bridge_ack() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = endpoint(&listener);
    let bridge = thread::spawn(move || {
        let (mut stream, peer) = listener.accept().unwrap();
        assert!(peer.ip().is_loopback());
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["token"], "wake-secret");
        assert_eq!(request["session"], "session-1");
        assert_eq!(request["text"], "please continue");
        stream.write_all(b"{\"ok\":true}\n").unwrap();
    });

    let receipt = run_wake(wake_request(&address));
    assert_eq!(receipt["version"], 1);
    assert_eq!(receipt["id"], "dsh");
    assert_eq!(receipt["outcome"], "delivered");
    assert_eq!(receipt["message"], "");
    bridge.join().unwrap();
}

#[test]
fn wake_cli_maps_refusal_and_uncertain_delivery_to_distinct_receipts() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = endpoint(&listener);
    let bridge = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        stream
            .write_all(b"{\"ok\":false,\"why\":\"busy\"}\n")
            .unwrap();
    });
    let refused = run_wake(wake_request(&address));
    assert_eq!(refused["outcome"], "failed");
    assert_eq!(refused["message"], "dsh 拒绝了叫醒请求：busy");
    bridge.join().unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = endpoint(&listener);
    let bridge = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        // Close without a receipt after accepting the request.
    });
    let uncertain = run_wake(wake_request(&address));
    assert_eq!(uncertain["outcome"], "uncertain");
    assert!(
        uncertain["message"]
            .as_str()
            .unwrap()
            .contains("没有返回结果")
    );
    bridge.join().unwrap();
}
