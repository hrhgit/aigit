//! `aigit graph` 外部命令与库查询接口的默认级集成测试。

use crate::common;
use crate::common::Lab;
use aigit_graph::{DefKind, Graph, RefKind};
use serde_json::Value;

#[test]
fn cli_queries_names_and_paths_across_rust_python_ts() {
    let lab = Lab::new("cli-basic");
    let main_commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    // 不传 `--json` 时也固定输出 JSON；默认查主干。
    let v = lab.graph_cli(&[
        "--name",
        "compute",
        "--name",
        "calc",
        "--name",
        "formatLabel",
        "--path",
        "src/api.rs",
        "--path",
        "src/nonexistent.rs",
    ]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["commit"], main_commit);
    assert_eq!(v["parser_version"], aigit_graph::PARSER_VERSION);
    assert_eq!(v["stats"]["total_files"], 7);
    assert_eq!(v["stats"]["parsed_files"], 6);
    assert_eq!(v["stats"]["unknown_files"], 1);

    let names = v["names"].as_array().unwrap();
    assert_eq!(names.len(), 3);

    // Rust: `compute` 定义在 src/api.rs，被 src/app.rs 导入与调用（注释和字符串里的不算）。
    let compute = &names[0];
    assert_eq!(compute["name"], "compute");
    assert_eq!(compute["defs"].as_array().unwrap().len(), 1);
    assert_eq!(compute["defs"][0]["path"], "src/api.rs");
    assert_eq!(compute["defs"][0]["kind"], "fn");
    assert_eq!(
        compute["defs"][0]["signature"],
        "pub fn compute(a: i32) -> i32"
    );
    let comp_refs = compute["refs"].as_array().unwrap();
    let call_ref = comp_refs
        .iter()
        .find(|r| r["path"] == "src/app.rs" && r["kind"] == "call")
        .expect("call ref in src/app.rs");
    assert_eq!(call_ref["lines"], serde_json::json!([6]));

    // Python: `calc`
    let calc = &names[1];
    assert_eq!(calc["defs"][0]["path"], "py/calc.py");
    assert!(
        calc["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "py/main.py" && r["kind"] == "call")
    );

    // TypeScript/TSX: `formatLabel`
    let fmt = &names[2];
    assert_eq!(fmt["defs"][0]["path"], "web/fmt.ts");
    assert!(
        fmt["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "web/app.tsx" && r["kind"] == "call")
    );

    // 路径查询：存在的路径带 defs/refs/defined_in/referenced_by，不存在的明确标 missing。
    let paths = v["paths"].as_array().unwrap();
    assert_eq!(paths[0]["path"], "src/api.rs");
    assert_eq!(paths[0]["exists"], true);
    assert_eq!(paths[0]["status"], "ok");
    assert!(
        paths[0]["referenced_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "src/app.rs" && r["name"] == "compute")
    );

    assert_eq!(paths[1]["path"], "src/nonexistent.rs");
    assert_eq!(paths[1]["exists"], false);
    assert_eq!(paths[1]["status"], "missing");

    // `aigit --json graph ...` 同样可用且命中缓存。
    let v2 = lab.aigit(&lab.repo(), &["graph", "--name", "Config"]);
    assert_eq!(v2["ok"], true);
    assert_eq!(v2["stats"]["cache_hits"], 6);
    assert_eq!(v2["stats"]["parsed_blobs"], 0);
}

#[test]
fn cli_reports_error_as_json_for_bad_commit_and_falls_back_to_head() {
    let lab = Lab::bare_repo("cli-head-and-err");
    lab.write(&lab.repo(), "src/a.rs", "pub fn alpha() {}\n");
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "init"]);
    let head = lab.git(&lab.repo(), &["rev-parse", "HEAD"]);

    // 未跑 `aigit init`（没有 refs/aigit/main）时，默认退到 HEAD。
    let ok = lab.graph_cli(&["--name", "alpha"]);
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["commit"], head);
    assert_eq!(ok["names"][0]["defs"][0]["path"], "src/a.rs");

    // 坏提交号返回非 0 且输出结构化 JSON 错误，不静默吞掉。
    let bad = lab.graph_cli_raw(&lab.repo(), &["--commit", "no_such_ref_12345"]);
    assert!(!bad.status.success());
    let err_json: Value = serde_json::from_slice(&bad.stdout).expect("error output should be JSON");
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["error"], "no_commit");
}

#[test]
fn same_name_across_files_matches_all_defs_and_incremental_update_matches_full() {
    let lab = Lab::new("same-name-and-update");
    let wt = lab.connect("w1");
    let c1 = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    // 另加一个文件定义同名 `compute` 并加一个依赖链 `src/top.rs -> src/app.rs -> src/api.rs`。
    lab.write(
        &wt,
        "src/alt.rs",
        "pub fn compute(x: u64) -> u64 {\n    x * 3\n}\n",
    );
    lab.write(
        &wt,
        "src/top.rs",
        "use crate::app::run;\n\npub fn top() -> i32 {\n    run(&todo!())\n}\n",
    );
    let c2 = lab.land(&wt);

    let repo = lab.graph_repo();
    let g1 = Graph::build(&repo, &c1).unwrap();
    let g2_inc = g1.update(&repo, &c2).unwrap();
    let g2_full = Graph::build(&repo, &c2).unwrap();

    // 增量更新只解析新出现的两个 blob，且结果与全量建图逐文件一致。
    assert_eq!(g2_inc.stats.parsed_blobs, 2);
    assert_eq!(g2_inc.files, g2_full.files);

    // 不做类型推断：两个同名 `compute` 定义都算上。
    let defs = g2_inc.defs_of("compute");
    let def_paths: Vec<&str> = defs.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(def_paths, vec!["src/alt.rs", "src/api.rs"]);
    assert!(defs.iter().all(|d| d.kind == DefKind::Fn));

    // 传递依赖 / 反向依赖。
    let deps = g2_inc.transitive_dependencies(&["src/top.rs"]);
    assert_eq!(
        deps,
        vec!["src/alt.rs", "src/api.rs", "src/app.rs", "src/top.rs"]
    );
    let rev = g2_inc.transitive_dependents(&["src/api.rs"]);
    assert_eq!(rev, vec!["src/api.rs", "src/app.rs", "src/top.rs"]);

    // 确认 `refs_of` 能取到引用种类和行号。
    let run_refs = g2_inc.refs_of("run");
    assert!(
        run_refs
            .iter()
            .any(|r| r.path == "src/top.rs" && r.kind == RefKind::Call && r.lines == vec![4])
    );

    // 存在性查询（不复制 Vec）与 defs_of / refs_of 语义一致。
    assert!(g2_inc.has_def("compute"));
    assert!(g2_inc.has_ref("compute"));
    assert!(g2_inc.has_symbol("compute"));
    assert!(g2_inc.has_def("top"));
    assert!(!g2_inc.has_ref("top"));
    assert!(g2_inc.has_symbol("top"));
    assert!(!g2_inc.has_def("no_such_symbol_xyz"));
    assert!(!g2_inc.has_ref("no_such_symbol_xyz"));
    assert!(!g2_inc.has_symbol("no_such_symbol_xyz"));
}

#[test]
fn resolve_commit_and_tree_and_fast_oid_update_validate_inputs() {
    let lab = Lab::new("resolve-and-fast-oid");
    let wt = lab.connect("w");
    let c1 = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let t1 = lab.git(&lab.repo(), &["rev-parse", &format!("{c1}^{{tree}}")]);

    lab.write(&wt, "src/added.rs", "pub fn fast_oid_fn() -> i32 { 7 }\n");
    let c2 = lab.land(&wt);
    let t2 = lab.git(&lab.repo(), &["rev-parse", &format!("{c2}^{{tree}}")]);

    let repo = lab.graph_repo();
    assert_eq!(
        repo.resolve_commit_and_tree(Some(&c1)).unwrap(),
        (c1.clone(), t1.clone())
    );
    assert_eq!(
        repo.resolve_commit_and_tree(None).unwrap(),
        (c2.clone(), t2.clone())
    );
    // 树对象号、区间写法、选项前缀、缺失引用均明确报 no_commit。
    for bad in [&t1, "HEAD~1..HEAD", "-badflag", "no_such_ref_999", ""] {
        let err = repo.resolve_commit_and_tree(Some(bad)).unwrap_err();
        assert_eq!(err.code, "no_commit", "input={bad:?} err={err:?}");
    }

    // update_in_place_with 传入规范 40 位提交号走快路径（等价于符号修订号），
    // 且对不存在的 40 位号或树对象号显式报 no_commit。
    let g1 = Graph::build(&repo, &c1).unwrap();
    let g2_fast = g1.update(&repo, &c2).unwrap();
    let g2_sym = g1.update(&repo, common::MAIN).unwrap();
    assert_eq!(g2_fast.commit, c2);
    assert_eq!(g2_fast.files, g2_sym.files);
    assert!(g2_fast.has_def("fast_oid_fn"));
    assert!(!g1.has_def("fast_oid_fn"));

    // 同提交快路径无改动、统计清零。
    let mut g2_same = g2_fast.clone();
    g2_same.update_in_place(&repo, &c2).unwrap();
    assert_eq!(g2_same.stats.parsed_blobs, 0);
    assert_eq!(g2_same.stats.cache_hits, 0);

    let bad_zero = "0000000000000000000000000000000000000000";
    assert_eq!(
        g1.update(&repo, bad_zero).unwrap_err().code,
        "no_commit",
        "nonexistent 40-hex oid must fail"
    );
    assert_eq!(
        g1.update(&repo, &t2).unwrap_err().code,
        "no_commit",
        "tree oid must not be accepted as commit"
    );
}

#[test]
fn chained_updates_overlay_matches_fresh_build_across_edit_delete_and_broken_file() {
    let lab = Lab::new("layered-update");
    let c0 = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    // 提交 1：新增 src/extra.rs（引用 compute）并修改 src/app.rs。
    let w1 = lab.connect("s1");
    lab.write(
        &w1,
        "src/extra.rs",
        "use crate::api::compute;\npub fn extra_only() -> i32 { compute(3) }\n",
    );
    let c1 = lab.land(&w1);

    // 提交 2：删除 src/app.rs，并把 src/extra.rs 改坏成 parse_error。
    let w2 = lab.connect("s2");
    std::fs::remove_file(w2.join("src/app.rs")).unwrap();
    lab.write(&w2, "src/extra.rs", "pub fn broken( {{{ >>> )))\n");
    let c2 = lab.land(&w2);

    // 提交 3：修复 src/extra.rs 并删除 compute 定义。
    let w3 = lab.connect("s3");
    lab.write(&w3, "src/extra.rs", "pub fn brand_new() -> i32 { 9 }\n");
    lab.write(
        &w3,
        "src/api.rs",
        "pub struct Config { pub retries: usize }\n",
    );
    let c3 = lab.land(&w3);

    let repo = lab.graph_repo();
    let g0 = Graph::build(&repo, &c0).unwrap();
    // 链式 update（原图 g0 保持不变，每步叠在基底上不复制整张倒排表）。
    let g1 = g0.update(&repo, &c1).unwrap();
    let g2 = g1.update(&repo, &c2).unwrap();
    let g3 = g2.update(&repo, &c3).unwrap();

    // 原图 g0 不受后续 update 污染。
    assert!(g0.has_def("compute"));
    assert!(g0.has_ref("compute"));
    assert!(!g0.has_def("extra_only"));

    let syms = [
        "compute",
        "Config",
        "run",
        "extra_only",
        "brand_new",
        "calc",
    ];
    for (commit, inc) in [(&c1, &g1), (&c2, &g2), (&c3, &g3)] {
        let fresh = Graph::build(&repo, commit).unwrap();
        assert_eq!(inc.files, fresh.files, "files mismatch at {commit}");
        for s in syms {
            assert_eq!(inc.has_def(s), fresh.has_def(s), "has_def {s} at {commit}");
            assert_eq!(inc.has_ref(s), fresh.has_ref(s), "has_ref {s} at {commit}");
            assert_eq!(inc.defs_of(s), fresh.defs_of(s), "defs_of {s} at {commit}");
            assert_eq!(inc.refs_of(s), fresh.refs_of(s), "refs_of {s} at {commit}");
        }
        assert_eq!(
            inc.dependencies_of("src/extra.rs"),
            fresh.dependencies_of("src/extra.rs")
        );
        assert_eq!(
            inc.dependents_of("src/api.rs"),
            fresh.dependents_of("src/api.rs")
        );
    }

    // 反向从 g3 回到 c0，结果也与 g0 一致。
    let g_back = g3.update(&repo, &c0).unwrap();
    assert_eq!(g_back.files, g0.files);
    for s in syms {
        assert_eq!(g_back.defs_of(s), g0.defs_of(s));
        assert_eq!(g_back.refs_of(s), g0.refs_of(s));
    }
}

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let lab = Lab::new("closed-pipe");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = lab
        .cmd(std::path::Path::new(common::graph_bin()), &lab.repo())
        .arg("--all")
        .stdout(writer)
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.status.code(), Some(141));
}
