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

// 合并查询后 queue/list、changes、show、latest、status 在含冲突、撤回、回退与大写前缀时字段一致。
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

    // show / status / latest (including uppercase prefix) must agree.
    let upper_prefix = cb[..10].to_ascii_uppercase();
    let lat = lab
        .request(json!({"op": "latest", "ids": [upper_prefix, cc, "zzzz"]}))
        .json;
    let items = lat["changes"].as_array().unwrap();
    assert_eq!(items[0]["ok"], true, "{lat}");
    assert_eq!(items[0]["change"]["id"], cb.as_str());
    assert_eq!(items[1]["ok"], true, "{lat}");
    assert_eq!(items[1]["change"]["id"], cc.as_str());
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
    assert_eq!(items[0]["change"], shown_b["change"]);
    assert_eq!(items[0]["version"], shown_b["version"]);
    assert_eq!(items[0]["versions"], shown_b["versions"]);
}

// 旧中心没有 `queue.kind` 列：打开时原子补列并按 `reverts`/`rollbacks` 回填，
// 升级后排队的撤回和退回照常处理，关改动也不会误取消已排队的撤回。
#[test]
fn old_center_without_queue_kind_migrates_and_backfills_all_kinds() {
    let lab = Lab::new("migrate-queue-kind");
    let before = lab.main();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.no_follow();

    lab.set_line(&a, "f.txt", 2, "from-a");
    assert_eq!(lab.ok(&a, &["land"])["entry"]["state"], "landed");
    let landed_a = lab.main();
    lab.settle();

    lab.set_line(&b, "f.txt", 8, "from-b");
    assert_eq!(lab.ok(&b, &["land"])["entry"]["state"], "landed");
    lab.settle();

    // Queue a single revert (of landed_a) and a rollback (to before), leaving both queued.
    let rev = lab.request(json!({"op": "revert", "landing": landed_a}));
    assert_eq!(rev.code, 0, "{}", rev.out);
    let rev_id = rev.json["entry"].as_i64().unwrap();
    let rb = lab.request(json!({"op": "revert", "to": before}));
    assert_eq!(rb.code, 0, "{}", rb.out);
    let rb_id = rb.json["entry"].as_i64().unwrap();

    // Rewrite `queue` to the pre-kind layout and reset user_version to trigger migration.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE queue_old(
           id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
           message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
           detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
           attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
           files INTEGER, alarmed INTEGER, request_id TEXT);
         INSERT INTO queue_old SELECT id, change_id, version, message, state, reason, detail,
           candidate, main_at, attempts, enqueued, updated, files, alarmed, request_id FROM queue;
         DROP TABLE queue;
         ALTER TABLE queue_old RENAME TO queue;
         CREATE INDEX queue_state ON queue(state, id);
         CREATE INDEX queue_change ON queue(change_id, id);
         CREATE INDEX queue_candidate ON queue(candidate) WHERE candidate IS NOT NULL;
         PRAGMA user_version=1;",
    )
    .unwrap();
    drop(db);

    // Opening the center migrates `queue.kind` and backfills land / revert / rollback.
    let q = lab.quiet(&lab.repo(), &["queue", "ls", "--all"]);
    let entries = q["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 4, "{q}");
    assert_eq!(entries[0]["kind"], "land", "{q}");
    assert_eq!(entries[1]["kind"], "land", "{q}");
    assert_eq!(entries[2]["kind"], "revert", "{q}");
    assert_eq!(entries[3]["kind"], "rollback", "{q}");

    // Running the migrated queued revert + rollback executes cleanly by kind.
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let rev_done = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == rev_id)
        .unwrap()
        .clone();
    let rb_done = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == rb_id)
        .unwrap()
        .clone();
    assert_eq!(rev_done["state"], "landed", "{rev_done}");
    assert_eq!(rb_done["state"], "landed", "{rb_done}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 8), "8");
}
