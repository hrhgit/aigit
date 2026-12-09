//! `docs/plus/upstream/README.md` 的“要测的情况”1、2、3、8：冲突两边都看得见、两台
//! 同时落地、服务器不放行、对面的名字。每台机器用一次性的 `aigit upstream` 同步。

mod common;
use common::{DENY_TEXT, Mach, World};
use serde_json::Value;

fn conflicts(w: &World, m: &Mach) -> Vec<Value> {
    let s = w.ok(&m.wt, &["status"]);
    s["status"]["conflicts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

// 1、8. 两台机器改同一处：同步之后两边都发现冲突，冲突里是对面的三段名字。
#[test]
fn two_machines_see_each_others_conflict_with_names() {
    let w = World::new("conflict");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.edit(&a, "f0.txt", 3, "from alpha");
    w.edit(&b, "f0.txt", 3, "from beta");
    w.sync(&a);
    w.sync(&b);
    w.sync(&a);
    let (ca, cb) = (w.change(&a), w.change(&b));
    for (m, mine, theirs, name) in [(&a, &ca, &cb, "beta"), (&b, &cb, &ca, "alpha")] {
        let found = conflicts(&w, m);
        let with = found.iter().find(|c| c["with"] == theirs.as_str());
        let with = with.unwrap_or_else(|| panic!("{} 没看到和 {theirs} 的冲突：{found:?}", m.name));
        assert_eq!(with["who"]["machine"], name, "{with}");
        // 对面的改动在本机 show 里，名字三段齐全，目录在别的机器上。
        let shown = w.ok(&m.repo, &["show", theirs]);
        let who = &shown["version"]["who"];
        assert_eq!(who["name"], name, "{shown}");
        assert_eq!(who["machine"], name, "{shown}");
        assert!(who["machine_id"].is_string(), "{shown}");
        assert!(shown["dir"]["gone"].is_null(), "{shown}");
        let _ = mine;
    }
}

/// 请求落地：本机的落地前程序回答还要等。
fn land(w: &World, m: &Mach) {
    w.ok(&m.wt, &["land", "--no-wait"]);
    w.local_queue_run(m);
}

fn local_states(w: &World, m: &Mach) -> Vec<String> {
    let list = w.local_entries(m);
    list.iter()
        .map(|e| e["state"].as_str().unwrap_or("").to_string())
        .collect()
}

// 2. 两台同时请求落地：服务器排成一条直线，每个请求恰好落一次；两边拉回主干后
// 都认出自己的落地，本机不多出提交。
#[test]
fn two_machines_land_at_once_each_exactly_once() {
    let w = World::new("land2");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let va = w.edit(&a, "f0.txt", 1, "a")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let vb = w.edit(&b, "f1.txt", 1, "b")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    land(&w, &b);
    assert_eq!(local_states(&w, &a), ["waiting"], "本机不落地");
    let before = w.main_of(&a.repo);
    w.sync(&a);
    w.sync(&b);
    w.server_queue_run();
    w.sync(&a);
    w.sync(&b);
    let landings = w.server_landings();
    assert_eq!(
        landings.iter().filter(|v| **v == va).count(),
        1,
        "{landings:?}"
    );
    assert_eq!(
        landings.iter().filter(|v| **v == vb).count(),
        1,
        "{landings:?}"
    );
    let server = w.main_of(&w.server);
    for m in [&a, &b] {
        assert_eq!(w.main_of(&m.repo), server, "{} 的主干跟上服务器", m.name);
        assert_eq!(local_states(&w, m), ["landed"], "{} 认出自己的落地", m.name);
    }
    // 本机主干只是快进到服务器的，没有本机自己做的提交。
    let n = w.git(
        &a.repo,
        &["rev-list", "--count", &format!("{before}..{server}")],
    );
    assert_eq!(n, "2");
}

// 3. 服务器上的 hook 不放行：本机的请求退回，原因照抄服务器的。
#[test]
fn server_hook_denies_and_local_copies_the_reason() {
    let w = World::new("deny");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    land(&w, &a);
    w.deny(true);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    w.local_queue_run(&a);
    let entries = w.local_entries(&a);
    assert_eq!(entries[0]["state"], "rejected", "{entries:?}");
    let msg = entries[0]["detail"]["message"].as_str().unwrap_or("");
    assert!(msg.contains(DENY_TEXT), "{entries:?}");
    assert_eq!(w.server_landings().len(), 0);
    // 没再说一遍：再同步一次，本机这条不变。
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");
}

// 本机取消一个已经送上去的请求：服务器上也取消，不会照样落地。
#[test]
fn a_local_cancel_is_forwarded() {
    let w = World::new("cancel");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    land(&w, &a);
    w.sync(&a);
    let entry = w.local_entries(&a)[0]["entry"].to_string();
    w.ok(&a.repo, &["queue", "cancel", &entry]);
    w.sync(&a);
    w.server_queue_run();
    assert_eq!(w.server_landings().len(), 0, "服务器上也取消了");
    let q = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(q["entries"][0]["state"], "canceled", "{q}");
}

// 配了上游，但没设 `aigit.landHere false` 或撤掉了 `aigit.preLand`：记 `not_installed` 警报；
// 运行 `aigit upstream install` 补齐 `aigit.landHere false` 并保留 `upstream` 在 `aigit.preLand` 中（无先删后加空窗）。
#[test]
fn missing_land_here_or_pre_land_is_an_alarm() {
    let w = World::new("not-installed");
    let a = w.machine("alpha");
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], serde_json::json!([]), "{st}");
    w.git(&a.repo, &["config", "--local", "aigit.landHere", "true"]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"][0]["kind"], "not_installed", "{st}");
    w.git(&a.repo, &["config", "--add", "aigit.preLand", "other"]);
    w.aigit(&a.repo, &["upstream", "install"]);
    let pre = w.git(&a.repo, &["config", "--get-all", "aigit.preLand"]);
    assert!(
        pre.lines().any(|l| l.trim() == "upstream"),
        "install 应保留 upstream 在 preLand 中：{pre}"
    );
    assert_eq!(
        w.git(&a.repo, &["config", "--local", "--get", "aigit.landHere"]),
        "false"
    );
}

// 本机原位换掉还在排队的版本：清掉旧 server_entry 并取消服务器上的旧排队项，旧版绝不能落地。
#[test]
fn in_place_replacement_cancels_superseded_server_entry() {
    // 场景 A：v1 送上服务器后被 v2 原位替换，随后又改出 v3：
    // v1 必须被取消且不落地；v2（中间版本）按精确版本落地语义照常送上去并落地，同时 v3 仍是最新一版。
    let w = World::new("replace-intermediate");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    w.sync(&a);
    let q1 = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(q1["entries"].as_array().unwrap().len(), 1);
    let s1 = q1["entries"][0]["entry"].as_i64().unwrap();

    // 原位换成 v2（再跑 pre-land），随后又改出 v3。
    let v2 = w.edit(&a, "f0.txt", 1, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    let req = local_state.requests(&["new"]).unwrap();
    assert_eq!(req.len(), 1);
    assert_eq!(req[0].server_entry, None, "换版后必须清掉旧 server_entry");

    let v3 = w.edit(&a, "f0.txt", 1, "v3")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    w.server_queue_run();
    let landings = w.server_landings();
    assert!(
        !landings.contains(&v1),
        "旧版 v1 ({v1}) 被换掉后绝不能落地：{landings:?}"
    );
    assert_eq!(
        landings,
        vec![v2],
        "中间版本 v2 应按精确版本落地：{landings:?}"
    );
    let shown = w.ok(&w.server, &["show", &change]);
    assert_eq!(
        shown["version"]["commit"],
        v3.as_str(),
        "服务器最新版应仍是 v3：{shown}"
    );
    let q2 = w.ok(&w.server, &["queue", "ls", "--all"]);
    let e1 = q2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == s1)
        .unwrap();
    assert_eq!(e1["state"], "canceled", "服务器上的旧排队项必须取消：{q2}");

    // 场景 B：v1 送上服务器后被 v2 原位替换并正常同步 -> v1 取消，只有 v2 落地。
    let w = World::new("replace-land");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    w.sync(&a);
    let v2 = w.edit(&a, "f0.txt", 1, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    let landings = w.server_landings();
    assert!(!landings.contains(&v1), "v1 不应落地：{landings:?}");
    assert_eq!(landings, vec![v2], "应只落 v2");
    assert_eq!(local_states(&w, &a), ["landed"]);
}

// 本机原位换版后立刻取消、或在 pre-land 前就同步：服务器上的旧排队项 v1 同样必须取消且不落地。
#[test]
fn in_place_replacement_canceled_or_before_preland_still_cancels_old_entry() {
    let w = World::new("replace-canceled");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    land(&w, &a);
    w.sync(&a);
    w.edit(&a, "f0.txt", 1, "v2");
    land(&w, &a);
    let entry = w.local_entries(&a)[0]["entry"].to_string();
    w.ok(&a.repo, &["queue", "cancel", &entry]);
    w.sync(&a);
    w.server_queue_run();
    assert!(w.server_landings().is_empty(), "v1 取消后绝不能落地");

    let w = World::new("replace-before-preland");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    land(&w, &a);
    w.sync(&a);
    w.edit(&a, "f0.txt", 1, "v2");
    w.ok(&a.wt, &["land", "--no-wait"]); // 不跑 local_queue_run
    w.sync(&a);
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "pre-land 前同步也应取消服务器上的 v1：{:?}",
        w.server_landings()
    );
}
