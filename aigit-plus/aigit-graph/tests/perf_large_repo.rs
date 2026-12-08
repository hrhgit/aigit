//! 对应 `docs/plus/graph.md`“要测的”第 5 条（全量/重度级：`AIGIT_TEST_LONG=1`）：
//! 20,000 个源码文件的仓库，量第一次冷建图、缓存热建图和增量更新耗时。

mod common;

use aigit_graph::Graph;
use common::Lab;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Instant;

const FILE_COUNT: usize = 20_000;
const DELTA_FILES: usize = 5;

#[test]
fn perf_20k_files_cold_warm_and_incremental() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::bare_repo("perf-20k");
    let repo_dir = lab.repo();

    // 用 `git fast-import` 一次性写入 20,000 个 Rust/Python/TypeScript 文件，并做一个改动 5 个文件的第二提交。
    let t_gen = Instant::now();
    fast_import_20k(&lab, &repo_dir);
    let gen_ms = t_gen.elapsed().as_millis();

    let c1 = lab.git(&repo_dir, &["rev-parse", "main~1"]);
    let c2 = lab.git(&repo_dir, &["rev-parse", "main"]);
    let repo = lab.graph_repo();

    // 1. 首次冷建图（20,000 个文件，空缓存）。
    let t1 = Instant::now();
    let g1 = Graph::build(&repo, &c1).unwrap();
    let cold = t1.elapsed();
    assert_eq!(g1.stats.total_files, FILE_COUNT);
    assert_eq!(g1.stats.parsed_files, FILE_COUNT);
    assert_eq!(g1.stats.unknown_files, 0);
    assert_eq!(g1.stats.parsed_blobs, FILE_COUNT);
    assert_eq!(g1.stats.cache_hits, 0);

    // 2. 新提交改了 5 个文件，走进程外/全量 `Graph::build`（命中 19,995 个磁盘缓存，只解析 5 个）。
    let t2 = Instant::now();
    let g2_build = Graph::build(&repo, &c2).unwrap();
    let warm_build = t2.elapsed();
    assert_eq!(g2_build.stats.total_files, FILE_COUNT);
    assert_eq!(g2_build.stats.cache_hits, FILE_COUNT - DELTA_FILES);
    assert_eq!(g2_build.stats.cache_misses, DELTA_FILES);
    assert_eq!(g2_build.stats.parsed_blobs, DELTA_FILES);

    // 3. 基于内存里的 `g1` 增量更新到 `c2`（`git diff-tree` 只看 5 个变更文件）。
    let t3 = Instant::now();
    let g2_inc = g1.update(&repo, &c2).unwrap();
    let inc_cached = t3.elapsed();
    assert_eq!(g2_inc.files.len(), FILE_COUNT);
    assert_eq!(g2_inc.stats.cache_hits, DELTA_FILES);
    assert_eq!(g2_inc.stats.parsed_blobs, 0);

    // 4. 再做一个改了 5 个未缓存文件的提交 `c3`，量带冷解析的 `Graph::update`。
    fast_import_delta(&lab, &repo_dir, &c2);
    let c3 = lab.git(&repo_dir, &["rev-parse", "main"]);
    let t4 = Instant::now();
    let g3_inc = g2_inc.update(&repo, &c3).unwrap();
    let inc_parse = t4.elapsed();
    assert_eq!(g3_inc.stats.parsed_blobs, DELTA_FILES);

    // 抽查跨文件查询仍然正确。
    assert_eq!(g3_inc.defs_of("fn_0").len(), 1);
    assert_eq!(g3_inc.defs_of("fn_100").len(), 1);
    assert!(!g3_inc.refs_of("fn_100").is_empty());

    eprintln!(
        "aigit-graph 20k bench (gen={gen_ms}ms): cold_build={:.3}s, warm_build_5delta={:.3}s, update_5delta_parse={:.3}s, update_5delta_cached={:.3}s",
        cold.as_secs_f64(),
        warm_build.as_secs_f64(),
        inc_parse.as_secs_f64(),
        inc_cached.as_secs_f64(),
    );
}

fn fast_import_20k(lab: &Lab, repo_dir: &Path) {
    let mut child = lab
        .cmd(Path::new("git"), repo_dir)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git fast-import");

    let mut stdin = std::io::BufWriter::new(child.stdin.take().unwrap());
    writeln!(stdin, "commit refs/heads/main").unwrap();
    writeln!(stdin, "mark :1").unwrap();
    writeln!(
        stdin,
        "committer tester <t@example.invalid> 1700000000 +0000"
    )
    .unwrap();
    writeln!(stdin, "data 4\ninit").unwrap();

    for i in 0..FILE_COUNT {
        let dir = i / 200;
        let prev = i.saturating_sub(1);
        let (path, body) = match i % 3 {
            0 => (
                format!("pkg_{dir:03}/m_{i:05}.rs"),
                format!(
                    "pub struct S_{i} {{ pub v: i32 }}\npub fn fn_{i}(x: i32) -> i32 {{ fn_{prev}(x) + 1 }}\n"
                ),
            ),
            1 => (
                format!("pkg_{dir:03}/m_{i:05}.py"),
                format!(
                    "class C_{i}:\n    pass\ndef fn_{i}(x: int) -> int:\n    return fn_{prev}(x) + 1\n"
                ),
            ),
            _ => (
                format!("pkg_{dir:03}/m_{i:05}.ts"),
                format!(
                    "export interface I_{i} {{ v: number }}\nexport function fn_{i}(x: number): number {{ return fn_{prev}(x) + 1; }}\n"
                ),
            ),
        };
        writeln!(stdin, "M 100644 inline {path}").unwrap();
        writeln!(stdin, "data {}", body.len()).unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
    }

    // 第二个提交改 5 个文件。
    writeln!(stdin, "commit refs/heads/main").unwrap();
    writeln!(
        stdin,
        "committer tester <t@example.invalid> 1700000001 +0000"
    )
    .unwrap();
    writeln!(stdin, "data 6\ndelta1").unwrap();
    writeln!(stdin, "from :1").unwrap();
    for i in 0..DELTA_FILES {
        let body = format!(
            "pub struct S_{i} {{ pub v: i64 }}\npub fn fn_{i}(x: i64, y: i64) -> i64 {{ x + y }}\n"
        );
        let path = match i % 3 {
            0 => format!("pkg_000/m_{i:05}.rs"),
            1 => format!("pkg_000/m_{i:05}.py"),
            _ => format!("pkg_000/m_{i:05}.ts"),
        };
        let body = match i % 3 {
            0 => body,
            1 => format!("def fn_{i}(x: int, y: int) -> int:\n    return x + y\n"),
            _ => format!(
                "export function fn_{i}(x: number, y: number): number {{ return x + y; }}\n"
            ),
        };
        writeln!(stdin, "M 100644 inline {path}").unwrap();
        writeln!(stdin, "data {}", body.len()).unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
    }
    writeln!(stdin, "done").unwrap();
    drop(stdin);

    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn fast_import_delta(lab: &Lab, repo_dir: &Path, parent: &str) {
    let mut child = lab
        .cmd(Path::new("git"), repo_dir)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git fast-import");
    let mut stdin = std::io::BufWriter::new(child.stdin.take().unwrap());
    writeln!(stdin, "commit refs/heads/main").unwrap();
    writeln!(
        stdin,
        "committer tester <t@example.invalid> 1700000002 +0000"
    )
    .unwrap();
    writeln!(stdin, "data 6\ndelta2").unwrap();
    writeln!(stdin, "from {parent}").unwrap();
    for i in 10..(10 + DELTA_FILES) {
        let (path, body) = match i % 3 {
            0 => (
                format!("pkg_000/m_{i:05}.rs"),
                format!("pub fn fn_{i}(x: i32, z: i32) -> i32 {{ x + z }}\n"),
            ),
            1 => (
                format!("pkg_000/m_{i:05}.py"),
                format!("def fn_{i}(x: int, z: int) -> int:\n    return x + z\n"),
            ),
            _ => (
                format!("pkg_000/m_{i:05}.ts"),
                format!(
                    "export function fn_{i}(x: number, z: number): number {{ return x + z; }}\n"
                ),
            ),
        };
        writeln!(stdin, "M 100644 inline {path}").unwrap();
        writeln!(stdin, "data {}", body.len()).unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
    }
    writeln!(stdin, "done").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fast-import delta failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
