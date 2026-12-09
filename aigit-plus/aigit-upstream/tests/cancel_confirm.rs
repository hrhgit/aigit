//! 本机取消先等服务器答复（`ask_cancel: true` / `stage: "cancel"`，`docs/plus/upstream/gaps.md` 第 4 条）：
//! - 在线取消未落地的已送出请求：同步向服务器确认取消后才放行本机取消；
//! - 服务器已经落地：拒绝本机 `queue cancel` 与 `close`（`cancel_refused`），提示在服务器上 `aigit revert`，不造假“已取消”，也不记多余的 `cancel_late`；
//! - 从未送出（`new`）的请求即使断网也能立刻放行取消；
//! - 断网时取消已送出请求返回 `cancel_pending` 并落盘，联网同步后按服务器真实结果收尾（未落则两边取消；已落则本机认出落地并记 `cancel_late`）；
//! - 取消做到一半被杀（`cancel_pending` 落盘后、服务器取消后回答丢掉、或 `canceling` 尚未跑本机取消），下次同步照常收尾。

mod common;
use common::{Mach, World};
use serde_json::json;

fn land(w: &World, m: &Mach) {
    w.ok(&m.wt, &["land", "--no-wait"]);
    w.local_queue_run(m);
}

#[test]
fn online_cancel_refuses_when_server_already_landed_and_closes_stay_open() {
    let w = World::new("cancel-refused");
    let a = w.machine("alpha");
    let v = w.edit(&a, "f0.txt", 1, "already-landed")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    land(&w, &a);

    // `pre-land` 回答应带上 `ask_cancel: true`。
    let local = w.local_entries(&a);
    assert_eq!(local[0]["state"], "waiting", "{local:?}");
    assert_eq!(
        local[0]["detail"]["ask_cancel"], true,
        "upstream pre-land 应带 ask_cancel: true：{local:?}"
    );
    let entry = local[0]["entry"].to_string();

    // 送上服务器并在服务器落地。
    w.sync(&a);
    w.server_queue_run();
    assert_eq!(w.server_landings(), vec![v.clone()]);

    // 本机还未同步主干，在线执行 `queue cancel`：服务器已经落了，必须以 `cancel_refused` 拒绝，
    // 说明要撤回请在服务器上 `aigit revert`，本机请求仍留在 `waiting`，不记 `cancel_late`。
    let c = w.aigit(&a.repo, &["queue", "cancel", &entry, "--json"]);
    assert_ne!(c.code, 0, "服务器已落地时取消必须被拒：{}", c.out);
    assert_eq!(c.json["error"], "cancel_refused", "{}", c.out);
    let msg = c.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("aigit revert"),
        "拒绝原因应提示在服务器上 aigit revert：{msg}"
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // `aigit close` 同样先问插件，被 `cancel_refused` 拒绝、改动保持 open。
    let cl = w.aigit(&a.repo, &["close", &change, "--json"]);
    assert_ne!(cl.code, 0, "服务器已落地时关改动必须被拒：{}", cl.out);
    assert_eq!(cl.json["error"], "cancel_refused", "{}", cl.out);
    assert_eq!(w.ok(&a.repo, &["show", &change])["change"]["state"], "open");

    // 同步后本机主干跟上服务器，请求自然认成 `landed`，且没有多余的 `cancel_late` 警报。
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        !st["alarms"].as_array().unwrap().iter().any(|x| x["kind"]
            .as_str()
            .is_some_and(|k| k.starts_with("cancel_late:"))),
        "同步拒绝的取消不应再挂多余的 cancel_late 警报：{st}"
    );
}

#[test]
fn online_cancel_cancels_on_server_immediately_and_unsent_cancels_offline() {
    let w = World::new("cancel-immediate");
    let a = w.machine("alpha");

    // 1. 从未送出（new）的请求：即使断网也立刻放行取消，不报 cancel_pending。
    w.edit(&a, "f0.txt", 1, "unsent");
    land(&w, &a);
    let entry1 = w.local_entries(&a)[0]["entry"].to_string();
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let r1 = w.aigit(&a.repo, &["queue", "cancel", &entry1, "--json"]);
    assert_eq!(
        r1.code, 0,
        "未送出的请求断网也应立刻取消：{} {}",
        r1.out, r1.err
    );
    assert_eq!(r1.json["state"], "canceled", "{}", r1.out);
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);

    // 2. 已送出（sent）且服务器尚未落地：在线 `aigit close` 同步取消服务器上的请求并关闭改动（无需再同步）。
    w.edit(&a, "f0.txt", 2, "sent-then-close");
    let change = w.change(&a);
    land(&w, &a);
    w.sync(&a);
    let q_before = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(q_before["entries"][0]["state"], "queued", "{q_before}");

    let cl = w.aigit(&a.repo, &["close", &change, "--json"]);
    assert_eq!(
        cl.code, 0,
        "在线 close 应确认服务器取消后放行：{} {}",
        cl.out, cl.err
    );
    let q_after = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(
        q_after["entries"][0]["state"], "canceled",
        "无需额外 sync，服务器排队项应已取消：{q_after}"
    );
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "canceled");
    assert_eq!(
        w.ok(&a.repo, &["show", &change])["change"]["state"],
        "closed"
    );
}

#[test]
fn offline_cancel_returns_cancel_pending_and_settles_on_reconnect() {
    // 场景 A：断网取消 -> `cancel_pending` -> 联网后服务器还没落 -> 两边都取消。
    let w = World::new("cancel-offline-ok");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "offline-cancel-ok");
    land(&w, &a);
    w.sync(&a);
    let entry = w.local_entries(&a)[0]["entry"].to_string();

    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );

    let r = w.aigit(&a.repo, &["queue", "cancel", &entry, "--json"]);
    assert_ne!(
        r.code, 0,
        "断网取消已送出请求应返回 cancel_pending：{}",
        r.out
    );
    assert_eq!(r.json["error"], "cancel_pending", "{}", r.out);
    assert_eq!(
        w.local_entries(&a)[0]["state"],
        "waiting",
        "未获服务器确认前本机不能说已取消"
    );
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["requests"][0]["state"], "cancel_pending",
        "status 应显示 cancel_pending：{st}"
    );

    // 恢复网络并同步一次：服务器取消，本机也自动取消。
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
    w.sync(&a);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    w.server_queue_run();
    assert!(w.server_landings().is_empty());

    // 场景 B：断网取消 -> `cancel_pending` -> 断网期间服务器已经落了 -> 联网同步后本机认出落地并记 `cancel_late`。
    let w2 = World::new("cancel-offline-late");
    let a2 = w2.machine("alpha");
    let v = w2.edit(&a2, "f0.txt", 1, "offline-cancel-late")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w2, &a2);
    w2.sync(&a2);
    let entry2 = w2.local_entries(&a2)[0]["entry"].to_string();

    let good_url2 = w2.git(&a2.repo, &["config", "remote.origin.url"]);
    w2.git(
        &a2.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let r2 = w2.aigit(&a2.repo, &["queue", "cancel", &entry2, "--json"]);
    assert_eq!(r2.json["error"], "cancel_pending", "{}", r2.out);

    // 断网期间服务器落地了。
    w2.server_queue_run();
    assert_eq!(w2.server_landings(), vec![v]);

    // 恢复网络并同步：本机认成 `landed`（绝不谎报 `canceled`），并记 `cancel_late` 警报。
    w2.git(&a2.repo, &["config", "remote.origin.url", &good_url2]);
    w2.sync(&a2);
    assert_eq!(w2.local_entries(&a2)[0]["state"], "landed");
    let st2 = w2.aigit(&a2.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st2["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("cancel_late:")))),
        "断网期间服务器已落地，异步收尾应记 cancel_late：{st2}"
    );
    assert_eq!(st2["requests"], json!([]), "收尾后请求列表应清空：{st2}");
}

#[test]
fn interrupted_cancel_midway_recovers_cleanly_on_next_sync() {
    let w = World::new("cancel-mid-kill");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "mid-kill-1");
    land(&w, &a);
    w.sync(&a);
    let entry1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let v1 = w.local_entries(&a)[0]["version"]
        .as_str()
        .unwrap()
        .to_string();

    // 模拟在 `pre-land(stage="cancel")` 刚把 `cancel_pending` 落盘后、还没拿到服务器回答时被杀，
    // 但服务器实际上已经收到了 cancel 并把服务端条目取消了。
    let srv_entry = w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["entry"]
        .as_i64()
        .unwrap();
    w.ok(&w.server, &["queue", "cancel", &srv_entry.to_string()]);
    let st_db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(
        st_db
            .move_request(entry1, &v1, "sent", "cancel_pending", None, "")
            .unwrap()
    );
    drop(st_db);

    // 下次同步应无缝收尾：服务器已是 canceled，本机自动完成 `queue cancel` 且不报警。
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], json!([]), "{st}");
    assert_eq!(st["requests"], json!([]), "{st}");

    // 模拟在 `forward_cancels` 已把本机记成 `canceling`、还没跑本机 `queue cancel` 时被杀。
    w.edit(&a, "f0.txt", 2, "mid-kill-2");
    land(&w, &a);
    w.sync(&a);
    let entry2 = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    let v2 = w.local_entries(&a).last().unwrap()["version"]
        .as_str()
        .unwrap()
        .to_string();
    let srv_entry2 = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["entry"]
        .as_i64()
        .unwrap();
    w.ok(&w.server, &["queue", "cancel", &srv_entry2.to_string()]);
    let st_db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(
        st_db
            .move_request(entry2, &v2, "sent", "canceling", None, "")
            .unwrap()
    );
    drop(st_db);

    w.sync(&a);
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "canceled");
}
