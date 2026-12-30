//! What a plugin reads and waits for in one call instead of many: `changes`
//! over every open change, events of some kinds, the newest event, when a
//! change was opened, waiting for a request, and many requests on one
//! stream (docs/core/acceptance/README.md #163–#167; docs/core/commands.md).

use crate::common::Lab;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn opened_seq(lab: &Lab, change: &str) -> i64 {
    let events = lab.events();
    let opened = events
        .iter()
        .find(|e| e["kind"] == "opened" && e["change"] == change);
    opened.unwrap()["seq"].as_i64().unwrap()
}

// 163. `changes` 带 `open: true` 一次给出所有开着的改动；每项另有
// `latest_landed`、`first_base`、`opened_seq`；带 `with` 才给清单与 `dir`；
// 顶层有 `main` 和 `last_event`。`ids`、`open: true`、`all: true` 三选一。
#[test]
fn changes_reads_every_open_and_all_change_at_once() {
    let lab = Lab::new("changes-open");
    let first_main = lab.main();
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "a two");
    lab.ok(&a, &["publish"]);
    let b = lab.connect("b");
    lab.set_line(&b, "f.txt", 2, "b two");
    lab.ok(&b, &["publish"]);
    // c lands: main moves, and a follows it with a new version.
    let c = lab.connect("c");
    lab.set_line(&c, "f.txt", 9, "c nine");
    lab.ok(&c, &["land"]);
    lab.settle();
    lab.set_line(&a, "f.txt", 3, "a three");
    lab.ok(&a, &["sync"]);
    let (ca, cb) = (lab.change(&a), lab.change(&b));

    let r = lab.request(json!({
        "op": "changes", "open": true, "with": ["conflicts", "dir"]
    }));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["main"], lab.main(), "{}", r.out);
    assert!(r.json["last_event"].as_i64().unwrap_or(0) > 0, "{}", r.out);
    let items = r.json["changes"].as_array().unwrap();
    // Only the open ones (c's closed when it landed), oldest first: in one
    // second, by id.
    let mut ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2, "{}", r.out);
    ids.sort();
    let mut want = [ca.as_str(), cb.as_str()];
    want.sort();
    assert_eq!(ids, want, "{}", r.out);
    let item = |id: &str| items.iter().find(|i| i["id"] == id).unwrap();
    let (ia, ib) = (item(&ca), item(&cb));
    assert_eq!(ia["latest_landed"], false);
    assert_eq!(ia["first_base"], first_main, "{ia}");
    assert_eq!(ia["latest"]["base"], lab.main(), "{ia}");
    assert_eq!(ia["opened_seq"], opened_seq(&lab, &ca));
    assert_eq!(ib["opened_seq"], opened_seq(&lab, &cb));
    assert_eq!(ia["dir"]["gone"], false, "{ia}");
    // What CLI `status` says of the conflicts, `changes` says the same.
    let conflicts = &ia["conflicts"];
    assert_eq!(conflicts[0]["with"], cb.as_str(), "{ia}");
    assert_eq!(conflicts[0]["opened_seq"], opened_seq(&lab, &cb), "{ia}");
    let st = lab.ok(&a, &["status"]);
    assert_eq!(st["status"]["conflicts"], *conflicts);
    // Without `with`, optional sections are omitted while counts stay present.
    let r = lab.request(json!({"op": "changes", "open": true}));
    let items = r.json["changes"].as_array().unwrap();
    assert!(
        items
            .iter()
            .all(|i| i.get("conflicts").is_none() && i.get("dir").is_none()),
        "{}",
        r.out
    );
    assert!(items.iter().all(|i| i["conflict_count"] == 1), "{}", r.out);

    // `all: true` returns closed changes as well (c + a + b = 3).
    let all = lab.request(json!({"op": "changes", "all": true}));
    assert_eq!(all.code, 0, "{}", all.out);
    assert_eq!(
        all.json["changes"].as_array().unwrap().len(),
        3,
        "{}",
        all.out
    );

    // A change whose newest version is on main: `latest_landed`, until it is reverted.
    lab.set_line(&b, "f.txt", 2, "a two");
    lab.ok(&b, &["land"]);
    lab.settle();
    let r = lab.request(json!({"op": "changes", "ids": [cb], "with": ["landings"]}));
    assert_eq!(r.json["changes"][0]["latest_landed"], true, "{}", r.out);
    assert!(r.json["changes"][0]["last_landing"]["main_commit"].is_string());
    assert_eq!(r.json["changes"][0]["landing_count"], 1);
    lab.ok(&lab.repo(), &["revert", &cb]);
    lab.settle();
    let r = lab.request(json!({"op": "changes", "ids": [cb], "with": ["landings"]}));
    assert_eq!(r.json["changes"][0]["latest_landed"], false, "{}", r.out);
    assert!(r.json["changes"][0]["last_landing"].is_null());
    assert_eq!(r.json["changes"][0]["landing_count"], 0);
    assert_eq!(
        r.json["changes"][0]["landings"].as_array().unwrap().len(),
        1
    );

    assert_changes_request_options(&lab, &ca);
}

fn assert_changes_request_options(lab: &Lab, ca: &str) {
    // Same-snapshot `events` option works on `changes`.
    let with_ev = lab.request(json!({
        "op": "changes", "ids": [ca], "events": {"since": 0, "limit": 50}
    }));
    assert_eq!(with_ev.code, 0, "{}", with_ev.out);
    assert!(with_ev.json["events"].is_array(), "{}", with_ev.out);
    assert!(with_ev.json["next"].as_i64().is_some(), "{}", with_ev.out);

    for bad in [
        json!({"op": "changes"}),
        json!({"op": "changes", "open": false}),
        json!({"op": "changes", "all": false}),
        json!({"op": "changes", "open": true, "ids": [ca]}),
        json!({"op": "changes", "open": true, "all": true}),
        json!({"op": "changes", "all": true, "ids": [ca]}),
        json!({"op": "changes", "open": true, "with": ["nope"]}),
        json!({"op": "changes", "open": true, "with": "dir"}),
        json!({"op": "changes", "open": true, "events": "bad"}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

// 164. `events` 带 `kinds` 只给这几种，带 `exclude` 不给这几种，两个可以一起写；
// 没有合适的事件时 `next` 也越过看过的。`main` 的回答带 `last_event`，就是最新
// 事件的序号。`aigit events` 的 `--kind`、`--exclude` 是同一回事。
#[test]
fn events_of_some_kinds_and_the_newest_one() {
    let lab = Lab::new("events-kinds");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    lab.ok(&a, &["land"]);
    lab.settle();
    let all = lab.events();
    let last = all.last().unwrap()["seq"].as_i64().unwrap();

    let main = lab.request(json!({"op": "main"}));
    assert_eq!(main.json["last_event"], last, "{}", main.out);

    let kinds_of = |r: &Value| -> Vec<String> {
        let events = r["events"].as_array().unwrap();
        events
            .iter()
            .map(|e| e["kind"].as_str().unwrap().to_string())
            .collect()
    };
    let r = lab.ok(
        &lab.repo(),
        &["events", "--kind", "opened", "--kind", "landed"],
    );
    assert_eq!(kinds_of(&r), ["opened", "landed"], "{r}");
    assert_eq!(r["next"], last, "{r}");
    let r = lab.request(json!({"op": "events", "kinds": ["version", "landed"],
        "exclude": ["landed"]}));
    assert!(
        kinds_of(&r.json).iter().all(|k| k == "version"),
        "{}",
        r.out
    );
    let r = lab.ok(&lab.repo(), &["events", "--exclude", "version"]);
    assert!(!kinds_of(&r).contains(&"version".to_string()), "{r}");
    assert!(kinds_of(&r).contains(&"landed".to_string()), "{r}");
    // Nothing of that kind: `next` still moves past what was looked at.
    let r = lab.ok(&lab.repo(), &["events", "--kind", "no_such_kind"]);
    assert_eq!(r["events"], json!([]));
    assert_eq!(r["next"], last, "{r}");
    let r = lab.ok(
        &lab.repo(),
        &["events", "--kind", "no_such_kind", "--wait", "1"],
    );
    assert_eq!(r["next"], last, "{r}");

    let bad = lab.request(json!({"op": "events", "kinds": "landed"}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

// 165. `status` 的 `change` 和每个冲突都带 `opened_seq`：改动开始时那个 `opened`
// 事件的序号（和主干冲突时是 `null`）。不用读事件就知道谁先开始。
#[test]
fn status_says_when_each_change_was_opened() {
    let lab = Lab::new("opened-seq");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "a two");
    lab.ok(&a, &["publish"]);
    let b = lab.connect("b");
    lab.set_line(&b, "f.txt", 2, "b two");
    let st = lab.ok(&b, &["publish"]);
    let (ca, cb) = (lab.change(&a), lab.change(&b));
    let (sa, sb) = (opened_seq(&lab, &ca), opened_seq(&lab, &cb));
    assert!(sa < sb);
    assert_eq!(st["status"]["change"]["opened_seq"], sb, "{st}");
    let st = &lab.ok(&b, &["status"])["status"];
    assert_eq!(st["change"]["opened_seq"], sb, "{st}");
    assert_eq!(st["conflicts"][0]["with"], ca.as_str(), "{st}");
    assert_eq!(st["conflicts"][0]["opened_seq"], sa, "{st}");
    let shown = lab.ok(&a, &["show", &ca]);
    assert_eq!(shown["change"]["opened_seq"], sa, "{shown}");
}

// 167. `aigit request --stream`：一行一个请求、一行一个回答，按次序；不是请求的
// 那行回答它的错误，接着读下一行；空行跳过；读到头就退出。排进队列的请求照样
// 被处理，不用等流结束。
#[test]
fn many_requests_on_one_stream() {
    let lab = Lab::new("stream");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);
    // Main before the stream: the enqueue on it starts a runner, which may
    // land before the stream is done (followups 145).
    let main = lab.main();
    let lines = [
        json!({"protocol": 2, "op": "main"}).to_string(),
        "not json".to_string(),
        String::new(),
        json!({"protocol": 2, "op": "changes", "ids": [change], "with": ["dir"]}).to_string(),
        json!({"protocol": 2, "op": "enqueue", "change": change, "version": version}).to_string(),
    ];
    let mut child = Command::new(aigit_test_kit::cargo_bin!("aigit"))
        .args(["request", "--stream"])
        .current_dir(lab.repo())
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("AIGIT_NO_RUNNER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for line in &lines {
        writeln!(input, "{line}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let said: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(said.len(), 4, "{said:?}");
    assert_eq!(said[0]["ok"], true);
    assert_eq!(said[0]["main"], main);
    assert_eq!(said[1]["ok"], false);
    assert_eq!(said[1]["error"], "usage");
    assert_eq!(said[1]["protocol"], 2);
    assert_eq!(said[2]["changes"][0]["latest"]["commit"], version);
    assert_eq!(said[2]["changes"][0]["dir"]["gone"], false);
    let entry = said[3]["entry"].as_i64().unwrap().to_string();
    let r = lab.run(
        &lab.repo(),
        &["queue", "wait", &entry, "--timeout", "60"],
        &[],
        None,
    );
    assert_eq!(r.json["entry"]["state"], "landed", "{}", r.out);
}
