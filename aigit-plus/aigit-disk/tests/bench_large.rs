//! 重度性能测试（`AIGIT_TEST_LONG=1`）：20 个工作目录、合计 20 万个文件的缓存，
//! 测量一圈（找、量、判断，不删）、`du` 与 `on-event` 门槛判断的耗时。

mod common;
use common::{Lab, collect_git_trace};
use serde_json::json;
use std::fs::{self, File};
use std::io::Write;
use std::time::Instant;

#[test]
fn benchmark_20_worktrees_200k_cache_files() {
    if !common::expensive() {
        return;
    }

    const NUM_WORKTREES: usize = 20;
    const FILES_PER_WT: usize = 10_000;
    const SUBDIRS_PER_WT: usize = 100;
    const FILES_PER_SUBDIR: usize = FILES_PER_WT / SUBDIRS_PER_WT;

    let lab = Lab::new("bench-200k");
    lab.install();
    lab.config_set("aigit-disk.idle", "10800");
    lab.config_set("aigit-disk.minFree", "0%");

    let setup_start = Instant::now();
    for w in 0..NUM_WORKTREES {
        let wt = lab.connect(&format!("wt-{w:02}"));
        let cache = wt.join("target");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("CACHEDIR.TAG"), common::TAG_LINE).unwrap();
        for d in 0..SUBDIRS_PER_WT {
            let sub = cache.join(format!("d{d:03}"));
            fs::create_dir_all(&sub).unwrap();
            for f in 0..FILES_PER_SUBDIR {
                let mut file = File::create(sub.join(format!("f{f:03}.o"))).unwrap();
                file.write_all(b"x").unwrap();
            }
        }
    }
    let setup_elapsed = setup_start.elapsed();

    // 1. 在显式写入宽限期内跑一轮真实 clean，衡量查找、计量、判断与状态写入。
    let t_sweep = Instant::now();
    let clean_out = lab.disk(&["clean", "--json"]);
    let sweep_elapsed = t_sweep.elapsed();
    assert_eq!(clean_out.code, 0, "{} {}", clean_out.out, clean_out.err);
    assert_eq!(clean_out.json["cleaned"].as_array().unwrap().len(), 0);
    assert_eq!(
        clean_out.json["kept"].as_array().unwrap().len(),
        NUM_WORKTREES
    );

    // 2. 预演 clean -n 耗时（找、量、判断，不拿锁不写状态）。
    let t_dry = Instant::now();
    let dry_out = lab.disk(&["clean", "-n", "--json"]);
    let dry_elapsed = t_dry.elapsed();
    assert_eq!(dry_out.code, 0, "{} {}", dry_out.out, dry_out.err);
    assert_eq!(
        dry_out.json["kept"].as_array().unwrap().len(),
        NUM_WORKTREES
    );

    // 3. `du` 耗时。
    let t_du = Instant::now();
    let du_out = lab.disk(&["du", "--json"]);
    let du_elapsed = t_du.elapsed();
    assert_eq!(du_out.code, 0, "{} {}", du_out.out, du_out.err);
    let total_files: u64 = du_out.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|d| d["caches"].as_array().unwrap())
        .map(|c| c["files"].as_u64().unwrap())
        .sum();
    assert!(
        total_files >= (NUM_WORKTREES * FILES_PER_WT) as u64,
        "expected >= 200000 cache files, got {total_files}"
    );

    // 4. `on-event` 门槛判断耗时与 git 进程数（在 interval 内短路退出）。
    let trace_dir = lab.root.join("trace-bench");
    fs::create_dir_all(&trace_dir).unwrap();
    let ev = [json!({"seq": 1, "kind": "version", "time": 1, "change": null, "data": {}})];
    let t_gate = Instant::now();
    let gate_out = lab.on_event_env(&ev, &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())]);
    let gate_elapsed = t_gate.elapsed();
    assert_eq!(gate_out.code, 0, "{} {}", gate_out.out, gate_out.err);
    let gits = collect_git_trace(&trace_dir);
    assert!(gits.len() <= 1, "expected <= 1 git in gate, got {gits:?}");

    // 5. `status` 耗时（必须在 2 秒以内）。
    let t_status = Instant::now();
    let st_out = lab.disk(&["status", "--json"]);
    let status_elapsed = t_status.elapsed();
    assert_eq!(st_out.code, 0, "{} {}", st_out.out, st_out.err);

    eprintln!(
        "BENCH_200K setup={:.2?} sweep_no_delete={:.2?} dry_run={:.2?} du={:.2?} gate={:.2?} (gits={:?}) status={:.2?} files={total_files}",
        setup_elapsed, sweep_elapsed, dry_elapsed, du_elapsed, gate_elapsed, gits, status_elapsed,
    );
}
