use super::*;
use std::net::TcpListener;

fn receive(socket: &mut WebSocket<TcpStream>, method: &str) -> Value {
    let frame = socket.read().unwrap();
    let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(request["method"], method);
    request
}

fn send(socket: &mut WebSocket<TcpStream>, response: Value) {
    socket.send(Message::text(response.to_string())).unwrap();
}

/// None means the old turn must be left alone.
fn exchange(status: &str, expected: Option<&str>, reply: Option<(&str, Value)>) -> SteerOutcome {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let init = receive(&mut socket, "initialize");
            assert_eq!(init["params"]["capabilities"]["experimentalApi"], true);
            send(&mut socket, json!({"id":init["id"], "result":{}}));
            receive(&mut socket, "initialized");
            let list = receive(&mut socket, "thread/turns/list");
            assert_eq!(
                list["params"],
                json!({"threadId":"s", "limit":1,"sortDirection":"desc","itemsView":"notLoaded"})
            );
            send(&mut socket, json!({"method":"turn/started", "params":{}}));
            send(
                &mut socket,
                json!({"id":list["id"], "result":{"data":[{"id":"current", "status":status}]}}),
            );
            let Some((after, mut answer)) = reply else {
                assert!(
                    socket.read().is_err(),
                    "idle or changed turn received a request"
                );
                return;
            };
            let stop = receive(&mut socket, "turn/interrupt");
            assert_eq!(stop["params"], json!({"threadId":"s","turnId":"current"}));
            if after == "refused" {
                send(&mut socket, json!({"id":stop["id"],"error":{"code":-1}}));
                assert!(socket.read().is_err());
                return;
            }
            send(&mut socket, json!({"id":stop["id"],"result":{}}));
            let check = receive(&mut socket, "thread/turns/list");
            assert_eq!(check["params"], list["params"]);
            send(
                &mut socket,
                json!({"id":check["id"],"result":{"data":[{"id":"current","status":after}]}}),
            );
            if after != "interrupted" {
                assert!(socket.read().is_err(), "sent text before interruption");
                return;
            }
            let list = receive(&mut socket, "thread/backgroundTerminals/list");
            assert_eq!(list["params"]["threadId"], "s");
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rollout.jsonl");
            std::fs::write(&path, [
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"previous"}}"#,
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"current"}}"#,
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"running"}}"#,
            ].join("\n")).unwrap();
            send(&mut socket, json!({"id":list["id"],"result":{"data":[
                {"itemId":"previous","processId":"1"}, {"itemId":"running","processId":"2"}
            ]}}));
            let read = receive(&mut socket, "thread/read");
            assert_eq!(read["params"]["threadId"], "s");
            send(&mut socket, json!({"id":read["id"],"result":{"thread":{"id":"s","path":path}}}));
            let terminate = receive(&mut socket, "thread/backgroundTerminals/terminate");
            assert_eq!(terminate["params"], json!({"threadId":"s","processId":"2"}));
            let terminated = answer.get("terminated") != Some(&Value::Bool(false));
            send(&mut socket, json!({"id":terminate["id"],"result":{"terminated":terminated}}));
            if !terminated {
                assert!(socket.read().is_err());
                return;
            }
            let steer = receive(&mut socket, "turn/start");
            assert_eq!(
                steer["params"],
                json!({
                    "threadId":"s",
                    "input":[{"type":"text","text":"改一下\n第二行"}]
                })
            );
            if !answer.is_null() {
                answer["id"] = steer["id"].clone();
                send(&mut socket, answer);
            }
        });
        let call = WakeCall {
            session: "s",
            dir: Path::new("."),
            address: None,
            text: "改一下\n第二行",
        };
        steer_over(
            TcpStream::connect(addr).unwrap(),
            "ws://localhost/",
            &call,
            expected,
        )
    })
}

#[test]
fn targets_only_the_current_turn_and_checks_the_receipt() {
    let success = json!({"result":{"turn":{"id":"next","status":"inProgress"}}});
    assert_eq!(
        exchange("inProgress", None, Some(("interrupted", success))),
        SteerOutcome::Delivered {
            interrupted: "current".into(),
            turn: "next".into()
        }
    );
    for reply in [Value::Null, json!({"result":{"turn":{"id":"current"}}})] {
        assert!(matches!(
            exchange("inProgress", Some("current"), Some(("interrupted", reply))),
            SteerOutcome::Uncertain { turn: None, .. }
        ));
    }
    let rejected = json!({"error":{"code":-1,"message":"changed"}});
    assert!(
        matches!(exchange("inProgress", None, Some(("interrupted",rejected))), SteerOutcome::Failed {error, ..} if error == "start_rejected")
    );
}

#[test]
fn never_starts_a_turn_when_stop_failed_or_is_unconfirmed() {
    assert!(matches!(
        exchange("inProgress", None, Some(("interrupted", json!({"terminated":false})))),
        SteerOutcome::Failed { error, .. } if error == "interrupt_failed"
    ));
    for status in ["refused", "inProgress", "completed"] {
        assert!(matches!(
            exchange("inProgress", None, Some((status, Value::Null))),
            SteerOutcome::Failed { .. }
        ));
    }
}

#[test]
fn idle_and_stale_requests_never_send_the_text() {
    assert!(
        matches!(exchange("completed", None, None), SteerOutcome::Failed {error, ..} if error == "no_active_turn")
    );
    assert!(
        matches!(exchange("inProgress", Some("old"), None), SteerOutcome::Failed {error, ..} if error == "turn_changed")
    );
}
