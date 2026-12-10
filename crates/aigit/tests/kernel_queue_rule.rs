//! One request in line per change (`docs/core/merge.md`, "排队和落地"):
//! versions of a change land in the order they were published; an older one
//! does not take the place of a newer one; `changes` (`with: ["queue"]`)'s
//! `queue` is the change's latest landing request.
mod common;

use common::{Lab, queued};
use serde_json::{Value, json};
use std::path::Path;

/// Entry `id`, read without starting a runner.
fn entry(lab: &Lab, id: i64) -> Value {
    let r = lab.request(json!({"op": "queue", "entry": id})).json;
    r["entries"][0].clone()
}

/// The version `dir` has now, published without asking to land it.
fn publish(lab: &Lab, dir: &Path, line: usize, text: &str) -> String {
    lab.set_line(dir, "f.txt", line, text);
    let said = lab.quiet(dir, &["publish"]);
    said["published"].as_str().unwrap().to_string()
}

/// How many events of `kind` about `change`, read without starting a runner.
fn count(lab: &Lab, kind: &str, change: &str) -> usize {
    let said = lab
        .request(json!({"op": "events", "since": 0, "limit": 100000}))
        .json;
    let said = said["events"].as_array().cloned().unwrap_or_default();
    said.iter()
        .filter(|e| e["kind"] == kind && e["change"] == change)
        .count()
}

fn in_line(lab: &Lab, change: &str) -> Vec<Value> {
    let all = lab.request(json!({"op": "queue", "all": false})).json;
    let all = all["entries"].as_array().cloned().unwrap_or_default();
    all.into_iter().filter(|e| e["change"] == change).collect()
}

// 一个改动最多一条没结束的想落。第 1 版的 pre-land hook 还在跑时又请求落第 2 版：原位换进同一号，
// 旧候选作废，正在跑第 1 版的 hook 停掉或回答不起作用；再请求第 3 版仍原位换进同一号。
// 之后取消这条想落，什么也不落：旧版本不会冒出来。
#[test]
fn a_change_has_one_request_in_line() {
    let lab = Lab::new("one-in-line");
    let repo = lab.repo();
    let gate = lab.root.join("gate-v1");
    std::fs::create_dir_all(&gate).unwrap();
    lab.hook(&format!(
        r#"input=$(cat)
: > "{gate}/started"
while [ ! -f "{gate}/go" ]; do sleep 0.02; done
echo '{{"decision":"pending","reason":"等"}}'
exit 0"#,
        gate = gate.display()
    ));
    let (w, change, first) = queued(&lab, "w1", 2, "one");
    let v1 = first["version"].as_str().unwrap().to_string();
    let id = first["entry"].as_i64().unwrap();
    let main_before = lab.main();
    let second = std::thread::scope(|s| {
        let running =
            s.spawn(|| lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None));
        lab.wait_until("the first version to be asked about", || {
            gate.join("started").exists() || running.is_finished()
        });
        lab.set_line(&w, "f.txt", 2, "two");
        let second = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
        std::fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        second
    });
    assert_eq!(second["entry"].as_i64(), Some(id), "replaced in place");
    assert_ne!(second["version"].as_str(), Some(v1.as_str()));
    assert_eq!(in_line(&lab, &change).len(), 1);

    lab.set_line(&w, "f.txt", 2, "three");
    let third = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(third["entry"], id, "put in place of the active one");
    assert_eq!(in_line(&lab, &change).len(), 1);
    let shown = lab
        .request(json!({"op": "changes", "ids": [change], "with": ["queue"]}))
        .json;
    assert_eq!(shown["changes"][0]["queue"]["entry"], id, "{shown}");
    assert_eq!(shown["changes"][0]["queue"]["version"], third["version"]);

    lab.quiet(&repo, &["queue", "cancel", &id.to_string()]);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.main(), main_before, "nothing older came up to land");
    assert_eq!(count(&lab, "landed", &change), 0);
}

// 旧版本不顶替在排的新版本，也不在新版本落了之后再排：回答 replaced，说清是哪条更新的。
#[test]
fn an_older_version_does_not_take_the_place_of_a_newer_one() {
    let lab = Lab::new("older-refused");
    lab.no_follow();
    lab.hook("cat > /dev/null; exit 0");
    let (w, change, _) = queued(&lab, "w1", 2, "zero");
    let v1 = publish(&lab, &w, 2, "one");
    lab.set_line(&w, "f.txt", 2, "two");
    let newer = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let id = newer["entry"].as_i64().unwrap();
    let asked = json!({"op": "enqueue", "change": change, "version": v1});
    let r = lab.request(asked.clone());
    assert_ne!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["error"], "replaced", "{}", r.out);
    assert_eq!(r.json["data"]["by"], id, "{}", r.out);
    assert_eq!(r.json["data"]["version"], newer["version"], "{}", r.out);
    assert_eq!(entry(&lab, id)["version"], newer["version"], "kept");

    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    let r = lab.request(asked);
    assert_eq!(r.json["error"], "replaced", "{}", r.out);
    assert!(r.json["data"]["landed"].is_string(), "{}", r.out);
}

// changes (with: ["queue"]) 的 queue 是这个改动最近一次请求落地的那条，不是撤回它的请求。
#[test]
fn show_gives_the_landing_request_not_a_revert() {
    let lab = Lab::new("show-queue");
    let (_w, change, first) = queued(&lab, "w1", 2, "one");
    let landing = lab.main();
    let r = lab.request(json!({"op": "enqueue", "revert": landing}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_ne!(r.json["entry"], first["entry"]);
    let shown = lab
        .request(json!({"op": "changes", "ids": [change], "with": ["queue"]}))
        .json;
    assert_eq!(
        shown["changes"][0]["queue"]["entry"], first["entry"],
        "{shown}"
    );
    assert_eq!(shown["changes"][0]["queue"]["state"], "landed", "{shown}");
}

// 退回主干必须带 expect.main（请求的人看到的主干）：主干已经不是它就报 changed，
// 不退掉请求的人没看过的落地；旧的 upto 参数和缺 expect.main 报 usage。
#[test]
fn putting_main_back_refuses_when_main_is_not_what_was_seen() {
    let lab = Lab::new("upto");
    let start = lab.main();
    let (_w, _change, _) = queued(&lab, "w1", 2, "one");
    let seen = lab.main();
    let (_w2, _c2, _) = queued(&lab, "w2", 8, "eight");
    let now = lab.main();
    assert_ne!(seen, now);

    // Missing expect.main or old `upto` parameter -> usage.
    let no_exp = lab.request(json!({"op": "enqueue", "to": start}));
    assert_eq!(no_exp.json["error"], "usage", "{}", no_exp.out);
    let old_param = lab.request(json!({"op": "enqueue", "to": start, "upto": seen}));
    assert_eq!(old_param.json["error"], "usage", "{}", old_param.out);

    let r = lab.request(json!({"op": "enqueue", "to": start, "expect": {"main": seen}}));
    assert_ne!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    assert_eq!(r.json["data"]["main"], now, "{}", r.out);
    assert!(
        lab.entries().iter().all(|e| e["to"].is_null()),
        "nothing queued"
    );

    let r = lab.request(json!({"op": "enqueue", "to": start, "expect": {"main": now}}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["upto"], now, "{}", r.out);
    assert_eq!(r.json["state"], "landed", "{}", r.out);
}
