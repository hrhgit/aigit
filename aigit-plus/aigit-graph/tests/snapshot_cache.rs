//! 整树快照缓存专项集成测试：
//! - 快照精确命中、基于最近快照增量更新、重命名复用，结果与清空缓存从头建完全一致；
//! - 坏基准快照与对象库缺失的旧树号不阻断增量/全量重建；
//! - 多进程并发建同一棵树结果一致、无损坏、无残留 `.tmp.*`。

use crate::common;
use crate::common::Lab;
use aigit_graph::{Graph, PARSER_VERSION, cache};
use std::fs;
use std::path::Path;

#[test]
fn snapshot_hit_incremental_build_and_rename_match_fresh_build() {
    let lab = Lab::new("snap-inc-match");
    let c1 = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let t1 = lab.git(&lab.repo(), &["rev-parse", &format!("{c1}^{{tree}}")]);

    // 提交 2：修改 1 个文件、新增 1 个文件、删除 1 个文件、重命名 1 个文件。
    let w2 = lab.connect("inc2");
    lab.write(
        &w2,
        "src/api.rs",
        "pub struct Config { pub retries: usize, pub timeout: u64 }\npub fn compute(a: i32, b: i32) -> i32 { a + b }\n",
    );
    lab.write(
        &w2,
        "src/extra.rs",
        "use crate::api::compute;\npub fn extra_call() -> i32 { compute(1, 2) }\n",
    );
    let moved_src = fs::read_to_string(w2.join("py/calc.py")).unwrap();
    fs::remove_file(w2.join("py/calc.py")).unwrap();
    lab.write(&w2, "py/calc_moved.py", &moved_src);
    fs::remove_file(w2.join("web/app.tsx")).unwrap();
    let c2 = lab.land(&w2);
    let t2 = lab.git(&lab.repo(), &["rev-parse", &format!("{c2}^{{tree}}")]);

    let repo = lab.graph_repo();

    // 1. 首次冷建 c1：写单份快照。
    let g1_cold = Graph::build(&repo, &c1).unwrap();
    assert!(!g1_cold.stats.snapshot_hit);
    assert!(!g1_cold.stats.snapshot_incremental);
    assert!(
        cache::snapshot_path(repo.cache_dir(), &t1, PARSER_VERSION)
            .unwrap()
            .is_file()
    );

    // 2. 再建 c1：精确命中快照。
    let g1_hit = Graph::build(&repo, &c1).unwrap();
    assert!(g1_hit.stats.snapshot_hit);
    assert!(!g1_hit.stats.snapshot_incremental);
    assert_eq!(g1_hit.stats.parsed_blobs, 0);
    assert_eq!(g1_hit.files, g1_cold.files);

    // 3. 建 c2：未命中精确快照，从最近的 t1 快照按 diff-tree 增量更新；
    //    重命名的 py/calc_moved.py 直接复用内存中的旧 blob，只解析 src/api.rs 和 src/extra.rs 两个新 blob！
    let g2_inc = Graph::build(&repo, &c2).unwrap();
    assert!(!g2_inc.stats.snapshot_hit);
    assert!(g2_inc.stats.snapshot_incremental);
    assert_eq!(g2_inc.stats.parsed_blobs, 2, "{:?}", g2_inc.stats);
    assert!(
        cache::snapshot_path(repo.cache_dir(), &t2, PARSER_VERSION)
            .unwrap()
            .is_file()
    );

    // 4. 再建 c2：精确命中新落盘的 t2 快照。
    let g2_hit = Graph::build(&repo, &c2).unwrap();
    assert!(g2_hit.stats.snapshot_hit);
    assert_eq!(g2_hit.stats.parsed_blobs, 0);
    assert_eq!(g2_hit.files, g2_inc.files);

    // 5. 清空整个缓存目录从头建 c2，逐文件逐符号核对与增量建图、快照命中完全一致。
    fs::remove_dir_all(repo.cache_dir()).unwrap();
    let g2_fresh = Graph::build(&repo, &c2).unwrap();
    assert!(!g2_fresh.stats.snapshot_hit);
    assert!(!g2_fresh.stats.snapshot_incremental);
    assert_eq!(g2_inc.files, g2_fresh.files);
    assert_eq!(g2_hit.files, g2_fresh.files);
    for sym in [
        "compute",
        "Config",
        "extra_call",
        "calc",
        "formatLabel",
        "Card",
    ] {
        assert_eq!(g2_inc.defs_of(sym), g2_fresh.defs_of(sym), "defs {sym}");
        assert_eq!(g2_inc.refs_of(sym), g2_fresh.refs_of(sym), "refs {sym}");
        assert_eq!(g2_hit.defs_of(sym), g2_fresh.defs_of(sym), "hit defs {sym}");
        assert_eq!(g2_hit.refs_of(sym), g2_fresh.refs_of(sym), "hit refs {sym}");
    }
}

#[test]
fn corrupt_base_snapshot_and_missing_git_tree_fall_back_cleanly() {
    let lab = Lab::new("snap-corrupt-base");
    let c1 = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let t1 = lab.git(&lab.repo(), &["rev-parse", &format!("{c1}^{{tree}}")]);

    let w2 = lab.connect("c2");
    lab.write(&w2, "src/new_file.rs", "pub fn fresh_fn() -> i32 { 42 }\n");
    let c2 = lab.land(&w2);

    let repo = lab.graph_repo();
    let _ = Graph::build(&repo, &c1).unwrap();

    // 1. 往 trees/ 里塞一个不存在于 git 对象库的最新假快照，再把真正的 t1 快照也写坏。
    let fake_tree = "ffffffffffffffffffffffffffffffffffffffff";
    let fake_snap = cache::snapshot_path(repo.cache_dir(), fake_tree, PARSER_VERSION).unwrap();
    fs::write(&fake_snap, b"AGSNAP01xxxx").unwrap();

    let t1_snap = cache::snapshot_path(repo.cache_dir(), &t1, PARSER_VERSION).unwrap();
    let orig_t1 = fs::read(&t1_snap).unwrap();
    fs::write(&t1_snap, &orig_t1[..orig_t1.len() / 2]).unwrap();

    // 建 c2 时应跳过不可 diff 的假快照和损坏的 t1 快照（顺手清理坏 t1），干净回退到全量建图。
    let g2 = Graph::build(&repo, &c2).unwrap();
    assert!(!g2.stats.snapshot_hit);
    assert!(!g2.stats.snapshot_incremental);
    assert!(g2.has_def("fresh_fn"));
    assert!(g2.has_def("compute"));
    assert!(!t1_snap.exists(), "corrupt base snapshot should be removed");
}

#[test]
fn concurrent_processes_building_same_tree_produce_identical_output_and_single_snapshot() {
    let lab = Lab::new("snap-multi-proc");
    let commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{commit}^{{tree}}")]);

    // 6 个独立的 `aigit-graph` 进程同时冷建同一棵树。
    let mut children = Vec::new();
    for _ in 0..6 {
        let child = lab
            .cmd(Path::new(common::graph_bin()), &lab.repo())
            .args(["--commit", &commit, "--name", "compute", "--all"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn aigit-graph");
        children.push(child);
    }

    let mut outputs = Vec::new();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
        assert_eq!(v["ok"], true);
        assert_eq!(v["commit"], commit);
        outputs.push(v);
    }

    for v in &outputs[1..] {
        assert_eq!(v["names"], outputs[0]["names"]);
        assert_eq!(v["paths"], outputs[0]["paths"]);
        assert_eq!(v["unknown"], outputs[0]["unknown"]);
    }

    // 磁盘上只有这一棵树的 1 份有效快照，且无残留 `.tmp.*`。
    let snap = cache::snapshot_path(&lab.cache_dir(), &tree, PARSER_VERSION).unwrap();
    assert!(snap.is_file());
    let all_files = lab.cache_files();
    assert_eq!(all_files, vec![snap]);
}
