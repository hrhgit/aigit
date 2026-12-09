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

    // 1. 断网取消未送出的请求：不再靠本地影子表猜“没送过”，返回 cancel_pending；
    //    恢复网络同步一次后，确认服务器上没有这条请求，干净取消本机条目且服务器队列仍为空。
    w.edit(&a, "f0.txt", 1, "unsent");
    land(&w, &a);
    let entry1 = w.local_entries(&a)[0]["entry"].to_string();
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let r1 = w.aigit(&a.repo, &["queue", "cancel", &entry1, "--json"]);
    assert_ne!(
        r1.code, 0,
        "断网取消无法向服务器核对，应返回 cancel_pending：{} {}",
        r1.out, r1.err
    );
    assert_eq!(r1.json["error"], "cancel_pending", "{}", r1.out);
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"],
        json!([]),
        "未送出请求断网取消重连后绝不应排到服务器"
    );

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

    // 模拟在 `pre-land(stage="cancel")` 刚把取消意图落盘后、还没拿到服务器回答时被杀，
    // 但服务器实际上已经收到了 cancel 并把服务端条目取消了。
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let srv_entry = w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["entry"]
        .as_i64()
        .unwrap();
    w.ok(&w.server, &["queue", "cancel", &srv_entry.to_string()]);
    let st_db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    st_db
        .note_want_cancel(&format!("up/{mid}/{entry1}/land/{v1}"))
        .unwrap();
    drop(st_db);

    // 下次同步应无缝收尾：服务器已是 canceled，本机自动完成取消且不报警。
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], json!([]), "{st}");
    assert_eq!(st["requests"], json!([]), "{st}");

    // 模拟在服务器已取消、本机还没来得及取消（也没留 want_cancel）时被杀，下次同步照样把本机收尾成 canceled。
    w.edit(&a, "f0.txt", 2, "mid-kill-2");
    land(&w, &a);
    w.sync(&a);
    let srv_entry2 = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["entry"]
        .as_i64()
        .unwrap();
    w.ok(&w.server, &["queue", "cancel", &srv_entry2.to_string()]);

    w.sync(&a);
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "canceled");
}

#[test]
fn local_cancel_relies_on_denial_not_allow_cancel_env() {
    let w = World::new("cancel-no-env");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "no-env");
    land(&w, &a);
    w.sync(&a);
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    let v1 = e1["version"].as_str().unwrap().to_string();
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let rid = format!("up/{mid}/{e1_id}/land/{v1}");

    // 1. 仅设旧环境变量 AIGIT_UPSTREAM_ALLOW_CANCEL 不再绕过 pass.lock 放行。
    let lock_file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(a.repo.join(".git/aigit/upstream/pass.lock"))
        .unwrap();
    lock_file.lock().unwrap();
    let r = w
        .cmd(common::aigit_bin(), &a.repo)
        .env("AIGIT_UPSTREAM_ALLOW_CANCEL", &rid)
        .args(["queue", "cancel", &e1_id.to_string(), "--json"])
        .output()
        .unwrap();
    drop(lock_file);
    let parsed: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_ne!(r.status.code(), Some(0), "旧环境变量不再放行取消：{parsed}");
    assert_eq!(parsed["error"], "cancel_pending", "{parsed}");
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // 2. 正常同步经 denial + 本地长连接完成取消并清理交接行。
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );
    // 下一轮同步后 denials 已被 prune_denials 清理干净。
    w.sync(&a);
    let st = aigit_upstream::local::State::open_readonly(&a.repo.join(".git/aigit"))
        .unwrap()
        .unwrap();
    assert!(
        st.denial(&rid).unwrap().is_none(),
        "条目离开活跃队列后 prune_denials 应清理该 denial 行"
    );
}

#[test]
fn interrupted_canceled_denial_stays_quiet_and_settles() {
    // 模拟写下服务器已取消 denial 后、尚未完成本机取消时中断：
    // status 不报 denied、pre-land(land) 不变 rejected、pre-land(cancel) 持锁且断网也放行、
    // 下轮同步阶段 B 不重送并把本机收尾成 canceled。
    let w = World::new("cancel-denial-interrupted");
    let a = w.machine("alpha");
    w.sync(&a);
    w.edit(&a, "f0.txt", 2, "interrupted-cancel-denial");
    land(&w, &a);
    let e2 = w.local_entries(&a).last().unwrap().clone();
    let e2_id = e2["entry"].as_i64().unwrap();
    let v2 = e2["version"].as_str().unwrap().to_string();
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let rid2 = format!("up/{mid}/{e2_id}/land/{v2}");
    let git_a = aigit_plugin_kit::git::Git::discover(&a.repo, false).unwrap();
    aigit_upstream::local::State::open(&git_a.data_dir)
        .unwrap()
        .set_canceled_denial(&rid2)
        .unwrap();

    let st_mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st_mid["requests"][0]["state"], "canceling",
        "服务器已取消 denial 应让 status 报成 canceling（不再报 waiting/denied）：{st_mid}"
    );
    let st_text = w.aigit(&a.repo, &["upstream", "status"]).out;
    assert!(
        st_text.contains("正在取消") && !st_text.contains("在服务器上排队"),
        "status 文本应报成正在取消：{st_text}"
    );
    let land_in = json!({
        "stage": "land",
        "machine": mid,
        "entry": e2_id,
        "change": {"id": e2["change"]},
        "version": v2,
    });
    match aigit_upstream::land::pre_land(&git_a, &land_in).unwrap() {
        aigit_upstream::land::Decision::Pending { reason, .. } => {
            assert!(
                reason.contains("已取消") && !reason.contains("确认取消"),
                "pre_land(land) 遇 Denial::Canceled 应说明服务器已取消、等本机收尾：{reason}"
            );
        }
        other => panic!("预期 Pending，实际 {other:?}"),
    }

    // 持 pass.lock 且断网时 pre-land(cancel) 仍直接经 denial 放行，不碰锁不连网。
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/server.git"],
    );
    let lock_file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(a.repo.join(".git/aigit/upstream/pass.lock"))
        .unwrap();
    lock_file.lock().unwrap();
    let mut cancel_in = e2.clone();
    cancel_in["stage"] = json!("cancel");
    cancel_in["machine"] = json!(mid);
    assert_eq!(
        aigit_upstream::land::pre_land(&git_a, &cancel_in).unwrap(),
        aigit_upstream::land::Decision::Allow,
        "服务器已取消 denial 必须在持 pass.lock 且断网时直接放行"
    );
    drop(lock_file);
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);

    // 恢复网络后同步：阶段 B 不重送给服务器，且顺手把本机条目收尾成 canceled。
    let srv_before = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    w.sync(&a);
    let srv_after = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        srv_after, srv_before,
        "阶段 B 不得重送已记取消 denial 的请求"
    );
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "canceled");
}
