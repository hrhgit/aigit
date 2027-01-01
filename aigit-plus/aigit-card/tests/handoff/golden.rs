use super::{REF, TestRepo, Trio, Value, claim, fs, json, refresh, relay, show, sync};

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

fn stop_answer(repo: &TestRepo, sent: &Value) -> Value {
    let raw = repo.git(&repo.repo, &["cat-file", "blob", REF]);
    let snapshot: Value = serde_json::from_str(&raw).unwrap();
    snapshot["relay"]["answers"][sent["request"].as_str().unwrap()].clone()
}

#[test]
fn delivery_golden_old_result() {
    let traces: Value = serde_json::from_str(GOLDEN).unwrap();
    let rows = traces["relay"].as_array().unwrap();
    assert!(!rows.is_empty());
    let trio = Trio::new("delivery-golden-old-result", &[], true);
    let (b, c) = (&trio.b, &trio.c);
    let id = trio.dispatch_to_beta("换机后旧执行者补写结果");
    let first = claim(b, &id, &b.repo);
    let old = first.json["card"]["execution"].as_str().unwrap();
    b.write(&b.repo, "draft.txt", "from beta");
    b.aigit(&b.repo, &["card", "move", &id, "--on", "gamma"]);
    sync(b);
    sync(c);
    let next = claim(c, &id, &c.repo);
    let current = next.json["card"]["execution"].as_str().unwrap();
    assert_ne!(old, current);
    assert_eq!(
        fs::read_to_string(c.repo.join("draft.txt")).unwrap(),
        "from beta"
    );
    assert!(next.json["card"]["handoff"]["received"]["version"].is_string());
    let write = |repo: &TestRepo, token: &str, text: &str| {
        repo.aigit_raw(
            &repo.repo,
            &["card", "done", &id, "--result", text],
            &[("AIGIT_CARD_EXECUTION", token)],
            None,
        )
    };
    let good = write(c, current, "current");
    assert_eq!(good.code, 0, "{good:?}");
    let mut tokens = vec![old.to_owned(), current.to_owned()];
    let mut queued = None;
    for row in rows {
        match row["op"].as_str().unwrap() {
            "sync" => {
                sync(c);
                sync(b);
                assert_eq!(show(b, &id)["result"], row["result"]);
            }
            "old" => {
                let late = write(b, old, "stale");
                assert_eq!(late.json["error"], "changed", "{late:?}");
                assert!(late.json["request"].is_null(), "{late:?}");
            }
            "manual" => {
                let out = b.aigit(&b.repo, &["card", "done", &id, "--result", "manual"]);
                queued = Some(out["request"].as_str().unwrap().to_owned());
            }
            "restart" => {
                let before = show(c, &id);
                let rev = before["dispatch_revision"].as_str().unwrap();
                let dir = c.repo.to_str().unwrap();
                let out = c.aigit(
                    &c.repo,
                    &["card", "start", &id, "--dir", dir, "--expect", rev],
                );
                let token = out["card"]["execution"].as_str().unwrap().to_owned();
                assert!(!tokens.contains(&token));
                tokens.push(token);
            }
            "deliver" => {
                relay(b, c, b);
                if let Some(key) = queued.take() {
                    let answer = &show(b, &id)["operations"][&key]["response"];
                    if row["result"] == "manual" {
                        assert_eq!(answer["ok"], true, "{answer}");
                    } else {
                        assert_eq!(answer["error"], "changed", "{answer}");
                    }
                }
            }
            op => panic!("unknown relay operation {op}"),
        }
        let sender = show(b, &id);
        let pending = sender["operations"].as_object().is_some_and(|ops| {
            ops.values()
                .any(|q| q["pending"] == true && q["request"]["operation"]["op"] == "done")
        });
        assert_eq!(row["pending"], pending, "{row}: {sender}");
        let card = show(c, &id);
        let index = row["execution"].as_u64().unwrap() as usize - 1;
        assert_eq!(card["execution"], tokens[index], "{row}: {card}");
        assert_eq!(card["revision"], row["revision"], "{row}: {card}");
        assert_eq!(card["result"], row["result"], "{row}: {card}");
        assert_eq!(card["execution_results"][0]["execution"], current);
        assert_eq!(card["execution_results"][0]["result"], "current");
        assert!(card["delivery"].is_null());
    }
}

#[test]
fn delivery_golden_stop_while_exiting() {
    let traces: Value = serde_json::from_str(GOLDEN).unwrap();
    let expected = &traces["stop_race"];
    let trio = Trio::new("delivery-golden-stop", &[], true);
    let (a, b, c) = (&trio.a, &trio.b, &trio.c);
    let id = trio.dispatch_to_beta("换机等进程退出期间有旧、新两份停卡请求");
    assert_eq!(claim(b, &id, &b.repo).code, 0);
    sync(b);
    sync(c);
    let dispatch = b.data_dir().join("dispatch");
    fs::create_dir_all(&dispatch).unwrap();
    let held =
        aigit_plugin_kit::fsutil::lock_exclusive(&dispatch.join(format!("{id}.lock"))).unwrap();

    // Both senders saw the original instruction. Apply the move first.
    let moving = c.aigit(&c.repo, &["card", "move", &id, "--on", "gamma"]);
    let old = a.aigit(&a.repo, &["card", "stop", &id]);
    sync(c);
    sync(a);
    sync(b);
    refresh(b);
    let answer = stop_answer(b, &old);
    assert_eq!(answer["ok"], expected["old_accepted"], "{answer}");
    assert_eq!(answer["error"], "changed", "{answer}");

    // Alpha now sees beta paused for the handoff. Its new stop cancels the move.
    sync(b);
    sync(a);
    let fresh = a.aigit(&a.repo, &["card", "stop", &id]);
    assert_ne!(old["request"], fresh["request"]);
    sync(a);
    sync(b);
    assert_eq!(stop_answer(b, &fresh)["ok"], expected["fresh_accepted"]);
    drop(held);
    refresh(b);
    sync(b);
    sync(c);

    let original = show(site(&trio, &expected["site"]), &id);
    assert_eq!(original["state"], expected["state"], "{original}");
    assert_eq!(original["generation"], expected["generation"], "{original}");
    assert!(original["on"].is_null(), "{original}");
    let key = moving["request"].as_str().unwrap();
    let operation = &show(c, &id)["operations"][key];
    assert_eq!(operation["response"]["error"], "cancelled", "{operation}");
    let attempt = claim(c, &id, &c.repo);
    assert_eq!(expected["target_started"], attempt.code == 0, "{attempt:?}");
}
