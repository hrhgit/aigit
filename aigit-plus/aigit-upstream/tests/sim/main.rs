//! 多机同步的模拟：服务器那一端和几台机器在同一个进程里，之间是一张假网络
//! （`net.rs`）。`docs/plus/upstream/README.md` “要测的情况”4、9、10 的确定测试，以及
//! 随机组合的场景（`scenario.rs`）。出错时打印种子，`UPSTREAM_SIM_SEED=<种子>`
//! 重放同一个场景。

#[path = "../common/mod.rs"]
mod common;
mod gaps;
mod invariants;
mod net;
mod scenario;
mod world;

use net::Faults;
use world::Sim;

fn seeds(default: u64, long: u64) -> Vec<u64> {
    if let Ok(s) = std::env::var("UPSTREAM_SIM_SEED") {
        return vec![s.trim().parse().expect("UPSTREAM_SIM_SEED 要写一个整数")];
    }
    let n = if common::expensive() { long } else { default };
    (1..=n).map(|i| i * 7919).collect()
}

// 随机组合：默认级少量，全量级大量。
#[test]
fn random_scenarios_keep_the_four_rules() {
    let long = common::expensive();
    let (machines, steps) = if long { (3, 60) } else { (2, 30) };
    for seed in seeds(1, 12) {
        scenario::run(seed, machines, steps);
    }
}

/// 机器 `i` 改一行、请求落地（本机回答还要等）。
fn work(sim: &Sim, i: usize, file: &str, text: &str) -> String {
    let m = &sim.ms[i];
    let v = sim.w.edit(m, file, 1, text)["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&m.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(m);
    v
}

fn server_entries_for(sim: &Sim, version: &str) -> usize {
    let q = sim.w.ok(&sim.w.server, &["queue", "ls", "--all"]);
    let list = q["entries"].as_array().cloned().unwrap_or_default();
    list.iter().filter(|e| e["version"] == version).count()
}

// 4. 送上去之后、拿到回答之前断了：重连后不重复排队，落了的照样认出来。
// 早先延迟的同一个请求后来又到了服务器，也不多排。
#[test]
fn answer_lost_after_enqueue_queues_once() {
    let mut sim = Sim::new("lost-answer", 1, 4);
    let v = work(&sim, 0, "f0.txt", "a");
    let mut m = sim.machine(0);
    let mut link = net::FakeLink::new(&sim.net, &sim.server, m.run.clone());
    link.lose_answer_of = Some("enqueue".into());
    let r = m.pass(&mut link);
    assert_eq!(r.map_err(|e| e.code).err().as_deref(), Some("offline"));
    assert_eq!(server_entries_for(&sim, &v), 1, "送上去了");
    // 同一个请求晚到一次。
    let local = sim.w.local_entries(&sim.ms[0]);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0]["state"], "waiting");
    let id = m.machine_id().unwrap().unwrap();
    sim.net.borrow_mut().late.push((
        link.session.clone(),
        serde_json::json!({
            "op": "enqueue", "change": local[0]["change"], "version": v,
            "request_id": format!("up/{id}/{}/land/{v}", local[0]["entry"]),
        }),
    ));
    sim.pass(0, Faults::none(), None).unwrap();
    sim.net.borrow_mut().faults = Faults::none();
    let late = std::mem::take(&mut sim.net.borrow_mut().late);
    for (mut old_sess, old) in late {
        sim.server.handle_in_session(&mut old_sess, &old);
    }
    assert_eq!(server_entries_for(&sim, &v), 1, "不重复排队");
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.local_entries(&sim.ms[0])[0]["state"], "landed");
    sim.check();
}

// 10. 本机服务在送到一半、拿到一半时被杀掉再起来：不丢、不重复排队、不重复跑信。
// 每一轮在同步的第 k 步杀掉，k 从 0 往上走。
#[test]
fn killed_mid_sync_loses_and_repeats_nothing() {
    let mut sim = Sim::new("kill", 2, 10);
    let rounds = if common::expensive() { 24 } else { 8 };
    let stride = if common::expensive() { 1 } else { 3 };
    for round in 0..rounds {
        let text = format!("r{round}");
        work(&sim, 0, &format!("f{}.txt", round % 4), &text);
        sim.w
            .edit(&sim.ms[1].clone(), "f3.txt", 5 + round % 5, &text);
        // 给 alpha 的目录放一封信（改动送上去了才放得进）。
        let change = sim.w.change(&sim.ms[0]);
        let tag = format!("mail{round}");
        if let Ok(v) = sim.at(&change, &["count", &tag])
            && let Some(id) = v["mail"].as_i64()
        {
            sim.mail.push((id, tag));
        }
        let _ = sim.pass(0, Faults::none(), Some(round * stride));
        sim.check();
        let _ = sim.pass(1, Faults::none(), Some(round * stride));
        sim.check();
        sim.w.server_queue_run();
        sim.pass(0, Faults::none(), None).unwrap();
        sim.pass(1, Faults::none(), None).unwrap();
        sim.check();
    }
    sim.stabilize();
}

// 9. 一批改动的最新一版一次问（`latest`）：拿别的机器的改动时，服务器只被问一次
// `latest`，不按改动一个一个 `show`；送本机改动时本机也一样。落地请求的说明和
// `files` 照本机那条送上去，服务器上的落地提交列出改了的文件。
#[test]
fn a_sync_asks_for_a_batch_at_once() {
    let mut sim = Sim::new("batch", 2, 5);
    for k in 0..3 {
        let dir = sim.w.root.join(format!("alpha-b{k}"));
        sim.w
            .ok(&sim.ms[0].repo, &["connect", dir.to_str().unwrap()]);
        let m = common::Mach {
            wt: dir,
            ..sim.ms[0].clone()
        };
        sim.w.edit(&m, &format!("f{k}.txt"), 2, &format!("b{k}"));
    }
    sim.pass(0, Faults::none(), None).unwrap();
    let ops = |sim: &Sim| std::mem::take(&mut sim.net.borrow_mut().ops);
    let up = ops(&sim);
    assert_eq!(up.iter().filter(|o| *o == "publish").count(), 3, "{up:?}");
    assert!(!up.iter().any(|o| o == "show"), "{up:?}");
    sim.pass(1, Faults::none(), None).unwrap();
    let down = ops(&sim);
    assert_eq!(
        down.iter().filter(|o| *o == "latest").count(),
        1,
        "{down:?}"
    );
    assert!(!down.iter().any(|o| o == "show"), "{down:?}");
    let imported = sim.w.ok(&sim.ms[1].repo, &["ls"]);
    assert_eq!(
        imported["changes"].as_array().unwrap().len(),
        3,
        "{imported}"
    );

    // A landing asked with a message and `files`.
    let m = sim.ms[0].clone();
    let v = sim.w.edit(&m, "f3.txt", 2, "landed")["published"].clone();
    let change = sim.w.change(&m);
    let req = serde_json::json!({"op": "enqueue", "change": change, "version": v,
        "message": "alpha", "files": 3});
    let r = sim.w.aigit_in(&m.wt, &["request"], Some(&req.to_string()));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    sim.w.local_queue_run(&m);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let subject = sim.w.git(
        &sim.w.server,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    );
    assert_eq!(subject, "alpha：f3.txt");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.check();
}

// 9. 量一次同步的时间、送和拿的数据量随改动数怎么长。闲着时的一次同步不随
// 改动数变多；有活时大致跟着改了的改动数走。
#[test]
fn sync_cost_follows_what_changed() {
    let per = if common::expensive() { 20 } else { 4 };
    let mut sim = Sim::new("cost", 3, 20);
    let mut idle = vec![];
    for round in 0..2 {
        let start = std::time::Instant::now();
        for i in 0..3 {
            for k in 0..per {
                let wt = sim.ms[i].wt.clone();
                let dir = sim.w.root.join(format!("{}-c{round}-{k}", sim.ms[i].name));
                sim.w
                    .ok(&sim.ms[i].repo, &["connect", dir.to_str().unwrap()]);
                let m = common::Mach {
                    wt: dir,
                    ..sim.ms[i].clone()
                };
                sim.w.edit(
                    &m,
                    &format!("f{}.txt", k % 4),
                    1 + (i * 3 + k) % 10,
                    &format!("{i}-{k}-{round}"),
                );
                let _ = wt;
            }
        }
        let made = start.elapsed();
        let before = (
            sim.net.borrow().calls,
            sim.net.borrow().bytes_up,
            sim.net.borrow().bytes_down,
        );
        let start = std::time::Instant::now();
        for i in 0..3 {
            sim.pass(i, Faults::none(), None).unwrap();
        }
        for i in 0..3 {
            sim.pass(i, Faults::none(), None).unwrap();
        }
        let busy = start.elapsed();
        let after = (
            sim.net.borrow().calls,
            sim.net.borrow().bytes_up,
            sim.net.borrow().bytes_down,
        );
        let start = std::time::Instant::now();
        let c0 = sim.net.borrow().calls;
        sim.pass(0, Faults::none(), None).unwrap();
        let idle_calls = sim.net.borrow().calls - c0;
        idle.push(idle_calls);
        eprintln!(
            "3 台机器、每台 {per} 个改动（第 {round} 轮，造改动 {made:?}）：两遍同步 {busy:?}，{} 次请求，上行 {} 字节，下行 {} 字节；闲着同步一次 {:?}、{idle_calls} 次请求",
            after.0 - before.0,
            after.1 - before.1,
            after.2 - before.2,
            start.elapsed()
        );
    }
    assert_eq!(idle[0], idle[1], "闲着时的一次同步不随改动数变多：{idle:?}");
    assert!(idle[0] <= 6, "闲着时只问几句：{idle:?}");
    sim.check();
}

// 模拟跑信中途崩溃（state='running'）：绝不重跑，如实回报 aborted 并出现在服务器 alarms。
#[test]
fn crashed_mid_mail_reports_aborted_and_alarms() {
    let mut sim = Sim::new("sim-mail-crash", 1, 77);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let change = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();
    let v = sim.at(&change, &["count", "crash-tag"]).unwrap();
    let id = v["mail"].as_i64().unwrap();
    let box_id = aigit_upstream::mail::MailBox::open(&data)
        .unwrap()
        .box_id()
        .unwrap();
    // 模拟 mark_mail_taken 写下 'taken' 后立刻被杀。
    let st = aigit_upstream::local::State::open(&sim.ms[0].repo.join(".git/aigit")).unwrap();
    st.mark_mail_taken(&box_id, id).unwrap();

    sim.pass(0, Faults::none(), None).unwrap();
    assert!(sim.w.count_log().is_empty(), "中断的信不能再跑");
    assert!(
        st.mail_entry(&box_id, id).unwrap().is_none(),
        "回报确认后本机应删掉待报结果"
    );
    let srv = sim
        .w
        .aigit(&sim.w.server, &["upstream", "status", "--json"])
        .json;
    assert!(
        srv["alarms"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["mail"] == id && x["state"] == "aborted")),
        "服务器 alarms 应包含 aborted 信：{srv}"
    );
}

struct FaultLink<'a> {
    inner: net::FakeLink<'a>,
    fail_publish: Option<&'static str>,
    wrong_protocol: bool,
    busy_latest_once: bool,
    busy_old_show_once: bool,
}

impl<'a> FaultLink<'a> {
    fn new(inner: net::FakeLink<'a>) -> Self {
        Self {
            inner,
            fail_publish: None,
            wrong_protocol: false,
            busy_latest_once: false,
            busy_old_show_once: false,
        }
    }
}

impl aigit_upstream::link::Link for FaultLink<'_> {
    fn call(
        &mut self,
        req: serde_json::Value,
    ) -> aigit_upstream::link::LinkResult<serde_json::Value> {
        use serde_json::{Value, json};
        match req["op"].as_str() {
            Some("hello") if self.wrong_protocol => {
                return Ok(json!({"ok": true, "protocol": 999, "main": ""}));
            }
            Some("publish") if self.fail_publish.is_some() => {
                let code = self.fail_publish.unwrap();
                return Ok(
                    json!({"ok": false, "error": code, "message": format!("注入的 publish 失败（{code}）")}),
                );
            }
            Some("latest") if self.busy_latest_once => {
                self.busy_latest_once = false;
                if req["open"] == true {
                    return Ok(
                        json!({"ok": false, "error": "busy", "message": "注入的 latest(open) 忙"}),
                    );
                }
                let ids = req["ids"].as_array().cloned().unwrap_or_default();
                let items: Vec<Value> = ids
                    .into_iter()
                    .map(|id| {
                        json!({"id": id, "ok": false, "error": "busy", "message": "注入的 latest 单项忙"})
                    })
                    .collect();
                return Ok(json!({"ok": true, "changes": items}));
            }
            Some("latest") if self.busy_old_show_once => {
                return Ok(
                    json!({"ok": false, "error": "usage", "message": "旧服务器不认 latest"}),
                );
            }
            Some("show") if self.busy_old_show_once => {
                self.busy_old_show_once = false;
                return Ok(json!({"ok": false, "error": "busy", "message": "注入的 show 忙"}));
            }
            _ => {}
        }
        self.inner.call(req)
    }

    fn pushes(&mut self) -> Vec<serde_json::Value> {
        self.inner.pushes()
    }

    fn push(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
        self.inner.push(refspecs)
    }

    fn fetch(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
        self.inner.fetch(refspecs)
    }
}

// 警报与恢复回归：protocol 不匹配进 alarms，协议对上后清除。
#[test]
fn protocol_mismatch_alarms_and_clears_on_recovery() {
    let sim = Sim::new("alarm-protocol", 1, 88);
    let mut m = sim.machine(0);
    let mut link = FaultLink::new(net::FakeLink::new(&sim.net, &sim.server, m.run.clone()));
    link.wrong_protocol = true;
    let err = m.pass(&mut link).unwrap_err();
    assert_eq!(err.code, "protocol");
    assert!(
        m.state
            .alarms()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k == "protocol"),
        "protocol 错误应记警报"
    );
    link.wrong_protocol = false;
    m.pass(&mut link).unwrap();
    assert!(
        !m.state
            .alarms()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k == "protocol"),
        "重连成功后应清除 protocol 警报"
    );
}

// 警报与恢复回归：send:<change> 失败记警报，下次成功送上去后清除；
// 瞬时错（busy / stale_session）按 reaction::classify 不记 send:<change>，留待下轮重发。
#[test]
fn send_alarm_clears_after_successful_retry() {
    let sim = Sim::new("alarm-send", 1, 89);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "alpha-1");
    let ca = sim.w.change(&sim.ms[0]);
    let mut m = sim.machine(0);
    let mut link = FaultLink::new(net::FakeLink::new(&sim.net, &sim.server, m.run.clone()));
    link.fail_publish = Some("invalid");
    m.pass(&mut link).unwrap();
    let alarm_key = format!("send:{ca}");
    assert!(
        m.state
            .alarms()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k == &alarm_key),
        "publish 失败应记 send:<change> 警报"
    );
    link.fail_publish = None;
    m.pass(&mut link).unwrap();
    assert!(
        !m.state
            .alarms()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k == &alarm_key),
        "后续发送成功后应清除 send:<change> 警报"
    );
}

#[test]
fn publish_transient_errors_do_not_write_send_alarm_and_retry_next_round() {
    let sim = Sim::new("alarm-send-transient", 1, 93);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "alpha-transient");
    let ca = sim.w.change(&sim.ms[0]);
    let alarm_key = format!("send:{ca}");
    let mut m = sim.machine(0);
    let mut link = FaultLink::new(net::FakeLink::new(&sim.net, &sim.server, m.run.clone()));

    for code in ["busy", "stale_session"] {
        link.fail_publish = Some(code);
        let rep = m.pass(&mut link).unwrap();
        assert_eq!(rep.sent_versions, 0, "瞬时错 {code} 本轮未送出");
        assert!(
            !m.state
                .alarms()
                .unwrap()
                .iter()
                .any(|(k, _, _)| k == &alarm_key),
            "publish 遇瞬时错 {code} 不得写 send:<change> 警报：{:?}",
            m.state.alarms().unwrap()
        );
    }

    link.fail_publish = None;
    let rep = m.pass(&mut link).unwrap();
    assert_eq!(rep.sent_versions, 1, "恢复后下一轮应成功补送版本");
    assert!(m.state.alarms().unwrap().is_empty());
}

// 恢复回归：同步遇服务器 latest/show 暂时 busy 不吞错、不丢改动，恢复后下次同步能拿进来。
#[test]
fn down_dirty_survives_busy_latest_and_show() {
    let mut sim = Sim::new("alarm-down-busy", 2, 90);
    sim.w.edit(&sim.ms[1], "f1.txt", 1, "beta-1");
    let cb = sim.w.change(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();
    let mut m = sim.machine(0);
    let mut link = FaultLink::new(net::FakeLink::new(&sim.net, &sim.server, m.run.clone()));
    link.busy_latest_once = true;
    link.busy_old_show_once = true;
    // 第一次：latest 返回 busy -> 同步报错，尚未导入 cb。
    let err = m.pass(&mut link).unwrap_err();
    assert_eq!(err.code, "busy");
    assert_ne!(
        sim.w.aigit(&sim.ms[0].repo, &["show", &cb, "--json"]).code,
        0,
        "latest 返回 busy 时不应部分导入"
    );
    // 第二次：退回旧服务器 show 返回 busy -> 同样报错、不漏掉 cb。
    let err = m.pass(&mut link).unwrap_err();
    assert_eq!(err.code, "busy");
    assert_ne!(
        sim.w.aigit(&sim.ms[0].repo, &["show", &cb, "--json"]).code,
        0,
        "show 返回 busy 时不应部分导入"
    );
    // 第三次：正常拿进来。
    m.pass(&mut link).unwrap();
    let shown = sim.w.aigit(&sim.ms[0].repo, &["show", &cb, "--json"]);
    assert_eq!(shown.code, 0, "重试后应成功拿进远端改动：{}", shown.out);
}

// 回归 #47 + F-09：下行同步直接以单次 `latest(open=true)` 比对，不发 `op:"events"` 扫描高频事件，
// 远端改动仍正常导入且 `SERVER_SEQ` 书签推进到服务器尾部。
#[test]
fn down_scan_excludes_unused_high_frequency_events() {
    struct SpyLink<'a> {
        inner: net::FakeLink<'a>,
        events_calls: usize,
        latest_open_calls: usize,
    }
    impl aigit_upstream::link::Link for SpyLink<'_> {
        fn call(
            &mut self,
            req: serde_json::Value,
        ) -> aigit_upstream::link::LinkResult<serde_json::Value> {
            if req["op"] == "events" {
                self.events_calls += 1;
            }
            if req["op"] == "latest" && req["open"] == true {
                self.latest_open_calls += 1;
            }
            self.inner.call(req)
        }
        fn pushes(&mut self) -> Vec<serde_json::Value> {
            self.inner.pushes()
        }
        fn push(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
            self.inner.push(refspecs)
        }
        fn fetch(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
            self.inner.fetch(refspecs)
        }
    }

    let mut sim = Sim::new("exclude-events", 3, 91);
    sim.pass(0, Faults::none(), None).unwrap();
    // 让 beta 和 gamma 改同一行，在服务器上制造 opened + version + conflict_found 事件。
    sim.w.edit(&sim.ms[1], "f0.txt", 1, "beta-line");
    sim.w.edit(&sim.ms[2], "f0.txt", 1, "gamma-line");
    let cb = sim.w.change(&sim.ms[1]);
    let cg = sim.w.change(&sim.ms[2]);
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(2, Faults::none(), None).unwrap();

    let mut m0 = sim.machine(0);
    let mut spy = SpyLink {
        inner: net::FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
        events_calls: 0,
        latest_open_calls: 0,
    };
    m0.pass(&mut spy).unwrap();
    assert_eq!(spy.events_calls, 0, "F-09 后同步不再扫描 op:events");
    assert_eq!(spy.latest_open_calls, 1, "应只调一次 latest(open=true)");
    assert_eq!(
        sim.w.aigit(&sim.ms[0].repo, &["show", &cb, "--json"]).code,
        0
    );
    assert_eq!(
        sim.w.aigit(&sim.ms[0].repo, &["show", &cg, "--json"]).code,
        0
    );
}
