use super::{REF, TestRepo, Trio, Value, claim, json, relay, show, sync};

const GOLDEN: &str = include_str!("../../../../formal/delivery-golden.json");

fn site<'a>(trio: &'a Trio, id: &Value) -> &'a TestRepo {
    match id.as_u64().unwrap() {
        1 => &trio.b,
        2 => &trio.c,
        other => panic!("unknown site {other}"),
    }
}

fn replay_offer(trio: &Trio) {
    let (source, target) = (&trio.b, &trio.c);
    let from = source.aigit(&source.repo, &["status"])["machine"].clone();
    let blob = source.git(&source.repo, &["rev-parse", REF]);
    let request = json!({
        "protocol": 1, "op": "receive",
        "machine": target.aigit(&target.repo, &["status"])["machine"],
        "sources": { (from.as_str().unwrap()): blob }
    });
    let out = target.aigit_raw(
        &target.repo,
        &["card", "multi-facts"],
        &[],
        Some(request.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["result"]["peer_errors"], json!([]), "{out:?}");
}

fn check_card(trio: &Trio, id: &str, row: &Value, tokens: &[String]) {
    let card = show(site(trio, &row["site"]), id);
    assert_eq!(card["state"], row["state"], "{row}: {card}");
    assert_eq!(card["generation"], row["generation"], "{row}: {card}");
    let expected = row["execution"].as_u64().map(|n| &tokens[n as usize - 1]);
    assert_eq!(card["execution"], json!(expected), "{row}: {card}");
    let result = row["result"].as_u64().map(|n| format!("run-{n}"));
    assert_eq!(card["result"], json!(result), "{row}: {card}");
}

#[test]
fn delivery_golden() {
    let traces: Value = serde_json::from_str(GOLDEN).unwrap();
    let rows = traces["dispatch"].as_array().unwrap();
    assert!(!rows.is_empty());
    let trio = Trio::new("delivery-golden", &[], true);
    let (b, c) = (&trio.b, &trio.c);
    let id = trio.dispatch_to_beta("执行号、换机指令与重复交接");
    let mut tokens = Vec::<String>::new();
    let mut queued = None;
    for row in rows {
        let worker = site(&trio, &row["from"]);
        let dir = &worker.repo;
        let token = row["token"].as_u64().unwrap();
        match row["op"].as_str().unwrap() {
            "claim" | "restart" => {
                let out = if token == 0 {
                    claim(worker, &id, dir)
                } else {
                    // Same directory and instruction, only the execution ID changes.
                    let before = show(worker, &id);
                    assert_eq!(before["execution"], tokens[token as usize - 1]);
                    let rev = before["dispatch_revision"].as_str().unwrap();
                    let args = [
                        "card",
                        "start",
                        &id,
                        "--dir",
                        dir.to_str().unwrap(),
                        "--expect",
                        rev,
                    ];
                    worker.aigit_raw(dir, &args, &[], None)
                };
                assert_eq!(row["changed"], out.code == 0, "{row}: {out:?}");
                if out.code == 0 {
                    let execution = out.json["card"]["execution"].as_str().unwrap().to_owned();
                    assert!(!tokens.contains(&execution));
                    tokens.push(execution);
                } else {
                    assert_eq!(out.json["error"], "not_queued", "{out:?}");
                }
            }
            "result" => {
                let out = worker.aigit_raw(
                    dir,
                    &["card", "done", &id, "--result", &format!("run-{token}")],
                    &[("AIGIT_CARD_EXECUTION", &tokens[token as usize - 1])],
                    None,
                );
                assert_eq!(row["changed"], out.code == 0, "{row}: {out:?}");
                if out.code != 0 {
                    assert_eq!(out.json["error"], "changed", "{out:?}");
                }
            }
            "stop" => {
                worker.aigit(dir, &["card", "stop", &id]);
            }
            "resume" => {
                worker.aigit(dir, &["card", "continue", &id, "--say", "new order"]);
            }
            "queue" => {
                sync(b);
                sync(c);
                let sent = c.aigit(&c.repo, &["card", "move", &id, "--on", "gamma"]);
                queued = Some(sent["request"].as_str().unwrap().to_owned());
            }
            "sync" => {
                relay(c, b, c);
                let key = queued.take().unwrap();
                if row["changed"] == false {
                    let op = &show(c, &id)["operations"][&key];
                    assert_eq!(op["response"]["error"], "changed", "{op}");
                }
            }
            "replay" => replay_offer(&trio),
            "move_back" => {
                // Let beta observe gamma's acceptance before it becomes the target again.
                sync(c);
                sync(b);
                c.aigit(&c.repo, &["card", "move", &id, "--on", "beta"]);
                sync(c);
                sync(b);
            }
            op => panic!("unknown dispatch operation {op}"),
        }
        check_card(&trio, &id, row, &tokens);
    }
}
