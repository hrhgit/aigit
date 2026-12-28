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

/// None means even one steer request would be incorrect. A null reply
/// simulates losing the connection after delivery.
fn exchange(status: &str, expected: Option<&str>, reply: Option<Value>) -> SteerOutcome {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let init = receive(&mut socket, "initialize");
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
            let Some(mut answer) = reply else {
                assert!(
                    socket.read().is_err(),
                    "idle or changed turn received a request"
                );
                return;
            };
            let steer = receive(&mut socket, "turn/steer");
            assert_eq!(
                steer["params"],
                json!({
                    "threadId":"s", "expectedTurnId":"current",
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
    let success = json!({"result":{"turnId":"current"}});
    assert_eq!(
        exchange("inProgress", None, Some(success)),
        SteerOutcome::Delivered {
            turn: "current".into()
        }
    );
    for reply in [Value::Null, json!({"result":{"turnId":"other"}})] {
        assert!(matches!(
            exchange("inProgress", Some("current"), Some(reply)),
            SteerOutcome::Uncertain { turn: Some(turn), .. } if turn == "current"
        ));
    }
    let rejected = json!({"error":{"code":-1,"message":"changed"}});
    assert!(
        matches!(exchange("inProgress", None, Some(rejected)), SteerOutcome::Failed {error, ..} if error == "steer_rejected")
    );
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
