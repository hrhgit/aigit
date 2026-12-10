//! 重度性能测量（`AIGIT_TEST_LONG=1`）：三台机器、每台 200 个开着的改动（共 600 个），
//! 测量无变化一轮的耗时与进程数、一台记一版后发方与收方各自耗时、以及一版推了多少字节。

mod common;
use aigit_plugin_kit::center::Stream;
use common::{Cluster, aigit_bin, collect_git_trace, dir_bytes, expensive};
use serde_json::json;
use std::ffi::OsStr;
use std::fs;
use std::time::Instant;

#[test]
fn bench_three_machines_200_changes_each() {
    if !expensive() {
        return;
    }

    let cluster = Cluster::new("bench-3x200", &["m1", "m2", "m3"]);
    for m in &cluster.machines {
        m.install_origin();
    }

    const PER_MACHINE: usize = 200;
    let (m1_first_change, m1_first_base) = seed_changes(&cluster, PER_MACHINE);

    // 初始同步，使三台机器的中心都拥有全部 600 个开着的改动。
    for m in &cluster.machines {
        m.run_once_ok();
    }
    for m in &cluster.machines {
        m.run_once_ok();
        assert_eq!(
            m.open_changes().len(),
            PER_MACHINE * 3,
            "{} should see all 600 changes",
            m.name
        );
    }
    // 本轮设计不再过滤自产事件，收完对端改动后再跑一轮稳态把指纹落定。
    cluster.machines[0].run_once_ok();
    cluster.machines[0].run_once_ok();

    let (idle_ms, idle_median, idle_gits) = measure_idle_rounds(&cluster);
    let (send_ms, send_gits, pushed_bytes, recv_ms, recv_gits) =
        measure_one_version(&cluster, &m1_first_change, &m1_first_base);

    eprintln!(
        "=== BENCH 3x200 (600 open changes) ===\n\
         idle_round_ms (5 runs): {idle_ms:?}, median={idle_median} ms\n\
         idle_round_git_procs ({}): {:?}\n\
         sender_1_version_ms: {send_ms} ms, git_procs ({}): {:?}\n\
         receiver_1_version_ms: {recv_ms} ms, git_procs ({}): {:?}\n\
         pushed_object_bytes (4KiB edit + manifest): {pushed_bytes} bytes",
        idle_gits[0].len(),
        idle_gits[0],
        send_gits.len(),
        send_gits,
        recv_gits.len(),
        recv_gits,
    );
}

fn seed_changes(cluster: &Cluster, per_machine: usize) -> (String, String) {
    let mut first_change = String::new();
    let mut first_base = String::new();
    for (mi, m) in cluster.machines.iter().enumerate() {
        let mid = m.machine_id();
        let main = m.main_commit();
        let base_tree = m
            .inner
            .git(m.repo(), &["rev-parse", &format!("{main}^{{tree}}")]);
        let mut stream = Stream::open_with(
            m.repo(),
            Some(aigit_bin().as_os_str()),
            &[("AIGIT_NO_RUNNER", OsStr::new("1"))],
        )
        .expect("open request stream");
        for i in 0..per_machine {
            let cid = format!("{:08x}{:024x}", mi + 1, i + 1);
            let file = format!("m{mi}_f{i:03}.txt");
            let content = format!("machine {mi} change {i} v1\n");
            let commit = make_version_commit(m, &main, &base_tree, &file, &content, &cid, &mid);
            let ans = stream
                .ask(&json!({
                    "op": "publish",
                    "change": cid,
                    "commit": commit,
                    "dir": {"machine": mid, "path": format!("/bench/m{mi}/w{i}")},
                }))
                .expect("publish bench change");
            assert_eq!(ans["ok"], true, "{ans}");
            if mi == 0 && i == 0 {
                first_change = cid;
                first_base = main.clone();
            }
        }
    }
    (first_change, first_base)
}

fn measure_idle_rounds(cluster: &Cluster) -> (Vec<u128>, u128, Vec<Vec<String>>) {
    let mut idle_ms = Vec::new();
    let mut idle_gits = Vec::new();
    for round_i in 0..5 {
        let trace_dir = cluster.root.join(format!("trace-idle-{round_i}"));
        fs::create_dir_all(&trace_dir).unwrap();
        let t0 = Instant::now();
        let out = cluster.machines[0].multi_env(
            &["run", "--once", "--json"],
            &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())],
        );
        let elapsed = t0.elapsed().as_millis();
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert_eq!(out.json["noop"], true);
        idle_ms.push(elapsed);
        idle_gits.push(collect_git_trace(&trace_dir));
    }
    idle_ms.sort_unstable();
    let median = idle_ms[idle_ms.len() / 2];
    (idle_ms, median, idle_gits)
}

fn measure_one_version(
    cluster: &Cluster,
    change_id: &str,
    base: &str,
) -> (u128, Vec<String>, u64, u128, Vec<String>) {
    let m1 = &cluster.machines[0];
    let m2 = &cluster.machines[1];
    let m1_id = m1.machine_id();
    let base_tree = m1
        .inner
        .git(m1.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
    let payload_4k = format!("updated payload line\n{}", "abcdefghij".repeat(400));
    let v2 = make_version_commit(
        m1,
        base,
        &base_tree,
        "m0_f000.txt",
        &payload_4k,
        change_id,
        &m1_id,
    );
    m1.request(&json!({
        "op": "publish",
        "change": change_id,
        "commit": v2,
        "dir": {"machine": m1_id, "path": "/bench/m0/w0"},
    }));

    let bytes_before = dir_bytes(&cluster.remote.join("objects"));
    let trace_send = cluster.root.join("trace-send");
    fs::create_dir_all(&trace_send).unwrap();
    let t_send = Instant::now();
    let send_out = m1.multi_env(
        &["run", "--once", "--json"],
        &[("GIT_TRACE2_EVENT", trace_send.to_str().unwrap())],
    );
    let send_ms = t_send.elapsed().as_millis();
    assert_eq!(send_out.code, 0, "{} {}", send_out.out, send_out.err);
    assert_eq!(send_out.json["pushed_versions"], 1);
    assert_eq!(send_out.json["deleted_refs"], 1);
    let pushed_bytes = dir_bytes(&cluster.remote.join("objects")).saturating_sub(bytes_before);
    let send_gits = collect_git_trace(&trace_send);

    let trace_recv = cluster.root.join("trace-recv");
    fs::create_dir_all(&trace_recv).unwrap();
    let t_recv = Instant::now();
    let recv_out = m2.multi_env(
        &["run", "--once", "--json"],
        &[("GIT_TRACE2_EVENT", trace_recv.to_str().unwrap())],
    );
    let recv_ms = t_recv.elapsed().as_millis();
    assert_eq!(recv_out.code, 0, "{} {}", recv_out.out, recv_out.err);
    assert_eq!(recv_out.json["received"], 1);
    let recv_gits = collect_git_trace(&trace_recv);

    (send_ms, send_gits, pushed_bytes, recv_ms, recv_gits)
}

fn make_version_commit(
    m: &common::Machine,
    base: &str,
    base_tree: &str,
    filename: &str,
    content: &str,
    change_id: &str,
    machine_id: &str,
) -> String {
    let git = aigit_plugin_kit::platform::git_program();
    let blob = m
        .inner
        .exec(
            git,
            m.repo(),
            &["hash-object", "-w", "--stdin"],
            &[],
            Some(content.as_bytes()),
        )
        .out
        .trim()
        .to_string();
    let mut ls_tree = m.inner.git(m.repo(), &["ls-tree", base_tree]);
    let mut lines: Vec<String> = ls_tree
        .lines()
        .filter(|l| !l.ends_with(&format!("\t{filename}")))
        .map(str::to_string)
        .collect();
    lines.push(format!("100644 blob {blob}\t{filename}"));
    ls_tree = format!("{}\n", lines.join("\n"));
    let tree = m
        .inner
        .exec(git, m.repo(), &["mktree"], &[], Some(ls_tree.as_bytes()))
        .out
        .trim()
        .to_string();
    let msg = format!(
        "bench {change_id}\n\nAigit-Change: {change_id}\nAigit-Machine: {machine_id} {}\n",
        m.name
    );
    m.inner
        .exec(
            git,
            m.repo(),
            &["commit-tree", &tree, "-p", base],
            &[],
            Some(msg.as_bytes()),
        )
        .out
        .trim()
        .to_string()
}
