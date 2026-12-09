//! 形式化对照审查 S5：`main_in` 带着本机看到的服务器主干（`base`）。拉回主干到送上
//! 去之间服务器被 git 退回，退掉的提交不会被悄悄送回去：服务器的 `advance` 看到主干已经
//! 不在 `base` 后面，不收（`rewound`）。这里退回在 `main_in` 之前，服务器自己记的退回
//! 位置（`rewound_tips`）先拦下；退回落在 `main_in` 核对完、移主干之前的那一下，靠的是
//! 内核 `advance` 每次移主干前对 `base` 的核对（内核的测试见验收 178）。

use crate::net::Faults;
use crate::world::Sim;
use serde_json::json;

#[test]
fn main_in_refuses_what_the_server_put_back_meanwhile() {
    let mut sim = Sim::new("gap-base", 1, 26);
    let repo = sim.ms[0].repo.clone();
    let server = sim.w.server.clone();
    let start = sim.w.main_of(&server);
    // 本机 main 分支上一个 git 提交 c1，同步送上去。
    std::fs::write(repo.join("c1.txt"), "c1\n").unwrap();
    sim.w.git(&repo, &["add", "c1.txt"]);
    sim.w.git(&repo, &["commit", "-q", "-m", "c1"]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    let c1 = sim.w.main_of(&server);
    assert_ne!(c1, start, "c1 进了服务器主干");

    // 本机在 c1 上又做 c2，推上去了；送 `main_in` 之前服务器被退回到 c1 之前。
    std::fs::write(repo.join("c2.txt"), "c2\n").unwrap();
    sim.w.git(&repo, &["add", "c2.txt"]);
    sim.w.git(&repo, &["commit", "-q", "-m", "c2"]);
    let c2 = sim.w.git(&repo, &["rev-parse", "HEAD"]);
    let into = format!("{c2}:refs/aigit/upstream/in/test");
    sim.w
        .git(&repo, &["push", "-q", server.to_str().unwrap(), &into]);
    sim.w
        .git(&server, &["update-ref", "refs/aigit/main", &start]);

    let mut sess = aigit_upstream::server::ConnSession::default();
    let h = sim.server.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "test", "since": null, "site": "h:/test"}),
    );
    assert_eq!(h["ok"], true, "{h}");
    let said = sim.server.handle_in_session(
        &mut sess,
        &json!({
            "op": "main_in", "commit": c2, "machine": "test", "base": c1,
        }),
    );
    assert_eq!(said["ok"], false, "{said}");
    assert_eq!(said["error"], "rewound", "{said}");
    assert_eq!(sim.w.main_of(&server), start, "退掉的 c1 没有被送回去");
}

// 第 4 条故障注入：`pre_land_cancel_with_link` 在 cancel 请求丢包或丢回答时返回 `Pending`
// （`cancel_pending`），本机请求不提前取消；网络恢复后下一次同步把两边 cleanly 收尾。
#[test]
fn cancel_confirm_survives_dropped_request_and_lost_answer() {
    use crate::net::FakeLink;
    use aigit_upstream::land::{Decision, pre_land_cancel_with_link};

    let mut sim = Sim::new("gap-cancel-faults", 1, 81);
    let m0 = sim.ms[0].clone();

    // 场景 1：cancel 请求到达服务器前丢包 -> 返回 Pending，本机保持 waiting，下次同步取消两边。
    sim.w.edit(&m0, "f0.txt", 1, "drop-cancel");
    sim.w.ok(&m0.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&m0);
    sim.pass(0, Faults::none(), None).unwrap();
    let entry1 = sim.w.local_entries(&m0)[0].clone();
    let mut input1 = entry1.clone();
    input1["stage"] = json!("cancel");
    let git0 = aigit_plugin_kit::git::Git::discover(&m0.repo, false).unwrap();
    {
        let m = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m.run.clone());
        link.drop_req_of = Some("cancel".into());
        let dec = pre_land_cancel_with_link(&git0, &input1, &mut link).unwrap();
        assert!(
            matches!(dec, Decision::Pending { .. }),
            "cancel 丢包应返回 Pending：{dec:?}"
        );
    }
    assert_eq!(sim.w.local_entries(&m0)[0]["state"], "waiting");
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.local_entries(&m0)[0]["state"], "canceled");
    assert_eq!(
        sim.w.ok(&sim.w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );

    // 场景 2：服务器已经取消，但回答在路上丢了 -> 返回 Pending，下次同步看到服务器已是 canceled，
    // 本机自动放行取消且不报警。
    sim.w.edit(&m0, "f0.txt", 2, "lose-cancel-ans");
    sim.w.ok(&m0.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&m0);
    sim.pass(0, Faults::none(), None).unwrap();
    let entry2 = sim.w.local_entries(&m0).last().unwrap().clone();
    let mut input2 = entry2.clone();
    input2["stage"] = json!("cancel");
    {
        let m = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m.run.clone());
        link.lose_answer_of = Some("cancel".into());
        let dec = pre_land_cancel_with_link(&git0, &input2, &mut link).unwrap();
        assert!(
            matches!(dec, Decision::Pending { .. }),
            "cancel 丢回答应返回 Pending：{dec:?}"
        );
    }
    assert_eq!(
        sim.w.ok(&sim.w.server, &["queue", "ls", "--all"])["entries"][1]["state"],
        "canceled",
        "服务器应已收到并取消"
    );
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.local_entries(&m0).last().unwrap()["state"],
        "canceled"
    );
    sim.w.server_queue_run();
    assert!(sim.w.server_landings().is_empty());
}
