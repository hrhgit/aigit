//! 多机同步的模拟：服务器那一端和几台机器在同一个进程里，之间是一张假网络
//! （`net.rs`）。`docs/plus/upstream.md` “要测的情况”4、9、10 的确定测试，以及
//! 随机组合的场景（`scenario.rs`）。出错时打印种子，`UPSTREAM_SIM_SEED=<种子>`
//! 重放同一个场景。

#[path = "../common/mod.rs"]
mod common;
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
    assert_eq!(r.map_err(|e| e.code).err(), Some("offline"));
    assert_eq!(server_entries_for(&sim, &v), 1, "送上去了");
    // 同一个请求晚到一次。
    let st = aigit_upstream::local::State::open(&m.git.data_dir).unwrap();
    let req = st.requests(&["new"]).unwrap();
    assert_eq!(req.len(), 1, "本机还当它没送上去");
    let id = m.machine_id().unwrap().unwrap();
    sim.net.borrow_mut().late.push(serde_json::json!({
        "op": "enqueue", "change": req[0].change, "version": v,
        "request_id": format!("up/{id}/{}/{v}", req[0].entry),
    }));
    sim.pass(0, Faults::none(), None).unwrap();
    sim.net.borrow_mut().faults = Faults::none();
    let late = std::mem::take(&mut sim.net.borrow_mut().late);
    for old in late {
        sim.server.handle(&old);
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
        let data = sim.server.git.data_dir.clone();
        let tag = format!("mail{round}");
        if let Ok(v) = aigit_upstream::at::at_with(
            &sim.server.run,
            &data,
            &change,
            &["count".into(), tag.clone()],
        ) && v["mail"].is_i64()
        {
            sim.mail.push(tag);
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
