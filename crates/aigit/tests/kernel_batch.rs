//! Requests that do one thing for many, or say more about what they did:
//! `latest` for a batch of changes, and the files a landing names
//! (docs/core/acceptance.md #152, #153; docs/core/commands.md).
mod common;

use common::Lab;
use serde_json::{Value, json};

// 152. `latest` 一次给出一批改动最新的一版，按问的次序，一个改动一项；没有的
// 那一项说 `not_found`，不连累别的；不带全部版本。不是列表、超过上限时整个拒绝。
#[test]
fn latest_answers_a_batch_in_order() {
    let lab = Lab::new("latest");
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
    let r = lab.request(json!({"op": "latest", "ids": ids}));
    assert_eq!(r.code, 0, "{}", r.out);
    let items = r.json["changes"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{}", r.out);
    assert_eq!(items[0]["id"], cb.as_str());
    assert_eq!(items[0]["change"]["id"], cb.as_str());
    assert_eq!(items[1]["ok"], false);
    assert_eq!(items[1]["error"], "not_found");
    // Asked by a prefix: the item says the id asked and the change found.
    assert_eq!(items[2]["id"], &ca[..8]);
    assert_eq!(items[2]["change"]["id"], ca.as_str());
    assert_eq!(items[2]["version"]["commit"], newest);
    assert_eq!(items[2]["versions"], 2);
    // The directory, and on this machine whether it is gone.
    assert_eq!(items[2]["dir"]["gone"], false, "{}", r.out);
    assert!(items[2].get("all_versions").is_none());

    // What `show` says of it, `latest` says the same.
    let shown = lab.ok(&a, &["show", &ca]);
    for key in ["change", "version", "versions", "dir"] {
        assert_eq!(items[2][key], shown[key], "{key}");
    }

    let bad = lab.request(json!({"op": "latest", "ids": "abc"}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
    let many: Vec<Value> = (0..1001).map(|i| json!(format!("{i:08x}"))).collect();
    let bad = lab.request(json!({"op": "latest", "ids": many}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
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
