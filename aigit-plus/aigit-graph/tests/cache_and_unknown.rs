//! 对应 `docs/plus/graph.md`“要测的”第 1–3 条：
//! 1. 两个插件同时要同一个文件的结果：只解析一次，缓存只有一份。
//! 2. 缓存文件截断、损坏、解析器版本变了：重算，不当成“没有引用”。
//! 3. 解析不了的文件标成“不知道”，不当成“没有引用”，便于测试分块和交叉检查回退保守做法。

use crate::common;
use crate::common::Lab;
use aigit_graph::cache;
use aigit_graph::{BuildOptions, FileStatus, Graph, Lang, UnknownReason};
use std::fs;
use std::sync::{Arc, Barrier};

#[test]
fn test_1_shared_and_concurrent_cache_has_single_entry_and_reuses_parse() {
    let lab = Lab::new("cache-shared");
    let wt = lab.connect("dup");
    // 放两个内容一模一样的 Rust 文件，验证同一次建图里同 blob 也只解析一次。
    let dup_src = "pub fn shared_fn() -> i32 {\n    compute(1)\n}\n";
    lab.write(&wt, "src/dup_a.rs", dup_src);
    lab.write(&wt, "src/dup_b.rs", dup_src);
    let commit = lab.land(&wt);

    // 插件 A 首次建图：8 个受支持文件对应 7 个不同 blob，只解析 7 次。
    let repo_a = lab.graph_repo();
    let g_a = Graph::build(&repo_a, &commit).unwrap();
    assert_eq!(g_a.stats.parsed_files, 8);
    assert_eq!(g_a.stats.parsed_blobs, 7);
    assert_eq!(g_a.stats.cache_hits, 0);

    // 插件 B 紧接着要同一个提交的图：精确命中整树快照，0 次解析。
    let repo_b = lab.graph_repo();
    let g_b = Graph::build(&repo_b, &commit).unwrap();
    assert_eq!(g_b.stats.parsed_blobs, 0);
    assert_eq!(g_b.stats.cache_hits, 8);
    assert!(g_b.stats.snapshot_hit);
    assert_eq!(g_a.files, g_b.files);

    // 冷建图只落一份整树快照，不再把全树散写为每文件 JSON，且没有残留 `.tmp.*`。
    let cached = lab.cache_files();
    assert_eq!(cached.len(), 1, "cache files: {cached:?}");
    assert!(
        cached[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".snap"),
        "expected tree snapshot: {cached:?}"
    );
    assert!(
        cached.iter().all(|p| !p
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".tmp.")),
        "leftover tmp files: {cached:?}"
    );

    // 清空缓存后，多线程同时要同一个提交的结果：结果全部一致、缓存仍只有一份快照、无残留临时文件。
    fs::remove_dir_all(lab.cache_dir()).unwrap();
    let barrier = Arc::new(Barrier::new(6));
    let mut handles = Vec::new();
    for _ in 0..6 {
        let repo = lab.graph_repo();
        let c = commit.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            Graph::build(&repo, &c).unwrap()
        }));
    }
    let results: Vec<Graph> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for g in &results {
        assert_eq!(g.files, g_a.files);
    }
    let cached_after = lab.cache_files();
    assert_eq!(cached_after.len(), 1, "after concurrent: {cached_after:?}");
    assert!(cached_after.iter().all(|p| {
        !p.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".tmp.")
    }));
}

#[test]
fn test_2_truncated_corrupted_or_stale_version_cache_recomputes() {
    let lab = Lab::new("cache-repair");
    let commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{commit}^{{tree}}")]);
    let repo = lab.graph_repo();

    let initial = Graph::build(&repo, &commit).unwrap();
    let snap_path =
        cache::snapshot_path(repo.cache_dir(), &tree, aigit_graph::PARSER_VERSION).unwrap();
    assert!(snap_path.is_file());

    // 情况 A：整树快照被截断一半 -> 认出损坏并重建，不返回空引用。
    let full_snap = fs::read(&snap_path).unwrap();
    fs::write(&snap_path, &full_snap[..full_snap.len() / 2]).unwrap();
    let g_trunc = Graph::build(&repo, &commit).unwrap();
    assert!(!g_trunc.stats.snapshot_hit);
    assert_eq!(g_trunc.stats.parsed_blobs, 6);
    assert_eq!(g_trunc.files, initial.files);
    assert!(
        g_trunc
            .refs_of("compute")
            .iter()
            .any(|r| r.path == "src/app.rs"),
        "truncated snapshot must recompute, not report empty refs"
    );

    // 情况 B：快照内容损坏（非快照字节 / 翻转单比特 / 尾部垃圾）。
    let mut flipped = full_snap.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0x40;
    let mut trailing = full_snap.clone();
    trailing.push(0xFF);
    for bad in [
        b"<<<not snapshot>>>".as_slice(),
        flipped.as_slice(),
        trailing.as_slice(),
    ] {
        fs::write(&snap_path, bad).unwrap();
        let g = Graph::build(&repo, &commit).unwrap();
        assert!(!g.stats.snapshot_hit);
        assert_eq!(g.stats.parsed_blobs, 6);
        assert!(g.refs_of("compute").iter().any(|r| r.path == "src/app.rs"));
    }

    // 情况 C：单文件增量缓存（Graph::update 使用的 blob 缓存）截断/损坏/版本旧时同样重算。
    let wt = lab.connect("blob-repair");
    lab.write(
        &wt,
        "src/app.rs",
        "use crate::api::{Config, compute};\npub fn run(cfg: &Config) -> i32 { compute(cfg.retries as i32 + 1) }\n",
    );
    let c2 = lab.land(&wt);
    let g2 = initial.update(&repo, &c2).unwrap();
    let app_blob = g2.file("src/app.rs").unwrap().blob.clone();
    let blob_path = cache::entry_path(
        repo.cache_dir(),
        &app_blob,
        Lang::Rust,
        aigit_graph::PARSER_VERSION,
    );
    assert!(blob_path.is_file());
    let pv = aigit_graph::PARSER_VERSION;
    let bad_blob = format!(
        r#"{{"parser_version":{pv},"blob":"deadbeef","lang":"rust","status":"ok","reason":null,"defs":[],"refs":[]}}"#
    );
    let bad_unknown = format!(
        r#"{{"parser_version":{pv},"blob":"{app_blob}","lang":"rust","status":"unknown","reason":null,"defs":[],"refs":[]}}"#
    );
    let stale_json = format!(
        r#"{{"parser_version":0,"blob":"{app_blob}","lang":"rust","status":"ok","reason":null,"defs":[],"refs":[]}}"#
    );
    for bad in [
        b"<<<not json>>>".as_slice(),
        bad_blob.as_bytes(),
        bad_unknown.as_bytes(),
        stale_json.as_bytes(),
    ] {
        fs::write(&blob_path, bad).unwrap();
        let g = initial.update(&repo, &c2).unwrap();
        assert_eq!(g.stats.parsed_blobs, 1);
        assert!(g.refs_of("compute").iter().any(|r| r.path == "src/app.rs"));
    }

    // 修复后下一次建图命中整树快照。
    let g_warm = Graph::build(&repo, &commit).unwrap();
    assert!(g_warm.stats.snapshot_hit);
    assert_eq!(g_warm.stats.parsed_blobs, 0);

    // 用更高版本号建图时全部重算并落到新的 v<N+1> 目录。
    let bumped = BuildOptions {
        parser_version: aigit_graph::PARSER_VERSION + 1,
        threads: None,
    };
    let g_bumped = Graph::build_with(&repo, &commit, &bumped).unwrap();
    assert!(!g_bumped.stats.snapshot_hit);
    assert_eq!(g_bumped.stats.parsed_blobs, 6);
    assert!(
        g_bumped
            .refs_of("compute")
            .iter()
            .any(|r| r.path == "src/app.rs")
    );
    assert!(
        cache::snapshot_path(repo.cache_dir(), &tree, bumped.parser_version)
            .unwrap()
            .is_file()
    );
}

#[test]
fn test_3_unparseable_and_unsupported_files_marked_unknown_never_empty_ok() {
    let lab = Lab::new("unknown-files");
    let wt = lab.connect("bad");
    lab.write(&wt, "extra/main.go", "package main\nfunc main() {}\n");
    lab.write(&wt, "src/broken.rs", "pub fn broken( {{{ <<< >>> ??? )))");
    lab.write(&wt, "py/broken.py", "def (:\nclass :::\nfor in :\n))))");
    lab.write(&wt, "web/broken.ts", "export function ((( => => {{{");
    lab.write_bytes(&wt, "src/binary.rs", b"pub fn fake() {}\0\xff\xfe");
    let commit = lab.land(&wt);

    // CLI JSON 明确标出这些文件为 `unknown` 及原因，不伪装成 `ok` + 空引用。
    let v = lab.graph_cli(&[
        "--commit",
        &commit,
        "--path",
        "extra/main.go",
        "--path",
        "src/broken.rs",
        "--path",
        "py/broken.py",
        "--path",
        "web/broken.ts",
        "--path",
        "src/binary.rs",
    ]);
    assert_eq!(v["ok"], true);
    let paths = v["paths"].as_array().unwrap();
    let expected = [
        ("extra/main.go", "unsupported_language"),
        ("src/broken.rs", "parse_error"),
        ("py/broken.py", "parse_error"),
        ("web/broken.ts", "parse_error"),
        ("src/binary.rs", "binary"),
    ];
    for (idx, (path, reason)) in expected.iter().enumerate() {
        assert_eq!(paths[idx]["path"], *path);
        assert_eq!(paths[idx]["status"], "unknown", "{}", paths[idx]);
        assert_eq!(paths[idx]["reason"], *reason, "{}", paths[idx]);
    }

    // `unknown` 总表包含全部“不知道”的文件（含 README.md）。
    let unknown_paths: Vec<&str> = v["unknown"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["path"].as_str().unwrap())
        .collect();
    for (path, _) in expected {
        assert!(unknown_paths.contains(&path), "missing {path} in unknown");
    }
    assert!(unknown_paths.contains(&"README.md"));

    // 库接口侧验证：调用方（测试分块、交叉检查）看到 `is_unknown()` 即退回保守做法。
    let repo = lab.graph_repo();
    let g = Graph::build(&repo, &commit).unwrap();
    assert_eq!(g.file("src/broken.rs").unwrap().status, FileStatus::Unknown);
    assert_eq!(
        g.file("src/broken.rs").unwrap().reason,
        Some(UnknownReason::ParseError)
    );
    assert_eq!(
        g.file("src/binary.rs").unwrap().reason,
        Some(UnknownReason::Binary)
    );
    assert_eq!(
        g.file("extra/main.go").unwrap().reason,
        Some(UnknownReason::UnsupportedLanguage)
    );

    // 模拟调用方保守决策：改动触及任意 unknown 文件 -> 测试整套跑、交叉检查按文本回退。
    let changed_with_unknown = ["src/api.rs", "src/broken.rs"];
    let must_fallback_full_test = changed_with_unknown
        .iter()
        .any(|p| g.file(p).is_none_or(|f| f.is_unknown()));
    assert!(must_fallback_full_test);

    let changed_only_known = ["src/api.rs"];
    let can_slice = changed_only_known
        .iter()
        .all(|p| g.file(p).is_some_and(|f| f.is_ok()));
    assert!(can_slice);
}

#[test]
fn unwritable_cache_degrades_to_memory_and_cli_gc_respects_config_and_newer_versions() {
    let lab = Lab::new("cache-ro-and-gc");
    let commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    // 1. 缓存路径不可写（把 `<data>/graph` 占成普通文件）：只读建图必须降级返回内存结果，不报错。
    let ro_data = lab.root.join("ro-data");
    fs::create_dir_all(&ro_data).unwrap();
    fs::write(ro_data.join("graph"), b"not-a-dir").unwrap();
    let ro_repo = aigit_graph::Repo::open(&lab.repo(), &ro_data).unwrap();
    let g_mem = Graph::build(&ro_repo, &commit).expect("read-only cache must degrade cleanly");
    assert_eq!(g_mem.stats.parsed_files, 6);
    assert!(
        g_mem
            .refs_of("compute")
            .iter()
            .any(|r| r.path == "src/app.rs")
    );

    // 2. 正常建图并写入多份快照与多条 blob 缓存后，放旧版本 v1 与更高版本 v<N+10> 目录，
    //    设 cacheMaxEntries=2、snapshotMaxEntries=1 跑 `aigit graph gc`。
    let repo = lab.graph_repo();
    let g1 = Graph::build(&repo, &commit).unwrap();
    let wt_gc = lab.connect("gc-snap2");
    lab.write(&wt_gc, "src/gc_extra.rs", "pub fn gc_extra() {}\n");
    let c2 = lab.land(&wt_gc);
    std::thread::sleep(std::time::Duration::from_millis(15));
    let _ = Graph::build(&repo, &c2).unwrap();
    // 写入 5 条单文件 blob 缓存以验证 cacheMaxEntries=2 的淘汰。
    for (i, fg) in g1.files.values().filter(|f| f.is_ok()).take(5).enumerate() {
        let analysis = aigit_graph::parse::FileAnalysis {
            status: fg.status,
            reason: fg.reason,
            defs: fg.defs.clone(),
            refs: fg.refs.clone(),
        };
        cache::write(
            repo.cache_dir(),
            &fg.blob,
            fg.lang.unwrap(),
            aigit_graph::PARSER_VERSION,
            &analysis,
        )
        .unwrap();
        if i == 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    let old_file = cache::entry_path(
        repo.cache_dir(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        Lang::Rust,
        1,
    );
    fs::create_dir_all(old_file.parent().unwrap()).unwrap();
    fs::write(&old_file, b"{}").unwrap();
    let newer_ver = aigit_graph::PARSER_VERSION + 10;
    let newer_file = cache::entry_path(
        repo.cache_dir(),
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        Lang::Rust,
        newer_ver,
    );
    fs::create_dir_all(newer_file.parent().unwrap()).unwrap();
    fs::write(&newer_file, b"{}").unwrap();

    lab.git(&lab.repo(), &["config", "aigit-graph.cacheMaxEntries", "2"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-graph.snapshotMaxEntries", "1"],
    );
    let gc_out = lab.graph_cli(&["gc"]);
    assert_eq!(gc_out["ok"], true, "{gc_out}");
    assert_eq!(gc_out["removed_stale_version"], 1, "{gc_out}");
    // 保留 2 条 blob + 1 份整树快照 = 3。
    assert_eq!(gc_out["kept"], 3, "{gc_out}");
    assert!(
        gc_out["removed_overflow"].as_u64().unwrap() >= 4,
        "{gc_out}"
    );
    assert!(!cache::version_dir(repo.cache_dir(), 1).exists());
    assert!(
        newer_file.is_file(),
        "gc must never remove newer parser_version dir"
    );

    // 3. 非法配置值（含 snapshotMaxEntries）在 `aigit graph gc` 中显式报 config 错。
    lab.git(
        &lab.repo(),
        &["config", "aigit-graph.snapshotMaxEntries", "bad-snap-n"],
    );
    let bad_snap = lab.graph_cli_raw(&lab.repo(), &["gc"]);
    assert!(!bad_snap.status.success());
    let err_snap: serde_json::Value = serde_json::from_slice(&bad_snap.stdout).unwrap();
    assert_eq!(err_snap["error"], "config", "{err_snap}");

    lab.git(
        &lab.repo(),
        &["config", "aigit-graph.snapshotMaxEntries", "32"],
    );
    lab.git(
        &lab.repo(),
        &["config", "aigit-graph.cacheMaxAgeDays", "not-a-num"],
    );
    let bad = lab.graph_cli_raw(&lab.repo(), &["gc"]);
    assert!(!bad.status.success());
    let err_json: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(err_json["error"], "config", "{err_json}");
}
