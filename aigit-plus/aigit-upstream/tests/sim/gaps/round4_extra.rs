//! 第四轮审查修补（S6、S7、M11、L5）的模拟测试。

use crate::net::{FakeLink, Faults};
use crate::world::Sim;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::State;
use serde_json::{Value, json};

fn state(sim: &Sim, i: usize) -> State {
    State::open(&sim.ms[i].repo.join(".git/aigit")).unwrap()
}

fn server_entries(sim: &Sim) -> Vec<Value> {
    let q = sim.w.ok(&sim.w.server, &["queue", "ls", "--all"]);
    q["entries"].as_array().cloned().unwrap_or_default()
}

fn land_on_server(
    sim: &mut Sim,
    i: usize,
    file: &str,
    line: usize,
    text: &str,
) -> (String, String) {
    let m = &sim.ms[i];
    let v = sim.w.edit(m, file, line, text)["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&m.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(m);
    sim.pass(i, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(i, Faults::none(), None).unwrap();
    (v, sim.w.main_of(&sim.w.server))
}

// S6：退回主干（revert --to）不论送过没有（sending/恢复）还是 hello 到 revert 之间主干前进，
// 都必须带着本机记的 upto，服务器见主干已变以 main_moved 拒收，绝不误退未见过的新落地。
#[test]
fn s6_rollback_always_sends_upto_on_retry_and_concurrent_main_advance() {
    // 场景 A：sending 重试（首次在到达服务器前断掉），期间 M0 落了 l2。
    let mut sim = Sim::new("s6-rb-sending", 2, 71);
    let start = sim.w.main_of(&sim.w.server);
    let (_, l1) = land_on_server(&mut sim, 0, "f0.txt", 1, "first");
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[1].repo), l1);

    sim.w
        .ok(&sim.ms[1].repo, &["revert", "--to", &start, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);
    {
        let mut m1 = sim.machine(1);
        let mut link = FakeLink::new(&sim.net, &sim.server, m1.run.clone());
        link.drop_req_of = Some("revert".into());
        assert!(m1.pass(&mut link).is_err());
    }
    assert_eq!(state(&sim, 1).requests(&["sending"]).unwrap().len(), 1);

    // M0 落地 l2。
    let (_, l2) = land_on_server(&mut sim, 0, "f1.txt", 1, "second");
    // M1 恢复同步：虽然已是 sending，仍必须带 upto=l1，被服务器以 main_moved 拒收。
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.w.local_queue_run(&sim.ms[1]);
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        l2,
        "sending 重试退回不能误退 l2"
    );
    assert_eq!(sim.w.local_entries(&sim.ms[1])[0]["state"], "rejected");

    // 场景 B：hello 返回时服务器仍是 l1，在 hello 和 revert RPC 之间 M0 落了 l2（TOCTOU 竞态）。
    let mut sim = Sim::new("s6-rb-toctou", 2, 72);
    let start = sim.w.main_of(&sim.w.server);
    let (_, l1) = land_on_server(&mut sim, 0, "f0.txt", 1, "first");
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[1].repo), l1);

    sim.w
        .ok(&sim.ms[1].repo, &["revert", "--to", &start, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);

    // 准备 M0 的 l2 先排进服务器队列（尚未 run），在 M1 发 revert RPC 前一瞬间跑服务器队列落 l2。
    sim.w.edit(&sim.ms[0], "f1.txt", 1, "second");
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();

    struct AdvanceBeforeRevert<'a> {
        inner: FakeLink<'a>,
        on_revert: Option<Box<dyn FnOnce() + 'a>>,
        saw_upto: Option<String>,
    }
    impl Link for AdvanceBeforeRevert<'_> {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            if req["op"] == "revert" {
                self.saw_upto = req["upto"].as_str().map(String::from);
                if let Some(f) = self.on_revert.take() {
                    f();
                }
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

    let w_ref = &sim.w;
    let mut m1 = sim.machine(1);
    let mut link = AdvanceBeforeRevert {
        inner: FakeLink::new(&sim.net, &sim.server, m1.run.clone()),
        on_revert: Some(Box::new(|| {
            w_ref.server_queue_run();
        })),
        saw_upto: None,
    };
    m1.pass(&mut link).unwrap();
    let l2 = sim.w.main_of(&sim.w.server);
    assert_ne!(l2, l1);
    assert_eq!(
        link.saw_upto.as_deref(),
        Some(l1.as_str()),
        "send_rollback 必须把 upto 发给服务器"
    );
    sim.w.server_queue_run();
    sim.w.local_queue_run(&sim.ms[1]);
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        l2,
        "hello 与 revert 之间服务器前进时绝不能误退 l2"
    );
    assert_eq!(sim.w.local_entries(&sim.ms[1])[0]["state"], "rejected");

    // 场景 C：state.db 被删后经 recover_waiting 恢复成 sending，期间服务器前进到 l2，
    // 仍必须带本机中心记的 upto=l1，被服务器以 main_moved 拒收。
    let mut sim = Sim::new("s6-rb-recover", 2, 77);
    let start = sim.w.main_of(&sim.w.server);
    let (_, l1) = land_on_server(&mut sim, 0, "f0.txt", 1, "first");
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[1].repo), l1);
    sim.w
        .ok(&sim.ms[1].repo, &["revert", "--to", &start, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);
    let up = sim.ms[1].repo.join(".git/aigit/upstream");
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(up.join(name));
    }
    let (_, l2) = land_on_server(&mut sim, 0, "f1.txt", 1, "second");
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.w.local_queue_run(&sim.ms[1]);
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        l2,
        "state.db 丢失经 recover_waiting 恢复后的退回也绝不能误退 l2"
    );
    assert_eq!(sim.w.local_entries(&sim.ms[1])[0]["state"], "rejected");
}

// S7：服务器落地后在本机同步前被 revert 或 git 退回，本机那条不能永远卡在 waiting，
// 必须给出明确拒绝原因收尾，且之后同版本再次请求落地必须畅通。
#[test]
fn s7_server_landed_then_reverted_or_rewound_finishes_local_entry_and_allows_retry() {
    // 场景 A：服务器落地 L1 后紧接着被 revert（R1），本机才第一次同步。
    // 先让 M1 在服务器落一个无关文件，确保服务器 L1 的父提交和本机候选不同（100% 确定复现 S7）。
    let mut sim = Sim::new("s7-reverted", 2, 73);
    sim.pass(0, Faults::none(), None).unwrap();
    let _v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    land_on_server(&mut sim, 1, "f3.txt", 1, "other-machine");
    sim.pass(0, Faults::none(), None).unwrap();

    // 服务器落 L1，再立刻 revert L1 -> R1。
    sim.w.server_queue_run();
    let l1 = sim.w.main_of(&sim.w.server);
    sim.w.ok(&sim.w.server, &["revert", &l1, "--no-wait"]);
    sim.w.server_queue_run();

    // 本机同步并跑本机队列：entry=1 不能永远卡在 waiting。
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    let local = sim.w.local_entries(&sim.ms[0]);
    assert_eq!(
        local[0]["state"], "rejected",
        "服务器落了又被撤回时本机条必须明确拒绝收尾，不能卡在 waiting：{local:?}"
    );
    let msg = local[0]["detail"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("撤回") || msg.contains("退回"),
        "拒绝原因应说明落地已被撤回或退回：{msg}"
    );

    // 同版本再次请求落地：必须能排成新条目并在服务器落地。
    let re = sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    assert_ne!(re["entry"], local[0]["entry"], "同版本重提必须是新排队号");
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.local_entries(&sim.ms[0])[1]["state"],
        "landed",
        "同版本重提应正常落地"
    );

    // 场景 B：服务器落地 L1 后被管理员 git 退回 start，本机才第一次同步。
    let mut sim = Sim::new("s7-rewound", 1, 74);
    let start = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.w
        .git(&sim.w.server, &["update-ref", "refs/heads/main", &start]);
    sim.w
        .git(&sim.w.server, &["update-ref", "refs/aigit/main", &start]);

    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    let local = sim.w.local_entries(&sim.ms[0]);
    assert_eq!(
        local[0]["state"], "rejected",
        "服务器落了又被 git 退回时本机条不能卡在 waiting：{local:?}"
    );

    // 同版本重提能正常落地。
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v1]);
}

// M11：断线重连、新 hello 推进会话代数后，旧连接晚到的写请求被服务器拒绝（stale_session）；
// 同时对未在服务器上找到、可能仍在路上的 superseded 记录保留宽限期，下轮补取消。
#[test]
fn m11_stale_session_writes_refused_and_late_in_flight_superseded_still_canceled() {
    let mut sim = Sim::new("m11-session", 1, 75);
    sim.pass(0, Faults::none(), None).unwrap();
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = sim.w.change(&sim.ms[0]);
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);

    // 捕获会话 1 发出的 enqueue 请求（及所属服务器连接会话）并模拟它延迟超时。
    struct DelayEnqueue<'a> {
        inner: FakeLink<'a>,
        captured: Option<(aigit_upstream::server::ConnSession, Value)>,
    }
    impl Link for DelayEnqueue<'_> {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            if req["op"] == "enqueue" {
                self.captured = Some((self.inner.session.clone(), req));
                return Err(aigit_upstream::link::LinkError::Timeout);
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

    let (mut old_sess, captured) = {
        let mut m0 = sim.machine(0);
        let mut link = DelayEnqueue {
            inner: FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
            captured: None,
        };
        assert!(m0.pass(&mut link).is_err());
        link.captured.expect("应捕获到 enqueue 请求")
    };
    assert!(
        captured.get("session").is_none(),
        "客户端不再给写请求盖章，会话只在服务器入口把关：{captured}"
    );
    assert!(
        old_sess.epoch.is_some(),
        "服务器连接会话应记录代数：{old_sess:?}"
    );

    // 本机取消 entry=1 并重连同步（推进到会话 2）：此时服务器上还没有 entry，
    // superseded 尚未命中，绝不能立刻清掉。
    let entry1 = sim.w.local_entries(&sim.ms[0])[0]["entry"]
        .as_i64()
        .unwrap();
    sim.w
        .ok(&sim.ms[0].repo, &["queue", "cancel", &entry1.to_string()]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        state(&sim, 0).superseded().unwrap().len(),
        1,
        "服务器上未找到且可能仍在途时，不能贸然清掉 superseded"
    );

    // 旧会话 1 的 enqueue 晚到服务器：必须被 stale_session 拒绝，队列保持为空。
    let late_ans = sim.server.handle_in_session(&mut old_sess, &captured);
    assert_eq!(late_ans["ok"], false, "旧会话写必须被拒：{late_ans}");
    assert_eq!(late_ans["error"], "stale_session", "{late_ans}");
    assert!(server_entries(&sim).is_empty(), "被拒的旧请求不能进队列");

    // 即使旧 serve 早已派生的子进程 aigit request 在新 hello 后才落库（绕过 session 检查），
    // 因为 superseded 没有被贸然清除，下一次同步照样按精确 request_id 把它取消掉。
    let id = sim.machine(0).machine_id().unwrap().unwrap();
    let req_id = format!("up/{id}/{entry1}/{v1}");
    let raw = json!({
        "op": "enqueue",
        "change": change,
        "version": v1,
        "request_id": req_id,
    });
    let late_subproc = sim.server.run.request(&raw);
    assert_eq!(late_subproc["ok"], true, "{late_subproc}");
    assert_eq!(server_entries(&sim).len(), 1);

    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        server_entries(&sim)[0]["state"],
        "canceled",
        "保留的 superseded 必须在下轮同步取消晚到的子进程入队"
    );
    assert!(
        state(&sim, 0).superseded().unwrap().is_empty(),
        "取消成功后应清理 superseded"
    );
    sim.w.server_queue_run();
    assert!(sim.w.server_landings().is_empty());
}

// M11（真实 serve 进程）：两个 `aigit-upstream serve` 进程同台机器先后 hello，
// 旧连接晚到的写被 serve 按旧代数盖章并被服务器以 stale_session 拒绝。
#[test]
fn m11_real_serve_processes_reject_stale_session_writes() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let mut sim = Sim::new("m11-serve-pipe", 1, 78);
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = sim.w.change(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    let id = sim.machine(0).machine_id().unwrap().unwrap();
    let spawn_serve = || {
        let mut cmd = sim
            .w
            .cmd(std::path::Path::new(crate::common::UPSTREAM), &sim.w.server);
        cmd.args(["serve", sim.w.server.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        (child, stdin, stdout)
    };
    let send_line = |stdin: &mut std::process::ChildStdin,
                     stdout: &mut BufReader<std::process::ChildStdout>,
                     req: Value|
     -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "serve 提前退出");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("push").is_none() {
                return v;
            }
        }
    };
    let (mut c1, mut in1, mut out1) = spawn_serve();
    let (mut c2, mut in2, mut out2) = spawn_serve();
    let site = aigit_upstream::identity::client_site(
        &aigit_plugin_kit::git::Git::discover(&sim.ms[0].repo, false).unwrap(),
    );
    let h1 = send_line(
        &mut in1,
        &mut out1,
        json!({"call": 1, "op": "hello", "machine": id, "since": null, "site": site}),
    );
    let h2 = send_line(
        &mut in2,
        &mut out2,
        json!({"call": 1, "op": "hello", "machine": id, "since": null, "site": site}),
    );
    assert!(
        h2["session"].as_i64().unwrap() > h1["session"].as_i64().unwrap(),
        "新 hello 必须推进会话代数：h1={h1} h2={h2}"
    );
    let old_write = send_line(
        &mut in1,
        &mut out1,
        json!({"call": 2, "op": "enqueue", "change": change, "version": v1}),
    );
    assert_eq!(
        old_write["ok"], false,
        "旧 serve 连接写必须被拒：{old_write}"
    );
    assert_eq!(old_write["error"], "stale_session", "{old_write}");
    drop(in1);
    drop(in2);
    let _ = c1.wait();
    let _ = c2.wait();
}

// L5：send_landing / send_revert 在 hello 之后、show 之前发现服务器已经落地/撤回时，
// 必须清掉 m.server_main，本轮 follow_main 立刻拉回新主干，不延迟到下一轮。
#[test]
fn l5_already_landed_in_send_landing_and_send_revert_follows_main_same_pass() {
    struct LandOnShow<'a> {
        inner: FakeLink<'a>,
        on_show: Option<Box<dyn FnOnce() + 'a>>,
    }
    impl Link for LandOnShow<'_> {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            if req["op"] == "show"
                && let Some(f) = self.on_show.take()
            {
                f();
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

    // 场景 1：send_landing。
    let mut sim = Sim::new("l5-land", 1, 76);
    let v1 = sim.w.edit(&sim.ms[0], "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = sim.w.change(&sim.ms[0]);
    // 先把 v1 发上服务器，本机再发起 land（未送出）。
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);

    // hello 缓存旧主干；在 send_landing 调 show 前一瞬间，服务器直接落了 v1。
    let w_ref = &sim.w;
    let c_clone = change.clone();
    let v_clone = v1.clone();
    {
        let mut m0 = sim.machine(0);
        let mut link = LandOnShow {
            inner: FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
            on_show: Some(Box::new(move || {
                let req = json!({"op": "enqueue", "change": c_clone, "version": v_clone});
                assert_eq!(
                    w_ref
                        .aigit_in(&w_ref.server, &["request"], Some(&req.to_string()))
                        .code,
                    0
                );
                w_ref.server_queue_run();
            })),
        };
        m0.pass(&mut link).unwrap();
    }
    let l1 = sim.w.main_of(&sim.w.server);
    assert_eq!(
        sim.w.main_of(&sim.ms[0].repo),
        l1,
        "send_landing 见到已落地后应清 m.server_main，本轮立刻跟上主干"
    );

    // 场景 2：send_revert。
    sim.w.ok(&sim.ms[0].repo, &["revert", &l1, "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    let w_ref = &sim.w;
    let l1_clone = l1.clone();
    {
        let mut m0 = sim.machine(0);
        let mut link = LandOnShow {
            inner: FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
            on_show: Some(Box::new(move || {
                w_ref.ok(&w_ref.server, &["revert", &l1_clone, "--no-wait"]);
                w_ref.server_queue_run();
            })),
        };
        m0.pass(&mut link).unwrap();
    }
    let r1 = sim.w.main_of(&sim.w.server);
    assert_ne!(r1, l1);
    assert_eq!(
        sim.w.main_of(&sim.ms[0].repo),
        r1,
        "send_revert 见到已撤回后应清 m.server_main，本轮立刻跟上主干"
    );
}
