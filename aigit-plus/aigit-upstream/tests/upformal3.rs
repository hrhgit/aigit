//! 回归 Lean `upformal3`（`formal/README.md` 第 16、18、19、20 条）对应的四个实现行为：
//! - #16（= S23）：删库后在 `show.queue` 被他机压过时仍按精确 `request_id` 查服务器 `asked` 认下旧项，绝不二次入队；
//! - #18：撤回提交被服务器 git-rewind 退回掉后，收尾问服务器 `entry.live` 保持等待不误判为“撤回了”，
//!   `aigit upstream reset` 后结成 `landed`；
//! - #19（F-01 新语义）：合单条目按 `if_request` 仅撤回本机请求，还有他机要它时条目留着并照常落地；
//! - #20：删库后内核重问（`attempt > 1`）不靠影子表，取消必查服务器同时取消服务器条目。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::{Decision, pre_land};
use common::{MAIN, World};
use serde_json::json;

/// 回归 S23 / upformal3 #16 & upformal3 #20。
#[test]
fn db_loss_rebuilds_sending_on_reask_and_new_row_recognizes_overtaken_server_entry() {
    let w = World::new("upformal3-16-20");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let git_a = Git::discover(&a.repo, false).unwrap();

    // 1. #20：A 送上服务器排队后删 state.db，内核重问（attempt=2）-> 仍答 pending，取消必消服务器项。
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
        Decision::Pending {
            ask_cancel: true,
            ..
        }
    ));
    let c1 = w.aigit(&a.repo, &["queue", "cancel", &e1_id.to_string(), "--json"]);
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled",
        "upformal3 #20: 删库重问后取消必须同时取消服务器上的排队项"
    );

    // 2. #16 (S23)：A 送上服务器并被拒，另一条排队压过 show.queue；删 A 的 state.db 后再同步，绝不二次入队。
    w.deny(true);
    w.edit(&a, "f1.txt", 1, "uf16-v1");
    let ch = w.change(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    let e2 = w.local_entries(&a).last().unwrap().clone();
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
    w.deny(false);
    w.sync(&a);
    w.local_queue_run(&a);
    let srv_q_final = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        srv_q_final, srv_q_after_overtake,
        "S23/#16: 删库后在 show.queue 被压过时也必须按精确 request_id 认下旧项，绝不二次入队"
    );
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "rejected");
}

/// 回归 upformal3 #18（`rewound_revert_kept_by_check`）。
#[test]
fn rewound_revert_stays_settling_and_lands_after_upstream_reset() {
    let w = World::new("upformal3-18");
    let a = w.machine("alpha");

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
    w.ok(&a.repo, &["status"]);
    let e1 = w.local_entries(&a)[0].clone();
    assert_eq!(e1["state"], "waiting");

    w.git(&w.server, &["update-ref", MAIN, &l1]);
    w.sync(&a);
    w.local_queue_run(&a);
    assert_eq!(
        w.local_entries(&a)[0]["state"],
        "waiting",
        "upformal3 #18: 服务器主干上该版仍有效（live: true）时，绝不能误判成 denied"
    );

    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["requests"][0]["state"], "waiting", "{st}");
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
    let st_after = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st_after["requests"], json!([]), "{st_after}");
}

/// 回归 F-01 合单取消新语义（替代旧 #19 拒绝单方取消）：
/// A 与 B 合在服务器同一条目上，A 取消只撤回 A 的请求，条目仍留着供 B 照常落地。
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
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "A 与 B 应合在服务器同一条目"
    );

    // A 取消自己的请求：A 本机取消成功，服务器条目因 B 仍在等而保留 queued。
    let c_a = w.aigit(
        &a.repo,
        &["queue", "cancel", &a_entry.to_string(), "--json"],
    );
    assert_eq!(
        c_a.code, 0,
        "F-01: 合单下 A 取消自己的请求应撤回成功：{} {}",
        c_a.out, c_a.err
    );
    assert_eq!(c_a.json["state"], "canceled", "{}", c_a.out);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "queued",
        "B 仍在等，服务器条目必须留着"
    );

    // 服务器照常为 B 落地，B 同步后认成 landed。
    w.server_queue_run();
    w.sync(&b);
    assert_eq!(w.local_entries(&b)[0]["state"], "landed");
}
