//! Requests that do one thing for many, or say more about what they did:
//! `changes` for a batch of changes, and the files a landing names
//! (docs/core/acceptance/README.md #152, #153; docs/core/commands.md).
mod common;

use common::Lab;
use serde_json::{Value, json};

// 152. `changes` 一次给出一批改动，按问的次序，一个改动一项；没有的
// 那一项说 `not_found`，不连累别的；不带 `with` 时不给清单。不是列表、超过上限时整个拒绝。
#[test]
fn changes_answers_a_batch_in_order() {
    let lab = Lab::new("changes-batch");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    lab.ok(&a, &["publish"]);
    lab.set_line(&a, "f.txt", 2, "two again");
    let newest = lab.ok(&a, &["publish"])["published"].clone();
    let b = lab.connect("b");
    lab.set_line(&b, "f.txt", 8, "eight");
    lab.ok(&b, &["publish"]);
    let (ca, cb) = (lab.change(&a), lab.change(&b));

    let ids = json!([cb, "0123456789abcdef", &ca[..8]]);
    let r = lab.request(json!({"op": "changes", "ids": ids, "with": ["dir"]}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(r.json["last_event"].as_i64().unwrap_or(0) > 0, "{}", r.out);
    let items = r.json["changes"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{}", r.out);
    assert_eq!(items[0]["ok"], true);
    assert_eq!(items[0]["id"], cb.as_str());
    assert_eq!(items[1]["ok"], false);
    assert_eq!(items[1]["id"], "0123456789abcdef");
    assert_eq!(items[1]["error"], "not_found");
    // Asked by a prefix: the found item has the canonical full change id.
    assert_eq!(items[2]["ok"], true);
    assert_eq!(items[2]["id"], ca.as_str());
    assert_eq!(items[2]["latest"]["commit"], newest);
    assert_eq!(items[2]["version_count"], 2);
    // The directory, and on this machine whether it is gone.
    assert_eq!(items[2]["dir"]["gone"], false, "{}", r.out);
    for omitted in ["versions", "conflicts", "landings", "queue"] {
        assert!(items[2].get(omitted).is_none(), "{omitted}: {}", items[2]);
    }

    // What CLI `show` says of it matches the unified `changes` fields.
    let shown = lab.ok(&a, &["show", &ca]);
    assert_eq!(items[2]["id"], shown["change"]["id"]);
    assert_eq!(items[2]["title"], shown["change"]["title"]);
    assert_eq!(items[2]["latest"], shown["version"]);
    assert_eq!(items[2]["version_count"], shown["versions"]);
    assert_eq!(items[2]["dir"], shown["dir"]);

    let bad = lab.request(json!({"op": "changes", "ids": "abc"}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
    let many: Vec<Value> = (0..1001).map(|i| json!(format!("{i:08x}"))).collect();
    let bad = lab.request(json!({"op": "changes", "ids": many}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
    let bad_with = lab.request(json!({"op": "changes", "open": true, "with": ["bogus"]}));
    assert_eq!(bad_with.json["error"], "usage", "{}", bad_with.out);
}

// 153. 落地请求带 `files`：落地提交第一行列出这次落地让主干变了的文件，按候选
// 做出来的那一刻算；主干上已经一样的文件不列，多了写“等 N 个文件”。不带时照旧。
#[test]
fn a_landing_names_what_it_changes_on_main() {
    let lab = Lab::new("files");
    let a = lab.connect("a");
    let b = lab.connect("b");
    // Both make g.txt the same; b lands it first.
    lab.write(&a, "g.txt", "same\n");
    lab.write(&b, "g.txt", "same\n");
    lab.ok(&b, &["land", "-m", "b"]);
    lab.settle();
    lab.set_line(&a, "f.txt", 2, "two");
    for name in ["h1.txt", "h2.txt", "h3.txt"] {
        lab.write(&a, name, "new\n");
    }
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);
    let req = json!({"op": "enqueue", "change": change, "version": version,
        "message": "a\n\nwhy", "files": 3});
    let r = lab.request(req);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["files"], 3);
    lab.settle();
    let said = lab.git(&lab.repo(), &["log", "-1", "--format=%B", "aigit/main"]);
    let first = said.lines().next().unwrap();
    assert_eq!(first, "a：f.txt、h1.txt、h2.txt 等 4 个文件", "{said}");
    assert!(said.contains("\n\nwhy\n\nAigit-Change: "), "{said}");

    // Not asked for: as before.
    lab.set_line(&a, "f.txt", 3, "three");
    lab.ok(&a, &["land", "-m", "plain"]);
    let said = lab.git(&lab.repo(), &["log", "-1", "--format=%s", "aigit/main"]);
    assert_eq!(said, "plain");

    let bad = lab.request(
        json!({"op": "enqueue", "change": change, "version": version,
        "files": -1}),
    );
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

// 合并查询后 queue、changes 以及 CLI ls/show/status 在含冲突、撤回、回退与大写前缀时字段一致。
#[test]
fn joined_queries_preserve_fields_across_conflicts_reverts_and_rollbacks() {
    let lab = Lab::new("joined-queries");
    let before = lab.main();
    let a = lab.connect("a");
    let b = lab.connect("b");
    let c = lab.connect("c");

    // Land a's change, then revert it and roll back another landing so queue/list has all 3 entry shapes.
    lab.set_line(&a, "f.txt", 2, "from-a");
    assert_eq!(
        lab.ok(&a, &["land", "-m", "land a"])["entry"]["state"],
        "landed"
    );
    let landed_a = lab.main();
    lab.settle();
    assert_eq!(
        lab.ok(&lab.repo(), &["revert", &landed_a])["entry"]["state"],
        "landed"
    );
    lab.settle();

    lab.set_line(&a, "f.txt", 4, "from-a-2");
    assert_eq!(
        lab.ok(&a, &["land", "-m", "land a 2"])["entry"]["state"],
        "landed"
    );
    lab.settle();
    assert_eq!(
        lab.ok(&lab.repo(), &["revert", "--to", &before])["entry"]["state"],
        "landed"
    );
    lab.settle();

    // Two conflicting open changes b and c.
    lab.set_line(&b, "f.txt", 6, "from-b");
    lab.set_line(&c, "f.txt", 6, "from-c");
    lab.ok(&b, &["publish"]);
    lab.ok(&c, &["publish"]);
    let (cb, cc) = (lab.change(&b), lab.change(&c));

    // queue --all must preserve reverts / to / upto / change / kind fields.
    let q = lab.ok(&lab.repo(), &["queue", "ls", "--all"]);
    let entries = q["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 4, "{q}");
    assert_eq!(entries[0]["kind"], "land");
    assert!(entries[0]["reverts"].is_null() && entries[0]["to"].is_null());
    assert_eq!(entries[1]["kind"], "revert");
    assert_eq!(entries[1]["reverts"], landed_a.as_str());
    assert_eq!(entries[2]["kind"], "land");
    assert_eq!(entries[3]["kind"], "rollback");
    assert_eq!(entries[3]["to"], before.as_str());
    assert!(entries[3]["upto"].is_string());
    assert!(entries[3]["change"].is_null());

    // changes (open + all) must carry conflict counts and who.
    let open = lab.ok(&lab.repo(), &["ls"]);
    let open_list = open["changes"].as_array().unwrap();
    for cid in [&cb, &cc] {
        let item = open_list.iter().find(|x| x["id"] == cid.as_str()).unwrap();
        assert_eq!(item["conflicts"], 1, "{item}");
        assert!(item["who"]["name"].is_string(), "{item}");
    }

    // CLI `show` and unified `changes` (including uppercase prefix) must agree.
    let upper_prefix = cb[..10].to_ascii_uppercase();
    let lat = lab
        .request(json!({
            "op": "changes",
            "ids": [upper_prefix, cc, "zzzz"],
            "with": ["versions", "conflicts", "landings", "queue", "dir"],
        }))
        .json;
    let items = lat["changes"].as_array().unwrap();
    assert_eq!(items[0]["ok"], true, "{lat}");
    assert_eq!(items[0]["id"], cb.as_str());
    assert_eq!(items[1]["ok"], true, "{lat}");
    assert_eq!(items[1]["id"], cc.as_str());
    assert_eq!(items[2]["ok"], false);
    assert_eq!(items[2]["error"], "invalid");

    let shown_b = lab.ok(&b, &["show", &cb]);
    assert_eq!(
        shown_b["conflicts"].as_array().unwrap().len(),
        1,
        "{shown_b}"
    );
    assert_eq!(shown_b["conflicts"][0]["with"], cc.as_str());
    assert_eq!(
        shown_b["conflicts"][0]["who"],
        shown_b["conflicts"][0]["with_who"]
    );
    assert_eq!(items[0]["id"], shown_b["change"]["id"]);
    assert_eq!(items[0]["latest"], shown_b["version"]);
    assert_eq!(items[0]["version_count"], shown_b["versions"]);
    assert_eq!(items[0]["versions"], shown_b["all_versions"]);
    assert_eq!(items[0]["conflicts"], shown_b["conflicts"]);
    assert_eq!(items[0]["queue"], shown_b["queue"]);
    assert_eq!(items[0]["dir"], shown_b["dir"]);
}
