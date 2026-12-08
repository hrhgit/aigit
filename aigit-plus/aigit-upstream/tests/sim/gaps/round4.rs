//! 第四轮审查修补（S1、S2、M8、S3、M9 第 3 点）的模拟测试。

use crate::net::{FakeLink, Faults};
use crate::world::Sim;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::{Ask, State};
use serde_json::Value;

fn state(sim: &Sim, i: usize) -> State {
    State::open(&sim.ms[i].repo.join(".git/aigit")).unwrap()
}

fn alarm_kinds(sim: &Sim, i: usize) -> Vec<String> {
    state(sim, i)
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect()
}

fn server_entries(sim: &Sim) -> Vec<Value> {
    let q = sim.w.ok(&sim.w.server, &["queue", "ls", "--all"]);
    q["entries"].as_array().cloned().unwrap_or_default()
}

fn edit_and_land(sim: &Sim, i: usize, file: &str, line: usize, text: &str) -> String {
    let m = &sim.ms[i];
    sim.w.edit(m, file, line, text);
    sim.w.ok(&m.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(m);
    sim.w.local_entries(m).last().unwrap()["version"]
        .as_str()
        .unwrap()
        .to_string()
}

// S1-A：同版本第一次落地在服务器被退回后，第二次同版本重提在到达服务器前丢包（本机已是 sending），
// 下次同步必须按精确 request_id 识别为未送达并重新排队，绝不能误认第一次被退回的旧记录。
#[test]
fn s1_dropped_same_version_retry_does_not_mistake_old_rejected_entry() {
    let mut sim = Sim::new("s1-land-retry", 1, 61);
    sim.pass(0, Faults::none(), None).unwrap();
    let v = edit_and_land(&sim, 0, "f0.txt", 1, "v1");

    // 第一次请求被服务器 hook 退回。
    sim.w.deny(true);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["state"], "rejected");
    assert_eq!(server_entries(&sim).len(), 1);

    // 放开 hook，原版本再 land（新本机队列号 entry=2），但首次发送在到达服务器前断掉（落成 sending）。
    sim.w.deny(false);
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.drop_req_of = Some("enqueue".into());
        assert!(m0.pass(&mut link).is_err(), "enqueue 应在到服务器前断掉");
    }
    assert_eq!(
        state(&sim, 0).requests(&["sending"]).unwrap().len(),
        1,
        "entry=2 应停在 sending"
    );

    // 恢复网络再同步：不能误认旧的 #1 (rejected)，必须排进新条目并落地。
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    assert_eq!(
        server_entries(&sim).len(),
        2,
        "第二次请求必须在服务器排成新条目：{:?}",
        server_entries(&sim)
    );
    assert_eq!(sim.w.server_landings(), vec![v], "第二次请求应成功落地");
    assert_eq!(sim.w.local_entries(&sim.ms[0])[1]["state"], "landed");
}

// S1-B：撤回请求到达服务器前丢包（或 state.db 丢后恢复成 sending），不能误认另一台机器早前
// 被退回的同目标撤回记录。
#[test]
fn s1_dropped_revert_retry_does_not_mistake_other_machines_rejected_revert() {
    let mut sim = Sim::new("s1-rev-retry", 2, 62);
    edit_and_land(&sim, 0, "f0.txt", 1, "from-a");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let landing = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.pass(1, Faults::none(), None).unwrap();

    // M1 先撤回 landing，但被服务器 hook 退回。
    sim.w.deny(true);
    sim.w
        .ok(&sim.ms[1].repo, &["revert", &landing, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[1]);

    // 放开 hook，M0 发起撤回但在到服务器前丢包（sending），恢复后再同步必须真正送上去并撤回。
    sim.w.deny(false);
    sim.w
        .ok(&sim.ms[0].repo, &["revert", &landing, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.drop_req_of = Some("revert".into());
        assert!(m0.pass(&mut link).is_err());
    }
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    assert_ne!(
        sim.w.main_of(&sim.w.server),
        landing,
        "M0 的撤回不能误认 M1 早前被退回的撤回，必须成功落地"
    );
    assert_eq!(
        sim.w.local_entries(&sim.ms[0]).last().unwrap()["state"],
        "landed"
    );
}

// S2-A：同一改动本机多条待发时只发最新一版；以及旧本机项若曾与新版共享过 server_entry，
// 旧本机项被取消时按 request_id 核对，绝不能误杀服务器上的新版。
#[test]
fn s2_only_newest_pending_per_change_sent_and_old_cancel_never_kills_newer_server_entry() {
    let mut sim = Sim::new("s2-newest-only", 1, 63);
    sim.pass(0, Faults::none(), None).unwrap();

    // 场景 1：同一改动两版同时处在待发（模拟并发/遗留产生的双行）-> 只发最新一版 v2。
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = sim.w.change(&sim.ms[0]);
    let v2 = sim.w.edit(&sim.ms[0], "f0.txt", 2, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    let real_entry = sim.w.local_entries(&sim.ms[0])[0]["entry"]
        .as_i64()
        .unwrap();
    // 在 state.db 额外塞入一条旧版 v1 的待发行（entry = real_entry - 1 或不同号）。
    let stale_entry = real_entry + 100;
    state(&sim, 0)
        .ask(Ask {
            entry: stale_entry,
            change: &change,
            version: &v1,
            reverts: "",
            rollback_to: "",
            who: "",
        })
        .unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    let entries = server_entries(&sim);
    assert_eq!(entries.len(), 1, "服务器只应收到最新一版：{entries:?}");
    assert_eq!(entries[0]["version"], v2.as_str(), "必须发最新一版 v2");
    assert_eq!(
        state(&sim, 0).request(stale_entry).unwrap().unwrap().state,
        "canceled",
        "旧版待发行应收尾，不能留到下轮再发"
    );

    // 场景 2：服务器 #1 原位顶替后 request_id 已换成新请求；假若旧请求行仍记着旧的 server_entry=1
    // 并在本机被取消，forward_cancels 按 request_id 核对后绝不能取消服务器上的新版 #1。
    let srv_entry = entries[0]["entry"].as_i64().unwrap();
    let v3 = sim.w.edit(&sim.ms[0], "f0.txt", 3, "v3")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.pass(0, Faults::none(), None).unwrap();
    // 服务器端直接用不同的 request_id 原位把 #1 顶替成 v3。
    let rep = serde_json::json!({
        "op": "enqueue",
        "change": change,
        "version": v3,
        "request_id": "other/req/v3",
    });
    let ans = sim.server.run.request(&rep);
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["entry"], srv_entry, "服务器应原位顶替同一个 entry");
    // 现在本机取消 real_entry（state.db 记的是 v2, sent, server_entry=1），同步后绝不能取消服务器 #1 (v3)。
    sim.w.ok(
        &sim.ms[0].repo,
        &["queue", "cancel", &real_entry.to_string()],
    );
    sim.pass(0, Faults::none(), None).unwrap();
    let entries = server_entries(&sim);
    assert_eq!(
        entries[0]["state"], "queued",
        "服务器 #1 已是新版 v3（request_id 不同），旧请求取消绝不能误杀它：{entries:?}"
    );
    assert_eq!(entries[0]["version"], v3.as_str());
    sim.w.server_queue_run();
    assert_eq!(sim.w.server_landings(), vec![v3], "新版 v3 必须正常落地");
}

// S2-B & S2-C：跨机 revert 不会遮挡本机 sending 取消（不漏取消），且本机取消未达服务器的
// sending revert 绝不会误杀另一台机器在服务器正常排队的同目标 revert。
#[test]
fn s2_cancel_superseded_matches_request_id_and_never_kills_other_machines_revert() {
    let mut sim = Sim::new("s2-superseded-rid", 2, 64);
    let v1 = edit_and_land(&sim, 0, "f0.txt", 1, "v1");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let l1 = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.pass(1, Faults::none(), None).unwrap();

    // 路径 B：M0 发 v2 且 enqueue 丢回答（服务器排 #2），M1 发 revert L1（服务器排 #3），
    // M0 取消 v2 并同步：必须精准取消 #2（v2），且绝不动 M1 的 #3（revert L1）。
    let v2 = edit_and_land(&sim, 0, "f0.txt", 2, "v2");
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.lose_answer_of = Some("enqueue".into());
        assert!(m0.pass(&mut link).is_err());
    }
    sim.w.ok(&sim.ms[1].repo, &["revert", &l1, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();

    let v2_entry = sim.w.local_entries(&sim.ms[0]).last().unwrap()["entry"].to_string();
    sim.w.ok(&sim.ms[0].repo, &["queue", "cancel", &v2_entry]);
    sim.pass(0, Faults::none(), None).unwrap();

    let srv = server_entries(&sim);
    let srv_v2 = srv
        .iter()
        .find(|e| e["version"] == v2.as_str())
        .unwrap_or_else(|| {
            panic!(
                "找不到 v2={v2}；srv={srv:?}；local={:?}",
                sim.w.local_entries(&sim.ms[0])
            )
        });
    let srv_m1_rev = srv
        .iter()
        .find(|e| e["reverts"] == l1.as_str())
        .unwrap_or_else(|| panic!("找不到 revert l1={l1}；srv={srv:?}"));
    assert_eq!(
        srv_v2["state"], "canceled",
        "M0 已取消的 v2 必须在服务器上取消"
    );
    assert_eq!(srv_m1_rev["state"], "queued", "M1 的撤回不能受影响");

    // 路径 C：M0 也发起 revert L1，但在到达服务器前丢包（本机 sending），随后 M0 取消自己的撤回并同步：
    // 绝不能误取消 M1 正在服务器上排着的同目标撤回！
    sim.w.ok(&sim.ms[0].repo, &["revert", &l1, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.drop_req_of = Some("revert".into());
        assert!(m0.pass(&mut link).is_err());
    }
    let m0_rev_entry = sim.w.local_entries(&sim.ms[0]).last().unwrap()["entry"].to_string();
    sim.w
        .ok(&sim.ms[0].repo, &["queue", "cancel", &m0_rev_entry]);
    sim.pass(0, Faults::none(), None).unwrap();

    let srv = server_entries(&sim);
    let srv_m1_rev = srv.iter().find(|e| e["reverts"] == l1.as_str()).unwrap();
    assert_eq!(
        srv_m1_rev["state"], "queued",
        "M0 取消未送达的撤回绝不能误杀 M1 正在排队的撤回：{srv:?}"
    );
    sim.w.server_queue_run();
    assert_eq!(sim.w.server_landings(), vec![v1], "v2 绝不能落地");
    assert_ne!(sim.w.main_of(&sim.w.server), l1, "M1 的撤回应正常落地");
}

// M8：删掉服务器 upstream/server.db（不靠插件重复的 queue_requests）和 7 天请求号表后，
// 仅靠内核 queue.request_id 照样认出 state.db 丢 sending 回到 new 的旧请求。
#[test]
fn m8_kernel_request_id_alone_recognizes_db_loss_without_server_db() {
    let mut sim = Sim::new("m8-kernel-rid", 1, 65);
    sim.pass(0, Faults::none(), None).unwrap();
    let v = edit_and_land(&sim, 0, "f0.txt", 1, "only-kernel");
    sim.w.deny(true);
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.lose_answer_of = Some("enqueue".into());
        assert!(m0.pass(&mut link).is_err());
    }
    sim.w.server_queue_run();

    // 删掉服务器 7 天请求号表和整个 upstream/server.db，并让本机 state.db 丢 sending 回到 new。
    let srv_db = rusqlite::Connection::open(sim.w.server.join("aigit/state.db")).unwrap();
    srv_db.execute("DELETE FROM requests", []).unwrap();
    let up = sim.w.server.join("aigit/upstream");
    for name in ["server.db", "server.db-wal", "server.db-shm"] {
        let _ = std::fs::remove_file(up.join(name));
    }
    state(&sim, 0)
        .db
        .execute("UPDATE requests SET state='new', server_entry=NULL", [])
        .unwrap();

    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    let mine: Vec<_> = server_entries(&sim)
        .into_iter()
        .filter(|e| e["version"] == v.as_str())
        .collect();
    assert_eq!(
        mine.len(),
        1,
        "只靠内核 request_id 就不能重复排队：{mine:?}"
    );
    assert!(
        mine[0]["request_id"]
            .as_str()
            .is_some_and(|s| s.starts_with("up/")),
        "内核队列应直接保存 request_id：{mine:?}"
    );
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["state"], "rejected");
    // 确认 server.db 里不再建 queue_requests 表。
    if up.join("server.db").is_file() {
        let sdb = rusqlite::Connection::open(up.join("server.db")).unwrap();
        let has: i64 = sdb
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='queue_requests'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has, 0, "不再在 server.db 重复建 queue_requests 表");
    }
}

// S3-A：同步在 show_on_server 期间，本机原位换成新版 v2（带新版说明）并跑完 pre_land：
// send_landing 见 move_request 返回 false 必须立即停下，绝不能把旧版 v1 配上 v2 说明发出。
#[test]
fn s3_concurrent_in_place_replace_aborts_stale_send_landing() {
    struct ReplaceDuringShow<'a> {
        inner: FakeLink<'a>,
        on_show: Option<Box<dyn FnOnce() + 'a>>,
        enqueued_versions: Vec<(String, String)>,
    }
    impl Link for ReplaceDuringShow<'_> {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            if req["op"] == "show"
                && let Some(f) = self.on_show.take()
            {
                f();
            }
            if req["op"] == "enqueue" {
                self.enqueued_versions.push((
                    req["version"].as_str().unwrap_or("").to_string(),
                    req["message"].as_str().unwrap_or("").to_string(),
                ));
            }
            self.inner.call(req)
        }
        fn pushes(&mut self) -> Vec<Value> {
            self.inner.pushes()
        }
        fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
            self.inner.push(refspecs)
        }
        fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
            self.inner.fetch(refspecs)
        }
    }

    let mut sim = Sim::new("s3-race-send", 1, 66);
    sim.pass(0, Faults::none(), None).unwrap();
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w
        .ok(&sim.ms[0].wt, &["land", "--no-wait", "-m", "msg-v1"]);
    sim.w.local_queue_run(&sim.ms[0]);

    let v2_slot = std::cell::RefCell::new(String::new());
    let enqueued = {
        let w_ref = &sim.w;
        let m0_mach = sim.ms[0].clone();
        let mut m0 = sim.machine(0);
        let mut link = ReplaceDuringShow {
            inner: FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
            on_show: Some(Box::new(|| {
                let v2 = w_ref.edit(&m0_mach, "f0.txt", 2, "v2")["published"]
                    .as_str()
                    .unwrap()
                    .to_string();
                w_ref.ok(&m0_mach.wt, &["land", "--no-wait", "-m", "msg-v2"]);
                w_ref.local_queue_run(&m0_mach);
                *v2_slot.borrow_mut() = v2;
            })),
            enqueued_versions: vec![],
        };
        m0.pass(&mut link).unwrap();
        link.enqueued_versions
    };
    let v2 = v2_slot.into_inner();
    assert_ne!(v1, v2);
    assert!(
        enqueued.is_empty(),
        "并发原位换版后本轮绝不能发出旧版 v1：{enqueued:?}"
    );
    assert!(server_entries(&sim).is_empty(), "服务器上不能出现淘汰的 v1");

    // 下一轮同步正常把新版 v2 连同 msg-v2 发出并落地。
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    assert_eq!(sim.w.server_landings(), vec![v2]);

    // 场景 2：本机请求在 show_on_server 期间被本机直接取消（state.db 还是 new，尚未跑 forward_cancels）：
    // prepare_send 核对本机条目不再是 waiting，必须中止不发，不能把已取消请求送上服务器。
    let mut sim2 = Sim::new("s3-race-cancel", 1, 69);
    sim2.pass(0, Faults::none(), None).unwrap();
    edit_and_land(&sim2, 0, "f0.txt", 1, "to-cancel");
    let e1 = sim2.w.local_entries(&sim2.ms[0])[0]["entry"]
        .as_i64()
        .unwrap();
    let enqueued2 = {
        let w_ref = &sim2.w;
        let repo = sim2.ms[0].repo.clone();
        let mut m0 = sim2.machine(0);
        let mut link = ReplaceDuringShow {
            inner: FakeLink::new(&sim2.net, &sim2.server, m0.run.clone()),
            on_show: Some(Box::new(move || {
                w_ref.ok(&repo, &["queue", "cancel", &e1.to_string()]);
            })),
            enqueued_versions: vec![],
        };
        m0.pass(&mut link).unwrap();
        link.enqueued_versions
    };
    assert!(
        enqueued2.is_empty(),
        "并发本机取消后绝不能再把请求发往服务器：{enqueued2:?}"
    );
    assert!(server_entries(&sim2).is_empty());
}

// S3-B：canceling 先查本机那条：本机已经原位换成新版 v2 时绝不取消 v2；
// 本机已经结束（如 rejected）时直接把这一行从 canceling 收掉，不永远卡死。
#[test]
fn s3_canceling_checks_local_version_and_closes_already_ended_entry() {
    let mut sim = Sim::new("s3-canceling", 1, 67);
    sim.pass(0, Faults::none(), None).unwrap();

    // 场景 1：state.db 停在 (entry=1, v1, canceling)，本机已原位换成 v2（queued，尚未跑 pre-land）。
    let v1 = edit_and_land(&sim, 0, "f0.txt", 1, "v1");
    let entry1 = sim.w.local_entries(&sim.ms[0])[0]["entry"]
        .as_i64()
        .unwrap();
    state(&sim, 0)
        .move_request(entry1, &v1, "new", "canceling", None, "")
        .unwrap();
    let v2 = sim.w.edit(&sim.ms[0], "f0.txt", 2, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["version"], v2.as_str());
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["state"], "queued");

    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        aigit_upstream::up::check_requests(&mut m0, &mut link).unwrap();
    }
    assert_eq!(
        sim.w.local_entries(&sim.ms[0])[0]["state"],
        "queued",
        "本机已原位换成新版 v2，canceling 绝不能误取消它"
    );
    assert_eq!(
        state(&sim, 0).request(entry1).unwrap().unwrap().state,
        "canceled",
        "旧的 canceling 行应收掉"
    );

    // 场景 2：本机条目已处于 rejected，state.db 仍记着 canceling -> check_requests 直接收掉。
    sim.w.local_queue_run(&sim.ms[0]);
    sim.w.deny(true);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["state"], "rejected");
    state(&sim, 0)
        .db
        .execute(
            "UPDATE requests SET state='canceling' WHERE entry=?1",
            [entry1],
        )
        .unwrap();
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        aigit_upstream::up::check_requests(&mut m0, &mut link).unwrap();
    }
    assert!(
        state(&sim, 0).requests(&["canceling"]).unwrap().is_empty(),
        "本机已结束的条目不能永远停在 canceling"
    );
}

// M9 第 3 点：从未送出过（new）的请求被原位换版时，不写 superseded，也不会命中服务器旧 landed 触发 cancel_late。
#[test]
fn m9_replacing_unsent_new_request_records_no_superseded_and_no_false_cancel_late() {
    let mut sim = Sim::new("m9-unsent-sup", 1, 68);
    let start = sim.w.main_of(&sim.w.server);
    let v1 = edit_and_land(&sim, 0, "f0.txt", 1, "v1");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    // 服务器用 revert --to start 退回（rollback 的 change_id 为空，show(C)["queue"] 仍是旧 #1 landed）。
    sim.w
        .ok(&sim.w.server, &["revert", "--to", &start, "--no-wait"]);
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();

    // 断网下请求落 v1（new，未送出），紧接着发 v2 并原位替换。
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    let v2 = edit_and_land(&sim, 0, "f0.txt", 2, "v2");
    assert!(
        state(&sim, 0).superseded().unwrap().is_empty(),
        "未送出（new）的请求原位换版绝不能记 superseded：{:?}",
        state(&sim, 0).superseded().unwrap()
    );

    // 联网同步：不产生任何 cancel_late 警报，v2 正常落地。
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(
        !alarm_kinds(&sim, 0)
            .iter()
            .any(|k| k.starts_with("cancel_late:")),
        "绝不能产生假的 cancel_late 警报：{:?}",
        alarm_kinds(&sim, 0)
    );
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(sim.w.server_landings().contains(&v2));
    assert_ne!(v1, v2);
}
