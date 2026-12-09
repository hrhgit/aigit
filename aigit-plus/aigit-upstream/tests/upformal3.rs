//! 回归 Lean `upformal3`（`formal/README.md` 第 16、18、19、20 条）对应的四个实现修复：
//! - #16（= S23）：删库后重建成 `new` 的行在 `show.queue` 被他机压过时仍按精确 `request_id` 认下旧项；
//! - #18：撤回提交被服务器 git-rewind 退回掉后，收尾查 `UPSTREAM_MAIN` 保持 `settling` 不误判为“撤回了”，
//!   `aigit upstream reset` 后结成 `landed`；
//! - #19（= S7 插件侧）：取消被并进他机排队项的请求时，同步拒绝、异步记 `cancel_late`，绝不谎报已取消；
//! - #20：删库后内核重问（`attempt > 1`）重建为 `sending`，取消必查服务器而不走仅本地取消。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::{Decision, pre_land};
use aigit_upstream::local::{Ask, State};
use common::{MAIN, World};
use serde_json::json;

/// 回归 S23 / upformal3 #16 & upformal3 #20。
#[test]
fn db_loss_rebuilds_sending_on_reask_and_new_row_recognizes_overtaken_server_entry() {
    let w = World::new("upformal3-16-20");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let git_a = Git::discover(&a.repo, false).unwrap();

    // 1. #20：A 送上服务器排队后删 state.db，内核重问（attempt=2）-> 重建为 `sending`，取消必消服务器项。
    w.edit(&a, "f0.txt", 1, "uf20");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    std::fs::remove_file(git_a.data_dir.join("upstream/state.db")).unwrap();

    let reask = json!({
        "stage": "land",
        "entry": e1_id,
        "change": {"id": e1["change"]},
        "version": e1["version"],
        "attempt": 2,
    });
    assert!(matches!(
        pre_land(&git_a, &reask).unwrap(),
        Decision::Pending { .. }
    ));
    assert_eq!(
        State::open_readonly(&git_a.data_dir)
            .unwrap()
            .unwrap()
            .request(e1_id)
            .unwrap()
            .unwrap()
            .state,
        "sending",
        "upformal3 #20: 删库后内核重问（attempt>1）必须重建为 sending"
    );
    let c1 = w.aigit(&a.repo, &["queue", "cancel", &e1_id.to_string(), "--json"]);
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled",
        "upformal3 #20: 删库重问后取消必须同时取消服务器上的排队项"
    );

    // 2. #16 (S23)：A 送上服务器并被拒，另一条排队压过 show.queue；删 A 的 state.db 后强行以 `new` 重建再同步。
    w.deny(true);
    w.edit(&a, "f1.txt", 1, "uf16-v1");
    let ch = w.change(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    let e2 = w.local_entries(&a).last().unwrap().clone();
    let e2_id = e2["entry"].as_i64().unwrap();
    let e2_ver = e2["version"].as_str().unwrap().to_string();

    w.sync(&b);
    let srv_q_before = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    let b_enq = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": ch,
                "version": e2_ver,
                "request_id": "other/overtake/1"
            })
            .to_string(),
        ),
    );
    assert_eq!(b_enq.code, 0, "{} {}", b_enq.out, b_enq.err);
    let srv_q_after_overtake = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(srv_q_after_overtake, srv_q_before + 1);

    std::fs::remove_file(git_a.data_dir.join("upstream/state.db")).unwrap();
    State::open(&git_a.data_dir)
        .unwrap()
        .ask(Ask {
            entry: e2_id,
            change: &ch,
            version: &e2_ver,
            reverts: "",
            rollback_to: "",
            who: "",
        })
        .unwrap();
    w.deny(false);
    w.sync(&a);
    let srv_q_final = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        srv_q_final, srv_q_after_overtake,
        "S23/#16: `new` 行在 show.queue 被压过时也必须按精确 request_id 认下旧项，绝不二次入队"
    );
}

/// 回归 upformal3 #18（`rewound_revert_kept_by_check`）。
#[test]
fn rewound_revert_stays_settling_and_lands_after_upstream_reset() {
    let w = World::new("upformal3-18");
    let a = w.machine("alpha");
    let git_a = Git::discover(&a.repo, false).unwrap();

    w.edit(&a, "f0.txt", 1, "uf18");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    let l1 = w.main_of(&w.server);
    w.ok(&w.server, &["revert", &l1, "--no-wait"]);
    w.server_queue_run();
    let r1 = w.main_of(&w.server);
    assert_ne!(l1, r1);

    // 本机一次同步到 L1+R1，随后服务器把 R1 git-rewind 退回掉，主干回到 L1。
    w.git(
        &a.repo,
        &[
            "fetch",
            "-q",
            "origin",
            &format!("{MAIN}:refs/aigit/upstream/main"),
        ],
    );
    w.git(&a.repo, &["update-ref", MAIN, &r1]);
    w.git(&a.repo, &["update-ref", "refs/aigit/upstream/seen", &r1]);
    w.ok(&a.repo, &["status"]);
    let e1 = w.local_entries(&a)[0].clone();
    assert_eq!(e1["state"], "waiting");
    let e1_id = e1["entry"].as_i64().unwrap();
    let e1_ver = e1["version"].as_str().unwrap().to_string();
    State::open(&git_a.data_dir)
        .unwrap()
        .move_request(e1_id, &e1_ver, "sent", "settling", None, "")
        .unwrap();

    w.git(&w.server, &["update-ref", MAIN, &l1]);
    w.sync(&a);
    let row_after = State::open_readonly(&git_a.data_dir)
        .unwrap()
        .unwrap()
        .request(e1_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        row_after.state, "settling",
        "upformal3 #18: 服务器主干上该版仍落着时，绝不能误判成 denied"
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["requests"][0]["state"], "settling", "{st}");
    assert!(
        st["requests"][0]["blocked_by"].is_string()
            && st["requests"][0]["action"]
                .as_str()
                .is_some_and(|s| s.contains("aigit upstream reset")),
        "status 应明确提示受阻原因与解法：{st}"
    );

    let rst = w.aigit(&a.repo, &["upstream", "reset", "--json"]);
    assert_eq!(rst.code, 0, "{} {}", rst.out, rst.err);
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
    assert_eq!(
        State::open_readonly(&git_a.data_dir)
            .unwrap()
            .unwrap()
            .request(e1_id)
            .unwrap()
            .unwrap()
            .state,
        "landed"
    );
}

/// 回归 S7 / upformal3 #19（`merged_cancel_refused`）：他机同版本合单时取消被拒绝，绝不谎报取消。
#[test]
fn merged_cancel_on_other_machines_entry_is_refused_and_later_lands() {
    let w = World::new("upformal3-19");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    w.edit(&b, "f0.txt", 1, "shared-v1");
    let ch = w.change(&b);
    let v = w.ok(&b.wt, &["show", &ch])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    let srv_e = w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["entry"]
        .as_i64()
        .unwrap();

    w.sync(&a);
    let enq_a = w.aigit_in(
        &a.repo,
        &["request"],
        Some(&json!({"op": "enqueue", "change": ch, "version": v}).to_string()),
    );
    assert_eq!(enq_a.code, 0, "{} {}", enq_a.out, enq_a.err);
    let a_entry = enq_a.json["entry"].as_i64().unwrap();
    w.local_queue_run(&a);
    w.sync(&a);
    let git_a = Git::discover(&a.repo, false).unwrap();
    assert_eq!(
        State::open_readonly(&git_a.data_dir)
            .unwrap()
            .unwrap()
            .request(a_entry)
            .unwrap()
            .unwrap()
            .server_entry,
        Some(srv_e)
    );

    // 同步取消 A：拒绝并提示还有别的机器在排队；服务器条目仍为 queued。
    let c_a = w.aigit(
        &a.repo,
        &["queue", "cancel", &a_entry.to_string(), "--json"],
    );
    assert_ne!(c_a.code, 0, "S7/#19: 合单条目绝不能被谎报取消：{}", c_a.out);
    assert_eq!(c_a.json["error"], "cancel_refused", "{}", c_a.out);
    assert!(
        c_a.json["message"]
            .as_str()
            .is_some_and(|s| s.contains("别的机器")),
        "{}",
        c_a.out
    );
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "queued"
    );

    // 异步取消路径：记 cancel_late 并回退到 sent；随后服务器落地，A 认成 landed。
    State::open(&git_a.data_dir)
        .unwrap()
        .move_request(a_entry, &v, "sent", "cancel_pending", None, "")
        .unwrap();
    w.sync(&a);
    let st_a = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st_a["alarms"].as_array().unwrap().iter().any(|x| x["kind"]
            .as_str()
            .is_some_and(|k| k.starts_with("cancel_late:"))),
        "S7/#19: 异步取消合单条目应记 cancel_late：{st_a}"
    );
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
}
