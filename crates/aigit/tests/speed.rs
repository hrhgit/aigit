//! How many gits the commands an agent's hook runs at every step start.
mod common;

use common::Lab;
use std::fs;
use std::path::Path;

/// The git commands (the word after git's own options) that `aigit <args>`
/// started in `dir`, in the order they started.
fn started(lab: &Lab, dir: &Path, name: &str, args: &[&str]) -> Vec<String> {
    let trace = lab.root.join(name);
    fs::create_dir_all(&trace).unwrap();
    let traced = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
    let r = lab.run(dir, args, &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let mut gits = vec![];
    for file in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(file.unwrap().path()).unwrap().lines() {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            if event["event"] != "start" {
                continue;
            }
            let argv: Vec<&str> = event["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            // `git -C <dir> --literal-pathspecs add …`: the first word that
            // is not an option of git's own or the value of `-C`.
            let mut words = argv.iter().skip(1);
            while let Some(word) = words.next() {
                if *word == "-C" || *word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push((
                        event["time"].as_str().unwrap().to_string(),
                        word.to_string(),
                    ));
                    break;
                }
            }
        }
    }
    gits.sort();
    gits.into_iter().map(|(_, git)| git).collect()
}

// 改了一个文件之后的 publish 直接沿路径编辑上一版的树，不拷不写私有索引，
// 有库模式下不起任何 git 进程（新版本的引用也在进程里直接建）。
#[test]
fn publishing_one_file_starts_only_the_gits_that_read_it() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without the library every ref is made by a git
    }
    let lab = Lab::new("speed-publish");
    let w = lab.connect("w1");
    let chained = lab.git(&lab.repo(), &["config", "--get", "aigit.mainHookChained"]);
    assert_eq!(chained.trim(), "none");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish", "--path", "f.txt"]);
    lab.set_line(&w, "f.txt", 3, "three");
    let gits = started(&lab, &w, "trace-publish", &["publish", "--path", "f.txt"]);
    assert!(gits.is_empty(), "{gits:?}");
    // Status samples the temporary index without constructing a tree.
    let gits = started(&lab, &w, "trace-status", &["status"]);
    assert_eq!(
        gits.iter().filter(|cmd| *cmd == "diff-index").count(),
        1,
        "{gits:?}"
    );
    assert!(!gits.iter().any(|cmd| cmd == "write-tree"), "{gits:?}");
}

// 单个普通文件的替换把改暂存和刷新合在一次 Git 调用中。
#[test]
fn clean_follow_needs_at_most_four_gits_per_directory() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("speed-follow");
    let repo = lab.repo();
    let dirs = [lab.connect("one"), lab.connect("two"), lab.connect("three")];
    let old = lab.main();
    lab.write(&repo, "f.txt", "new version\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let target = lab.main();
    assert_ne!(target, old);
    for dir in &dirs {
        assert_eq!(lab.git(dir, &["rev-parse", "HEAD"]), old);
    }
    let gits = started(&lab, &repo, "trace-follow", &["queue", "run"]);
    let tree = lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"]);
    for dir in &dirs {
        assert_eq!(lab.git(dir, &["rev-parse", "HEAD"]), target);
        assert_eq!(lab.read(dir, "f.txt"), "new version\n");
        assert_eq!(lab.git(dir, &["write-tree"]), tree);
    }
    assert_eq!(gits.len(), 4 * dirs.len(), "{gits:?}");
    for command in ["add", "read-tree", "update-index", "update-ref"] {
        assert_eq!(
            gits.iter().filter(|name| *name == command).count(),
            dirs.len(),
            "{gits:?}"
        );
    }
    let idle = started(&lab, &repo, "trace-idle", &["queue", "run"]);
    assert!(idle.is_empty(), "{idle:?}");
}

#[test]
fn clean_follow_keeps_decomposed_index_path_when_git_precomposes_arguments() {
    let lab = Lab::new("speed-follow-decomposed");
    let repo = lab.repo();
    let path = "e\u{301}.txt";
    lab.git(&repo, &["config", "core.precomposeUnicode", "false"]);
    lab.write(&repo, path, "old\n");
    lab.quiet(&repo, &["land", "-m", "seed decomposed name"]);
    lab.quiet(&repo, &["queue", "run"]);
    let peer = lab.connect("peer");
    lab.write(&repo, path, "new\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let target = lab.main();
    assert_ne!(lab.git(&peer, &["rev-parse", "HEAD"]), target);
    lab.git(&repo, &["config", "core.precomposeUnicode", "true"]);
    let gits = started(&lab, &repo, "trace-follow", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), target, "{gits:?}");
    assert_eq!(lab.read(&peer, path), "new\n");
    assert_eq!(
        lab.git(&peer, &["write-tree"]),
        lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(gits.iter().filter(|g| *g == "update-index").count(), 1);
    }
}

// publish、status 的回答里带着 HEAD 在哪个提交：插件用不着再起一个 git 去问。
#[test]
fn a_report_says_where_head_is() {
    let lab = Lab::new("speed-head");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let head = lab.git(&w, &["rev-parse", "HEAD"]);
    let r = lab.ok(&w, &["publish"]);
    assert_eq!(r["head"], head.trim());
    lab.git(&w, &["commit", "-qam", "two"]);
    let head = lab.git(&w, &["rev-parse", "HEAD"]);
    assert_eq!(lab.ok(&w, &["status"])["head"], head.trim());
}

// publish 复用内核返回的 status 时，不带出仅属 publish 请求的 `added` 字段，与 `status` 一致。
#[test]
fn publish_reused_status_matches_status_shape() {
    let lab = Lab::new("speed-status-reuse");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let pub1 = lab.ok(&w, &["publish"]);
    assert!(pub1["status"].get("added").is_none(), "{pub1}");
    let st1 = lab.ok(&w, &["status"]);
    assert_eq!(pub1["status"], st1["status"]);

    // Unchanged publish reuses center_state's status too.
    let pub2 = lab.ok(&w, &["publish", "--path", "f.txt"]);
    assert!(pub2["published"].is_null(), "{pub2}");
    assert!(pub2["status"].get("added").is_none(), "{pub2}");
    assert_eq!(pub2["status"], st1["status"]);
}

/// Seed a repo with `dirs * per_dir` files using `git fast-import` so setup stays fast.
fn seed_many_files(lab: &Lab, dirs: usize, per_dir: usize) -> std::path::PathBuf {
    use std::io::Write;
    use std::process::Stdio;

    let repo = lab.repo();
    let mut child = lab
        .command("git", &repo)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = std::io::BufWriter::new(child.stdin.take().unwrap());
        let parent = lab.git(&repo, &["rev-parse", "refs/heads/main"]);
        writeln!(stdin, "commit refs/heads/main").unwrap();
        writeln!(
            stdin,
            "committer tester <tester@example.invalid> 1700000000 +0000"
        )
        .unwrap();
        let msg = format!("seed {} files", dirs * per_dir);
        writeln!(stdin, "data {}\n{msg}", msg.len()).unwrap();
        writeln!(stdin, "from {parent}").unwrap();
        let body = b"line 1\nline 2\nline 3\n";
        for d in 0..dirs {
            for f in 0..per_dir {
                writeln!(stdin, "M 100644 inline d{d:03}/f{f:03}.txt").unwrap();
                writeln!(stdin, "data {}", body.len()).unwrap();
                stdin.write_all(body).unwrap();
            }
        }
        writeln!(stdin, "done").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    lab.git(&repo, &["reset", "--hard", "-q", "refs/heads/main"]);
    let head = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &head]);
    lab.settle();
    let w = lab.connect("w");
    lab.write(&w, "d000/f000.txt", "warm\n");
    let first = lab.quiet(&w, &["publish"]);
    assert_eq!(first["snapshot"], "full");
    w
}

// `publish --path <单个文件>` 直接沿改到的路径编辑上一版的树，不拷不写整个私有索引，
// 耗时不随仓库文件数线性增长（50 倍文件数下中位数比值远低于线性，且不改写 aigit-index）。
#[test]
fn publish_path_does_not_scale_linearly_with_file_count() {
    use std::time::{Duration, Instant};

    let (large_dirs, large_per_dir) = if common::expensive() {
        (100, 200) // 20,000 files (100x)
    } else {
        (100, 100) // 10,000 files (50x)
    };
    let small_lab = Lab::new("speed-scale-small");
    let large_lab = Lab::new("speed-scale-large");
    let small_w = seed_many_files(&small_lab, 20, 10); // 200 files
    let large_w = seed_many_files(&large_lab, large_dirs, large_per_dir);

    let index_stamp = |lab: &Lab, w: &Path| {
        let gd = lab.git(w, &["rev-parse", "--absolute-git-dir"]);
        aigit_core::platform::file_stamp(&Path::new(&gd).join("aigit-index")).unwrap()
    };
    let small_idx_before = index_stamp(&small_lab, &small_w);
    let large_idx_before = index_stamp(&large_lab, &large_w);

    // One warmup pass each.
    for (lab, w) in [(&small_lab, &small_w), (&large_lab, &large_w)] {
        lab.write(w, "d000/f000.txt", "warmup\n");
        let r = lab.ok(w, &["publish", "--path", "d000/f000.txt"]);
        assert_eq!(r["snapshot"], "paths", "{r}");
    }

    let iters = 7usize;
    let mut small_times: Vec<Duration> = Vec::with_capacity(iters);
    let mut large_times: Vec<Duration> = Vec::with_capacity(iters);
    for i in 0..iters {
        let content = format!("iter {i}\n");
        small_lab.write(&small_w, "d000/f000.txt", &content);
        let t0 = Instant::now();
        let r_s = small_lab.ok(&small_w, &["publish", "--path", "d000/f000.txt"]);
        small_times.push(t0.elapsed());
        assert_eq!(r_s["snapshot"], "paths", "{r_s}");
        let c_s = r_s["published"].as_str().unwrap();
        assert_eq!(
            small_lab.git(&small_w, &["show", &format!("{c_s}:d000/f000.txt")]),
            format!("iter {i}")
        );

        large_lab.write(&large_w, "d000/f000.txt", &content);
        let t1 = Instant::now();
        let r_l = large_lab.ok(&large_w, &["publish", "--path", "d000/f000.txt"]);
        large_times.push(t1.elapsed());
        assert_eq!(r_l["snapshot"], "paths", "{r_l}");
        let c_l = r_l["published"].as_str().unwrap();
        assert_eq!(
            large_lab.git(&large_w, &["show", &format!("{c_l}:d000/f000.txt")]),
            format!("iter {i}")
        );
    }

    assert_eq!(
        index_stamp(&small_lab, &small_w),
        small_idx_before,
        "publish --path must not rewrite aigit-index (small repo)"
    );
    assert_eq!(
        index_stamp(&large_lab, &large_w),
        large_idx_before,
        "publish --path must not rewrite aigit-index (large repo)"
    );

    small_times.sort();
    large_times.sort();
    let small_med = small_times[iters / 2];
    let large_med = large_times[iters / 2];
    let ratio = large_med.as_secs_f64() / small_med.as_secs_f64().max(1e-6);
    eprintln!(
        "publish --path scaling: 200 files median={:.2}ms, {} files median={:.2}ms, ratio={ratio:.2}x",
        small_med.as_secs_f64() * 1000.0,
        large_dirs * large_per_dir,
        large_med.as_secs_f64() * 1000.0,
    );
    assert!(
        ratio < 4.0,
        "publish --path scaled too steeply with file count: small={small_med:?}, large={large_med:?}, ratio={ratio:.2}x"
    );
}
