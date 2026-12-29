use super::{REF, Trio, claim, show, sync};
use aigit_plugin_kit::{
    now,
    testing::{TestRepo, wait_for},
};
use serde_json::{Value, json};

fn machine(repo: &TestRepo) -> String {
    repo.aigit(&repo.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .into()
}

fn receive_only(repo: &TestRepo, source: &TestRepo, snapshot: &str) {
    let blob = repo.exec(
        "git",
        &repo.repo,
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(snapshot.as_bytes()),
    );
    assert_eq!(blob.code, 0, "{blob:?}");
    let request = json!({"protocol":1,"op":"receive","machine":machine(repo),"sources":{(machine(source)):blob.out.trim()}});
    let out = repo.aigit_raw(
        &repo.repo,
        &["card", "multi-facts"],
        &[],
        Some(request.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["result"]["peer_errors"], json!([]), "{out:?}");
}

fn snapshot(repo: &TestRepo) -> String {
    repo.git(&repo.repo, &["cat-file", "blob", REF])
}

fn after(repo: &TestRepo, id: &str) -> Value {
    repo.aigit(
        &repo.repo,
        &["card", "new", "--goal", "下游", "--after", id],
    )["card"]
        .clone()
}

fn offer_to_gamma(trio: &Trio, id: &str) {
    trio.b
        .aigit(&trio.b.repo, &["card", "move", id, "--on", "gamma"]);
    sync(&trio.b);
    sync(&trio.c);
}

fn move_to_gamma(trio: &Trio, id: &str) {
    offer_to_gamma(trio, id);
    assert_eq!(claim(&trio.c, id, &trio.c.repo).code, 0);
}

fn done(repo: &TestRepo, id: &str) {
    let worker = show(repo, id);
    let execution = worker["execution"].as_str().unwrap();
    let revision = worker["dispatch_revision"].as_str().unwrap();
    let out = repo.aigit_raw(
        &repo.repo,
        &["card", "done", id, "--result", "交付完成"],
        &[("AIGIT_CARD_EXECUTION", execution)],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    repo.aigit(&repo.repo, &["card", "end", id, "--expect", revision]);
    assert_eq!(show(repo, id)["reason"], "done");
}

#[test]
fn transferred_draft_is_not_an_empty_delivery() {
    let trio = Trio::new("draft-delivery", &[], true);
    let id = trio.dispatch_to_beta("交接草稿");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    trio.b.write(&trio.b.repo, "draft.txt", "draft");
    offer_to_gamma(&trio, &id);

    // 模拟接手目录在认领完成前已记下同一份草稿。
    trio.c.write(&trio.c.repo, "draft.txt", "draft");
    let recorded = trio.c.aigit(&trio.c.repo, &["publish"]);
    let early_version = recorded["carried_version"].as_str().unwrap();
    let early_at = recorded["status"]["version"]["created"].as_i64().unwrap();
    wait_for("先记下草稿，再认领任务", || now() > early_at);
    let started = claim(&trio.c, &id, &trio.c.repo);
    assert_eq!(started.code, 0, "{started:?}");
    assert!(started.json["card"]["start"].as_i64().unwrap() > early_at);

    let peer = trio.c.connect("peer");
    trio.c.write(&peer, "peer.txt", "其他会话的交付");
    trio.c.aigit(&peer, &["land", "-m", "其他会话的交付"]);
    assert_eq!(trio.c.on_main("peer.txt"), "其他会话的交付");
    done(&trio.c, &id);
    assert!(show(&trio.c, &id)["delivery"].is_null());
    let dir = trio.c.connect("dependent");
    let dependent = trio
        .c
        .aigit(&dir, &["card", "new", "--goal", "下游", "--after", &id])["card"]
        .clone();
    assert_eq!(dependent["state"], "waiting", "{dependent}");
    let end = show(&trio.c, &id)["end"].as_i64().unwrap();
    wait_for("落地晚于交接卡结束秒", || now() > end);
    // 新主干带着另一目录的提交。先跟上它，让草稿形成接着早期版本的一版。
    trio.c.aigit(&trio.c.repo, &["sync"]);
    let landed = trio.c.aigit(&trio.c.repo, &["land", "-m", "交付草稿"]);
    assert_eq!(trio.c.on_main("draft.txt"), "draft");
    let version = landed["entry"]["version"].as_str().unwrap();
    assert_ne!(version, early_version);
    let mut parent = version.to_owned();
    while parent != early_version {
        let message = trio
            .c
            .git(&trio.c.repo, &["show", "-s", "--format=%B", &parent]);
        parent = aigit_plugin_kit::git::trailers(&message, "Aigit-Previous")
            .pop()
            .unwrap_or_else(|| panic!("版本 {parent} 缺少接手草稿的来源"));
    }
    let landed_at = trio
        .c
        .git(&trio.c.repo, &["show", "-s", "--format=%ct", version]);
    assert!(landed_at.parse::<i64>().unwrap() > end);
    let delivered = show(&trio.c, &id);
    assert!(delivered["delivery"].is_array(), "{delivered}");
    assert_eq!(
        delivered["delivery"][0]["commit"],
        landed["entry"]["candidate"]
    );
    assert_eq!(
        show(&trio.c, dependent["id"].as_str().unwrap())["state"],
        "active"
    );
}

#[test]
fn the_cards_landed_revision_replaces_the_transferred_draft() {
    let trio = Trio::new("revised-draft-delivery", &[], true);
    let id = trio.dispatch_to_beta("接手后继续修改草稿");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    trio.b.write(&trio.b.repo, "draft.txt", "first draft");
    move_to_gamma(&trio, &id);
    trio.c.write(&trio.c.repo, "draft.txt", "final revision");
    trio.c.aigit(&trio.c.repo, &["land", "-m", "finish draft"]);
    let landing = trio.c.main_commit();
    done(&trio.c, &id);

    sync(&trio.c);
    sync(&trio.b);
    sync(&trio.a);
    assert_eq!(trio.a.on_main("draft.txt"), "final revision");
    let delivered = show(&trio.a, &id);
    assert_eq!(delivered["delivery"][0]["commit"], landing, "{delivered}");
    let dependent = after(&trio.a, &id);
    assert_eq!(dependent["state"], "active", "{dependent}");

    trio.c.aigit(&trio.c.repo, &["revert", &landing]);
    let dependent = after(&trio.c, &id);
    assert_eq!(dependent["reason"], "blocked", "{dependent}");
    assert!(
        dependent["result"].as_str().unwrap().contains("撤回"),
        "{dependent}"
    );
}

#[test]
fn previous_machine_landing_is_still_required() {
    let trio = Trio::new("previous-delivery", &[], true);
    let id = trio.dispatch_to_beta("两轮交付");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    trio.b.write(&trio.b.repo, "api.txt", "v1");
    trio.b.aigit(&trio.b.repo, &["land", "-m", "接口"]);
    let first = trio.b.main_commit();
    move_to_gamma(&trio, &id);
    trio.c.write(&trio.c.repo, "client.txt", "v2");
    trio.c.aigit(&trio.c.repo, &["land", "-m", "调用"]);
    done(&trio.c, &id);
    trio.c.aigit(&trio.c.repo, &["revert", &first]);
    assert_eq!(trio.c.on_main("client.txt"), "v2");
    assert_eq!(
        trio.c
            .git(&trio.c.repo, &["ls-tree", "refs/aigit/main", "api.txt"]),
        ""
    );
    let dependent = after(&trio.c, &id);
    assert_eq!(dependent["reason"], "blocked", "{dependent}");
    assert!(
        dependent["result"].as_str().unwrap().contains("撤回"),
        "{dependent}"
    );
}

#[test]
fn relayed_completion_waits_for_every_landing_at_the_receiver() {
    let trio = Trio::new("relayed-delivery", &[], true);
    let id = trio.dispatch_to_beta("转述结果");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    move_to_gamma(&trio, &id);
    trio.c.write(&trio.c.repo, "new.txt", "new");
    trio.c.aigit(&trio.c.repo, &["land", "-m", "new"]);
    done(&trio.c, &id);

    receive_only(&trio.b, &trio.c, &snapshot(&trio.c));
    let forwarded = snapshot(&trio.b);
    let mut without_delivery: Value = serde_json::from_str(&forwarded).unwrap();
    // 模拟完整清单发出前收到的一版转述，保留新协议的快照顺序。
    without_delivery["revision"] = json!(without_delivery["revision"].as_u64().unwrap() - 1);
    let row = without_delivery["cards"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|card| card["id"] == id)
        .unwrap();
    assert_eq!(row["delivery"].as_array().unwrap().len(), 1);
    row.as_object_mut().unwrap().remove("delivery");
    receive_only(&trio.a, &trio.b, &without_delivery.to_string());
    assert!(show(&trio.a, &id)["delivery"].is_null());
    assert_eq!(
        trio.a
            .git(&trio.a.repo, &["ls-tree", "refs/aigit/main", "new.txt"]),
        ""
    );
    let dependent = after(&trio.a, &id);
    assert_eq!(dependent["state"], "waiting", "{dependent}");

    // 先只送主干。没有交付清单时，即使碰巧已有文件，也还没有放行依据。
    trio.a.git(
        &trio.a.repo,
        &[
            "fetch",
            "--no-tags",
            trio.c.repo.to_str().unwrap(),
            "refs/aigit/main",
        ],
    );
    let advance = json!({"protocol":2,"op":"advance","commit":trio.c.main_commit(),"shared":true});
    let out = trio.a.aigit_raw(
        &trio.a.repo,
        &["request"],
        &[],
        Some(advance.to_string().as_bytes()),
    );
    assert_eq!(out.json["advanced"], true, "{out:?}");
    assert_eq!(trio.a.on_main("new.txt"), "new");
    assert_eq!(
        show(&trio.a, dependent["id"].as_str().unwrap())["state"],
        "waiting"
    );

    receive_only(&trio.a, &trio.b, &forwarded);
    assert_eq!(
        show(&trio.a, dependent["id"].as_str().unwrap())["state"],
        "active"
    );
}
