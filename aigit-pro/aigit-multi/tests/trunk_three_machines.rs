//! 端到端场景 7：三台机器两两交错落地若干次（固定种子小规模随机测试），
//! 验证最终三台主干完全一致、收敛、且每次落地要么仍在主干上生效、要么被带 `Aigit-Multi-Yield` 的退回撤下，没有第三种。

mod common;
use aigit_plugin_kit::git::trailers;
use common::Cluster;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// 简单确定性伪随机数（xorshift64，固定种子保证每次运行完全可复现）。
struct Rng(u64);

impl Rng {
    fn next_usize(&mut self, bound: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x as usize) % bound
    }
}

struct RecordedLanding {
    machine_idx: usize,
    machine_id: String,
    landing_sha: String,
    file: String,
    content: String,
}

/// 场景 7：三台机器交错落地与同步（固定种子），验证最终主干一致、收敛且所有落地不重不漏。
#[test]
fn scenario7_three_machines_interleaved_landings_converge_without_loss() {
    let cluster = Cluster::new("s7-3m-rand", &["alpha", "beta", "gamma"]);
    let wts: Vec<PathBuf> = cluster
        .machines
        .iter()
        .enumerate()
        .map(|(i, m)| {
            m.install_origin();
            m.connect(&format!("w{i}"))
        })
        .collect();
    let machine_ids: Vec<String> = cluster.machines.iter().map(|m| m.machine_id()).collect();

    let mut rng = Rng(0x2026_1211_cafe_babe);
    let mut landings: Vec<RecordedLanding> = Vec::new();
    let shared_files = ["shared.txt", "hot_a.txt", "hot_b.txt"];

    // 18 步固定种子交错动作：随机选机器落地（约半数改共享热点文件制造抢输，半数改各自独立文件），
    // 或随机选机器同步一轮（制造不同步时序与三机并发分叉）。
    for step in 0..18usize {
        let who = rng.next_usize(3);
        let do_land = step < 3 || rng.next_usize(10) < 6;
        if do_land {
            let m = &cluster.machines[who];
            let wt = &wts[who];
            let use_hot = rng.next_usize(10) < 5;
            let file = if use_hot {
                shared_files[rng.next_usize(shared_files.len())].to_string()
            } else {
                format!("m{who}_step{step}.txt")
            };
            let content = format!("machine={} step={step}\nbase line 2\n", m.name);
            m.write(wt, &file, &content);
            m.land(wt);
            let landing_sha = m.main_commit();
            landings.push(RecordedLanding {
                machine_idx: who,
                machine_id: machine_ids[who].clone(),
                landing_sha,
                file,
                content,
            });
        } else {
            cluster.machines[who].run_once_ok();
        }
    }
    assert!(
        landings.len() >= 8,
        "expected enough landings in seeded scenario: {}",
        landings.len()
    );

    let remote_main = converge_and_check_quiescence(&cluster);
    verify_every_landing_accounted_for(&cluster, &remote_main, &landings);
}

fn converge_and_check_quiescence(cluster: &Cluster) -> String {
    for _ in 0..6 {
        for m in &cluster.machines {
            m.run_once_ok();
        }
    }
    let remote_main = cluster
        .remote_refs()
        .get("refs/heads/main")
        .cloned()
        .expect("remote main must exist");
    for m in &cluster.machines {
        assert_eq!(
            m.main_commit(),
            remote_main,
            "{} did not converge to remote main",
            m.name
        );
        assert_eq!(
            m.status_json()["alarms"],
            serde_json::json!([]),
            "{} unexpected alarms: {}",
            m.name,
            m.status_json()["alarms"]
        );
    }
    for _ in 0..2 {
        for m in &cluster.machines {
            let r = m.run_once_ok();
            assert_eq!(r["merged_main"], false, "{} extra merge: {r}", m.name);
            assert_eq!(m.main_commit(), remote_main);
        }
    }
    for m in &cluster.machines {
        assert_eq!(m.run_once_ok()["noop"], true, "{} should be noop", m.name);
    }
    remote_main
}

fn verify_every_landing_accounted_for(
    cluster: &Cluster,
    remote_main: &str,
    landings: &[RecordedLanding],
) {
    let a = &cluster.machines[0];
    let reachable_raw = a.inner.git(a.repo(), &["rev-list", remote_main]);
    let reachable: BTreeSet<&str> = reachable_raw.lines().collect();

    let log_all = a
        .inner
        .git(a.repo(), &["log", "--format=%H%x1f%B%x1e", remote_main]);
    let mut yielded_by: BTreeMap<String, String> = BTreeMap::new();
    let mut non_yield_reverts: Vec<String> = Vec::new();
    for rec in log_all.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let Some((sha, msg)) = rec.split_once('\x1f') else {
            continue;
        };
        let reverted = trailers(msg, "Aigit-Revert");
        if reverted.is_empty() {
            continue;
        }
        if let Some(ym) = aigit_multi::trunk_segment::yield_machine(msg) {
            for target in reverted {
                yielded_by.insert(target, ym.to_string());
            }
        } else {
            non_yield_reverts.push(sha.to_string());
        }
    }
    assert!(
        non_yield_reverts.is_empty(),
        "unexpected non-yield revert commits: {non_yield_reverts:?}"
    );

    let mut live_count = 0usize;
    let mut yielded_count = 0usize;
    for l in landings {
        assert!(
            reachable.contains(l.landing_sha.as_str()),
            "landing {} from machine {} missing from final shared trunk",
            l.landing_sha,
            l.machine_idx
        );
        if let Some(ym) = yielded_by.get(&l.landing_sha) {
            assert_eq!(
                ym, &l.machine_id,
                "landing {} yielded by wrong machine {ym} (owner {})",
                l.landing_sha, l.machine_id
            );
            yielded_count += 1;
        } else {
            live_count += 1;
            if l.file.starts_with('m') {
                let on_trunk = a
                    .inner
                    .git(a.repo(), &["show", &format!("{remote_main}:{}", l.file)]);
                assert_eq!(
                    format!("{on_trunk}\n"),
                    l.content,
                    "live independent landing {} content mismatch on trunk",
                    l.file
                );
            }
        }
    }
    assert!(live_count > 0, "expected some live landings");
    assert!(
        yielded_count > 0,
        "expected at least one yield rollback in 3-machine hot-file scenario"
    );
}
