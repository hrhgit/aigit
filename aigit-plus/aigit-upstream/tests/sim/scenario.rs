//! 一个种子决定的随机场景：几台机器交替改文件、请求落地、同步（网络出毛病、
//! 断线、同步到一半被杀）、服务器处理队列、服务器不放行、给目录放信。每一步
//! 之后查不变式，最后让网络好起来、查稳定之后的几条。

use crate::net::Faults;
use crate::world::Sim;
use aigit_upstream::at::at_with;

/// 一步做什么。
#[derive(Debug, Clone, Copy)]
enum Op {
    Edit(usize),
    Land(usize),
    Cancel(usize),
    Close(usize),
    Revert,
    Pass(usize),
    KillMidPass(usize),
    LocalQueue(usize),
    ServerQueue,
    NetToggle(usize),
    Mail(usize),
    DenyToggle,
}

fn pick(sim: &Sim) -> Op {
    let n = sim.ms.len() as u64;
    let mut net = sim.net.borrow_mut();
    let i = net.rng.below(n) as usize;
    match net.rng.below(100) {
        0..22 => Op::Edit(i),
        22..37 => Op::Land(i),
        37..43 => Op::Cancel(i),
        43..47 => Op::Close(i),
        47..50 => Op::Revert,
        50..74 => Op::Pass(i),
        74..80 => Op::KillMidPass(i),
        80..84 => Op::LocalQueue(i),
        84..92 => Op::ServerQueue,
        92..95 => Op::NetToggle(i),
        95..98 => Op::Mail(i),
        _ => Op::DenyToggle,
    }
}

pub fn run(seed: u64, machines: usize, steps: usize) {
    let mut sim = Sim::new(&format!("sim-{seed}"), machines, seed);
    for step in 0..steps {
        let op = pick(&sim);
        sim.trace.push(format!("{step}: {op:?}"));
        apply(&mut sim, op, step);
        sim.check();
    }
    sim.stabilize();
    if std::env::var_os("UPSTREAM_SIM_TRACE").is_some() {
        eprintln!("{:#?}", sim.trace);
    }
    let landed = sim.w.server_landings().len();
    let log = sim.net.borrow().log.len();
    eprintln!(
        "种子 {seed}：{steps} 步，服务器落了 {landed} 次，信 {} 封，网络出毛病 {log} 次",
        sim.mail.len()
    );
}

fn apply(sim: &mut Sim, op: Op, step: usize) {
    match op {
        Op::Edit(i) => {
            let (file, line) = {
                let mut net = sim.net.borrow_mut();
                (net.rng.below(4), net.rng.below(10) as usize + 1)
            };
            let m = sim.ms[i].clone();
            let path = m.wt.join(format!("f{file}.txt"));
            let old = std::fs::read_to_string(&path).unwrap_or_default();
            let mut lines: Vec<String> = old.lines().map(String::from).collect();
            if lines.len() >= line {
                lines[line - 1] = format!("{}-{step}", m.name);
            }
            std::fs::write(&path, lines.join("\n") + "\n").unwrap();
            let r = sim.w.aigit(&m.wt, &["publish", "--json"]);
            sim.trace.push(format!("  publish -> {}", r.code));
        }
        Op::Land(i) => {
            let m = sim.ms[i].clone();
            let r = sim.w.aigit(&m.wt, &["land", "--no-wait", "--json"]);
            sim.trace
                .push(format!("  land -> {} {}", r.code, r.json["error"]));
            sim.w.local_queue_run(&m);
        }
        Op::Cancel(i) => {
            if sim.down[i] {
                return;
            }
            let m = sim.ms[i].clone();
            let waiting = sim
                .w
                .local_entries(&m)
                .into_iter()
                .find(|e| matches!(e["state"].as_str(), Some("waiting" | "queued" | "asking")));
            if let Some(e) = waiting
                && let Some(id) = e["entry"].as_i64()
            {
                let id_s = id.to_string();
                let r = sim.w.aigit(&m.repo, &["queue", "cancel", &id_s, "--json"]);
                sim.trace
                    .push(format!("  cancel #{id} -> {} {}", r.code, r.json["error"]));
            }
        }
        Op::Close(i) => {
            if sim.down[i] {
                return;
            }
            let m = sim.ms[i].clone();
            let change = sim.w.change(&m);
            if change.is_empty() {
                return;
            }
            let r = sim.w.aigit(&m.repo, &["close", &change, "--json"]);
            sim.trace.push(format!(
                "  close {change} -> {} {}",
                r.code, r.json["error"]
            ));
        }
        Op::Revert => {
            let target = latest_active_server_landing(sim);
            if let Some(sha) = target {
                let r = sim
                    .w
                    .aigit(&sim.w.server, &["revert", &sha, "--no-wait", "--json"]);
                sim.trace
                    .push(format!("  revert {sha} -> {} {}", r.code, r.json["error"]));
                sim.w.server_queue_run();
            }
        }
        Op::Pass(i) => {
            let faults = if sim.net.borrow_mut().rng.chance(500) {
                Faults::some()
            } else {
                Faults::none()
            };
            let _ = sim.pass(i, faults, None);
        }
        Op::KillMidPass(i) => {
            let budget = sim.net.borrow_mut().rng.below(30) as usize;
            let _ = sim.pass(i, Faults::some(), Some(budget));
        }
        Op::LocalQueue(i) => {
            let m = sim.ms[i].clone();
            sim.w.local_queue_run(&m);
        }
        Op::ServerQueue => {
            sim.w.server_queue_run();
        }
        Op::NetToggle(i) => sim.down[i] = !sim.down[i],
        Op::Mail(i) => {
            let m = sim.ms[i].clone();
            let change = sim.w.change(&m);
            if change.is_empty() {
                return;
            }
            let tag = format!("mail{step}");
            let data = sim.server.git.data_dir.clone();
            let r = at_with(
                &sim.server.run,
                &data,
                &change,
                &["count".into(), tag.clone()],
            );
            sim.trace.push(format!(
                "  at {change} -> {:?}",
                r.as_ref()
                    .map(|v| v["mail"].clone())
                    .map_err(|e| e.code.as_ref())
            ));
            if let Ok(v) = r
                && let Some(id) = v["mail"].as_i64()
            {
                sim.mail.push((id, tag));
            }
        }
        Op::DenyToggle => {
            let on = !sim.w.root.join("deny").exists();
            sim.w.deny(on);
        }
    }
}

/// 挑出服务器主干第一父提交线上最新一条尚未被撤回的落地提交，供随机 `Op::Revert` 使用（L10）。
fn latest_active_server_landing(sim: &Sim) -> Option<String> {
    let log = sim.w.git(
        &sim.w.server,
        &[
            "log",
            "--first-parent",
            "--format=%H%x1f%(trailers:key=Aigit-Version,valueonly,separator=,)%x1f%(trailers:key=Aigit-Revert,valueonly,separator=,)%x00",
            crate::common::MAIN,
        ],
    );
    let mut reverted = std::collections::HashSet::new();
    for rec in log.split('\0') {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.split('\x1f');
        let sha = parts.next().unwrap_or("").trim();
        let ver = parts.next().unwrap_or("").trim();
        let revs = parts.next().unwrap_or("");
        for rv in revs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            reverted.insert(rv.to_string());
        }
        if !ver.is_empty() && !sha.is_empty() && !reverted.contains(sha) {
            return Some(sha.to_string());
        }
    }
    None
}
