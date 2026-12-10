//! One request in line per change, and which request a queue entry is
//! (`docs/core/merge.md`, "排队和落地"): versions of a change land in the
//! order they were published; an older one does not take the place of a
//! newer one; a queue entry says which request put it there
//! (`request_id`); `show`'s `queue` is the change's latest landing request.
mod common;

use common::{Lab, queued};
use serde_json::{Value, json};
use std::path::Path;

/// Entry `id`, read without starting a runner.
fn entry(lab: &Lab, id: i64) -> Value {
    lab.request(json!({"op": "entry", "entry": id})).json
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

// 一个改动最多一条还没开始落地的请求。第 1 号在问 hook 时又请求落第二版：排成第 2 号；
// 第 1 号被答还要等时，后面已经有新的一版在排，它不再回到队列里，记成被第 2 号顶替。
// 再请求第三版时原位换进第 2 号。之后取消第 2 号，什么也不落：旧的第二版不会冒出来。
#[test]
fn a_change_has_one_request_in_line() {
    let lab = Lab::new("one-in-line");
    let repo = lab.repo();
    let (w, change, first) = queued(&lab, "w1", 2, "one");
    let v1 = first["version"].as_str().unwrap().to_string();
    let id = first["entry"].as_i64().unwrap();
    let gate = lab.root.join("gate-v1");
    std::fs::create_dir_all(&gate).unwrap();
    lab.hook(&format!(
        r#"input=$(cat)
case "$input" in
  *{v1}*) while [ ! -f "{gate}/go" ]; do sleep 0.05; done
          echo '{{"decision":"pending","reason":"等"}}'; exit 0 ;;
esac
exit 0"#,
        gate = gate.display()
    ));
    let main_before = lab.main();
    let second = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_ONE_STEP", "1")],
                None,
            )
        });
        lab.wait_until("the first version to be asked about", || {
            entry(&lab, id)["state"] == "asking" || running.is_finished()
        });
        lab.set_line(&w, "f.txt", 2, "two");
        let second = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
        std::fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        second
    });
    let second_id = second["entry"].as_i64().unwrap();
    assert_ne!(second_id, id, "behind the one being asked");
    let older = entry(&lab, id);
    assert_eq!(older["state"], "canceled", "{older}");
    assert_eq!(older["reason"], "replaced", "{older}");
    assert_eq!(older["detail"]["by"], second_id, "{older}");
    assert_eq!(in_line(&lab, &change).len(), 1);
    assert_eq!(count(&lab, "waiting", &change), 0, "no wait said");

    lab.set_line(&w, "f.txt", 2, "three");
    let third = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(third["entry"], second_id, "put in place of the queued one");
    assert_eq!(in_line(&lab, &change).len(), 1);
    let shown = lab.request(json!({"op": "show", "id": change})).json;
    assert_eq!(shown["queue"]["entry"], second_id, "{shown}");

    lab.quiet(&repo, &["queue", "cancel", &second_id.to_string()]);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.main(), main_before, "nothing older came up to land");
    assert_eq!(lab.count("landed", Some(&change)), 0);
}

// 旧版本不顶替在排的新版本，也不在新版本落了之后再排：回答 replaced，说清是哪条更新的。
#[test]
fn an_older_version_does_not_take_the_place_of_a_newer_one() {
    let lab = Lab::new("older-refused");
    lab.no_follow();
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

// 排队记录记着是哪个请求把它排上的：带了请求号就存，回答、queue、show 里给出；
// 没带的是 null。原位换版本时换成新请求的号，事件里也有。
#[test]
fn a_queue_entry_says_which_request_put_it_there() {
    let lab = Lab::new("request-id");
    let (w, change, plain) = queued(&lab, "w1", 2, "one");
    assert!(plain["request_id"].is_null(), "{plain}");
    let id = plain["entry"].as_i64().unwrap();
    let v2 = publish(&lab, &w, 2, "two");
    let asked = json!({"op": "enqueue", "change": change, "version": v2, "request_id": "r-2"});
    let r = lab.request(asked);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["entry"], id, "in place");
    assert_eq!(r.json["request_id"], "r-2", "{}", r.out);
    let listed = lab.request(json!({"op": "queue", "all": true})).json;
    assert_eq!(listed["entries"][0]["request_id"], "r-2", "{listed}");
    let shown = lab.request(json!({"op": "show", "id": change})).json;
    assert_eq!(shown["queue"]["request_id"], "r-2", "{shown}");
    let said = lab.events();
    let replaced = said
        .iter()
        .rfind(|e| e["kind"] == "enqueued" && e["data"]["entry"] == id)
        .unwrap();
    assert_eq!(replaced["data"]["request_id"], "r-2", "{replaced}");
    assert!(replaced["data"]["replaces"].is_string(), "{replaced}");

    lab.ok(&lab.repo(), &["queue", "run"]);
    let back = json!({"op": "revert", "change": change, "request_id": "r-back"});
    let r = lab.request(back);
    assert_eq!(r.json["request_id"], "r-back", "{}", r.out);
    let to = lab.git(&lab.repo(), &["rev-parse", &format!("{}~1", common::MAIN)]);
    let r = lab.request(json!({"op": "revert", "to": to, "request_id": "r-to"}));
    assert_eq!(r.json["request_id"], "r-to", "{}", r.out);
}

// show 的 queue 是这个改动最近一次请求落地的那条，不是撤回它的请求。
#[test]
fn show_gives_the_landing_request_not_a_revert() {
    let lab = Lab::new("show-queue");
    let (_w, change, first) = queued(&lab, "w1", 2, "one");
    lab.ok(&lab.repo(), &["queue", "run"]);
    let r = lab.request(json!({"op": "revert", "change": change}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_ne!(r.json["entry"], first["entry"]);
    let shown = lab.request(json!({"op": "show", "id": change})).json;
    assert_eq!(shown["queue"]["entry"], first["entry"], "{shown}");
    assert_eq!(shown["queue"]["state"], "landed", "{shown}");
}

// revert --to 可以带上请求的人看到的主干（upto）：主干已经不是它，就拒绝，
// 不退掉请求的人没看过的落地。
#[test]
fn putting_main_back_refuses_when_main_is_not_what_was_seen() {
    let lab = Lab::new("upto");
    let start = lab.main();
    let (_w, _change, _) = queued(&lab, "w1", 2, "one");
    lab.ok(&lab.repo(), &["queue", "run"]);
    let seen = lab.main();
    let (_w2, _c2, _) = queued(&lab, "w2", 8, "eight");
    lab.ok(&lab.repo(), &["queue", "run"]);
    let now = lab.main();
    assert_ne!(seen, now);

    let r = lab.request(json!({"op": "revert", "to": start, "upto": seen}));
    assert_ne!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["error"], "upto_stale", "{}", r.out);
    assert_eq!(r.json["data"]["upto"], seen, "{}", r.out);
    assert_eq!(r.json["data"]["main"], now, "{}", r.out);
    assert!(
        r.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("退回会把请求时没看到的落地也退掉"),
        "{}",
        r.out
    );
    assert!(
        lab.entries().iter().all(|e| e["to"].is_null()),
        "nothing queued"
    );

    let r = lab.request(json!({"op": "revert", "to": start, "upto": now}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["upto"], now, "{}", r.out);
}
