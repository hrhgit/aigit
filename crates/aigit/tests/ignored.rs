//! Newly ignored or `git rm --cached` files leave `aigit-index`, while files
//! tracked in `HEAD` or force-added to the real index (`git add -f`) stay.

use crate::common::{Lab, MAIN};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn tree_files(lab: &Lab, dir: &Path, commit: &str) -> Vec<String> {
    lab.git(dir, &["ls-tree", "-r", "--name-only", commit])
        .lines()
        .map(str::to_string)
        .collect()
}

fn traced_gits(lab: &Lab, dir: &Path, name: &str, args: &[&str]) -> Vec<String> {
    let trace = lab.root.join(name);
    fs::create_dir_all(&trace).unwrap();
    let traced = [
        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ("AIGIT_NO_RUNNER", "1"),
    ];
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
            let mut words = argv.iter().skip(1);
            while let Some(word) = words.next() {
                if *word == "-C" || *word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits
}

#[test]
fn matching_plain_indexes_need_no_ignore_queries_on_cold_scan() {
    let lab = Lab::new("ignored-cold");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "f.txt\n");
    lab.git(&w, &["add", ".gitignore"]);
    lab.set_line(&w, "f.txt", 2, "cold");
    let gits = traced_gits(&lab, &w, "trace-cold", &["publish"]);
    let queries = gits.iter().filter(|g| g.as_str() == "ls-files").count();
    let expected = if std::env::var_os("AIGIT_NO_LIB").is_some() {
        2
    } else {
        0
    };
    assert_eq!(queries, expected, "{gits:?}");
}

#[test]
fn same_length_indexes_reconcile_both_directions_in_one_scan() {
    let lab = Lab::new("ignored-both");
    let w = lab.connect("w");
    lab.write(&w, "gone.log", "private only\n");
    lab.ok(&w, &["publish"]);
    lab.write(&w, ".gitignore", "*.log\n");
    lab.write(&w, "kept.log", "force added\n");
    lab.git(&w, &["add", "-f", ".gitignore", "kept.log"]);
    let published = lab.ok(&w, &["publish"]);
    let version = published["published"].as_str().unwrap();
    let files = tree_files(&lab, &w, version);
    assert!(!files.iter().any(|name| name == "gone.log"), "{files:?}");
    assert_eq!(
        lab.git(&w, &["show", &format!("{version}:kept.log")]),
        "force added"
    );
    assert_eq!(lab.read(&w, "gone.log"), "private only\n");
}

#[test]
fn different_index_paths_share_one_exact_nested_ignore_query() {
    let lab = Lab::new("ignored-delta");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "");
    lab.write(&w, "nested/drop.tmp", "private only\n");
    lab.write(&w, "nested/keep.tmp", "negated rule\n");
    lab.ok(&w, &["publish"]);

    lab.write(&w, "nested/.gitignore", "*.tmp\n!keep.tmp\n");
    lab.write(&w, "nested/forced.tmp", "force added\n");
    lab.git(&w, &["add", "nested/.gitignore"]);
    lab.git(&w, &["add", "-f", "nested/forced.tmp"]);

    let gits = traced_gits(&lab, &w, "trace-delta", &["publish"]);
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(
            gits.iter().filter(|g| g.as_str() == "check-ignore").count(),
            1,
            "{gits:?}"
        );
        assert!(!gits.iter().any(|g| g == "ls-files"), "{gits:?}");
    } else {
        assert_eq!(
            gits.iter().filter(|g| g.as_str() == "ls-files").count(),
            2,
            "{gits:?}"
        );
    }
    lab.set_line(&w, "f.txt", 2, "verify the same snapshot contents");
    let version = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_owned();
    let files = tree_files(&lab, &w, &version);
    assert!(
        files.contains(&"nested/forced.tmp".to_string()),
        "{files:?}"
    );
    assert!(!files.contains(&"nested/drop.tmp".to_string()), "{files:?}");
    assert!(files.contains(&"nested/keep.tmp".to_string()), "{files:?}");
    assert_eq!(lab.read(&w, "nested/drop.tmp"), "private only\n");
}

#[test]
fn private_only_head_entry_needs_no_ignore_query() {
    let lab = Lab::new("ignored-head-delta");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "keep.tmp\n");
    lab.write(&w, "keep.tmp", "kept in head\n");
    lab.git(&w, &["add", ".gitignore"]);
    lab.git(&w, &["add", "-f", "keep.tmp"]);
    lab.git(&w, &["commit", "-q", "-m", "seed ignored HEAD path"]);
    lab.ok(&w, &["land", "-m", "seed ignored HEAD path"]);
    lab.settle();
    lab.git(&w, &["rm", "-q", "--cached", "keep.tmp"]);
    let gits = traced_gits(&lab, &w, "trace-head-delta", &["publish"]);
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(!gits.iter().any(|g| g == "check-ignore"), "{gits:?}");
        assert!(!gits.iter().any(|g| g == "ls-files"), "{gits:?}");
    }
    let head = lab.git(&w, &["rev-parse", "HEAD"]);
    assert!(tree_files(&lab, &w, &head).contains(&"keep.tmp".to_string()));
}

// 文件先进一个版本并落上主干，再加进 .gitignore 并 git rm --cached 提交，
// 后续 publish/land 后主干不再保留它，本地文件也还在。
#[test]
fn newly_ignored_and_rm_cached_file_leaves_main() {
    let lab = Lab::new("ignored-rm-cached");
    let w = lab.connect("w");
    lab.write(&w, "secret.env", "TOKEN=1\n");
    lab.git(&w, &["add", "secret.env"]);
    lab.git(&w, &["commit", "-q", "-m", "add secret"]);
    lab.ok(&w, &["land", "-m", "add secret"]);
    lab.settle();
    assert!(tree_files(&lab, &lab.repo(), MAIN).contains(&"secret.env".to_string()));

    // Ensure aigit-index exists and holds secret.env.
    lab.set_line(&w, "f.txt", 2, "two");
    let first = lab.ok(&w, &["publish"]);
    let v1 = first["published"].as_str().unwrap();
    assert!(tree_files(&lab, &w, v1).contains(&"secret.env".to_string()));

    // Ignore and untrack secret.env while keeping it on disk.
    lab.write(&w, ".gitignore", "secret.env\n");
    lab.git(&w, &["rm", "-q", "--cached", "secret.env"]);
    lab.git(&w, &["add", ".gitignore"]);
    lab.git(&w, &["commit", "-q", "-m", "ignore secret"]);
    assert!(w.join("secret.env").is_file());

    let second = lab.ok(&w, &["publish"]);
    let v2 = second["published"].as_str().unwrap();
    let v2_files = tree_files(&lab, &w, v2);
    assert!(
        !v2_files.contains(&"secret.env".to_string()),
        "published tree still contains newly ignored file: {v2_files:?}"
    );

    lab.ok(&w, &["land", "-m", "drop secret"]);
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(
        !main_files.contains(&"secret.env".to_string()),
        "main still contains newly ignored file: {main_files:?}"
    );
    assert!(main_files.contains(&".gitignore".to_string()));
    assert!(w.join("secret.env").is_file());
}

// 未提交但已发布进版本的文件，之后加进 .gitignore：后续发布/落地不再带上它，abandon 也不删磁盘文件。
#[test]
fn untracked_published_file_added_to_gitignore_is_dropped() {
    let lab = Lab::new("ignored-untracked");
    let w = lab.connect("w");
    lab.write(&w, "local.tmp", "scratch\n");
    let first = lab.ok(&w, &["publish"]);
    let v1 = first["published"].as_str().unwrap();
    assert!(tree_files(&lab, &w, v1).contains(&"local.tmp".to_string()));

    lab.write(&w, ".gitignore", "local.tmp\n");
    let second = lab.ok(&w, &["publish"]);
    let v2 = second["published"].as_str().unwrap();
    let v2_files = tree_files(&lab, &w, v2);
    assert!(
        !v2_files.contains(&"local.tmp".to_string()),
        "published tree still contains ignored untracked file: {v2_files:?}"
    );

    lab.ok(&w, &["land", "-m", "ignore local"]);
    lab.settle();
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(!main_files.contains(&"local.tmp".to_string()));
    assert!(w.join("local.tmp").is_file());

    // abandon must not delete a newly ignored local file either.
    let w2 = lab.connect("w2");
    lab.write(&w2, "scratch.tmp", "keep me\n");
    lab.ok(&w2, &["publish"]);
    lab.write(&w2, ".gitignore", "local.tmp\nscratch.tmp\n");
    lab.ok(&w2, &["abandon"]);
    assert!(w2.join("scratch.tmp").is_file());
    assert_eq!(lab.read(&w2, "scratch.tmp"), "keep me\n");
}

// 用 git add -f 加进去的（无论只暂存还是已提交）忽略文件，完整扫描后仍然保留。
#[test]
fn force_added_ignored_file_is_retained() {
    let lab = Lab::new("ignored-force-add");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "forced.log\ncommitted.log\n");
    lab.write(&w, "committed.log", "kept in head\n");
    lab.git(&w, &["add", ".gitignore"]);
    lab.git(&w, &["add", "-f", "committed.log"]);
    lab.git(&w, &["commit", "-q", "-m", "commit force-added file"]);

    lab.write(&w, "forced.log", "kept in index\n");
    lab.git(&w, &["add", "-f", "forced.log"]);

    let first = lab.ok(&w, &["publish"]);
    let v1 = first["published"].as_str().unwrap();
    let v1_files = tree_files(&lab, &w, v1);
    assert!(
        v1_files.contains(&"committed.log".to_string()),
        "{v1_files:?}"
    );
    assert!(v1_files.contains(&"forced.log".to_string()), "{v1_files:?}");

    // Trigger another full scan and land: both force-added files stay.
    lab.set_line(&w, "f.txt", 2, "two");
    let second = lab.ok(&w, &["publish"]);
    assert_eq!(second["snapshot"], "full");
    let v2 = second["published"].as_str().unwrap();
    let v2_files = tree_files(&lab, &w, v2);
    assert!(
        v2_files.contains(&"committed.log".to_string()),
        "{v2_files:?}"
    );
    assert!(v2_files.contains(&"forced.log".to_string()), "{v2_files:?}");

    lab.ok(&w, &["land", "-m", "keep forced"]);
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(main_files.contains(&"committed.log".to_string()));
    assert!(main_files.contains(&"forced.log".to_string()));
}

// 忽略文件清理只在完整扫描做，按路径发布不额外起 ls-files；500 文件全量扫描开销合理。
#[test]
fn ignored_cleanup_only_runs_on_full_scan_with_reasonable_overhead() {
    let lab = Lab::new("ignored-overhead");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "*.tmp\n");
    for i in 0..500 {
        lab.write(&w, &format!("many/f_{i:03}.txt"), "line\n");
    }
    lab.git(&w, &["add", "-A"]);
    lab.git(&w, &["commit", "-q", "-m", "seed 500 files"]);
    lab.ok(&w, &["land", "-m", "seed 500 files"]);
    lab.settle();

    // Warm aigit-index.
    lab.set_line(&w, "f.txt", 2, "warm");
    lab.ok(&w, &["publish"]);

    // Path scan on a single file must not run ls-files, update-index, or diff-tree (L2).
    lab.set_line(&w, "f.txt", 3, "path-edit");
    let path_gits = traced_gits(&lab, &w, "trace-path", &["publish", "--path", "f.txt"]);
    assert!(!path_gits.iter().any(|g| g == "ls-files"), "{path_gits:?}");
    assert!(
        !path_gits.iter().any(|g| g == "update-index"),
        "{path_gits:?}"
    );
    assert!(
        !path_gits.iter().any(|g| g == "diff-tree"),
        "single-file publish --path must not run diff-tree: {path_gits:?}"
    );

    // Full scan with no cached ignored files runs only one ls-files (no ls-tree/update-index)
    // and stays fast.
    lab.set_line(&w, "f.txt", 4, "full-edit");
    let start = Instant::now();
    let full_gits = traced_gits(&lab, &w, "trace-full", &["publish"]);
    let elapsed = start.elapsed();
    let ls_files_count = full_gits
        .iter()
        .filter(|g| g.as_str() == "ls-files")
        .count();
    assert_eq!(ls_files_count, 1, "{full_gits:?}");
    assert!(!full_gits.iter().any(|g| g == "ls-tree"), "{full_gits:?}");
    assert!(
        !full_gits.iter().any(|g| g == "update-index"),
        "{full_gits:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "full publish took too long: {elapsed:?}"
    );
}

// 仓库里有已跟踪的被忽略文件（且不在真实索引里）时，内置 git 库下全量扫描不启动 O(N) 的 ls-tree。
#[test]
fn tracked_ignored_candidate_check_avoids_ls_tree_with_library() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("ignored-no-lstree");
    let w = lab.connect("w");
    lab.write(&w, "local.tmp", "v1\n");
    lab.ok(&w, &["publish"]);
    lab.write(&w, ".gitignore", "local.tmp\n");
    let gits = traced_gits(&lab, &w, "trace-drop", &["publish"]);
    assert!(
        !gits.iter().any(|g| g == "ls-tree"),
        "HEAD lookup must use in-process gix tree lookup: {gits:?}"
    );
}

// 被忽略的已缓存文件名不是 UTF-8 时显式报 path 错误，不把 lossy 替换字符传给 update-index。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_ignored_filename_is_rejected_with_path_error() {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new("ignored-nonutf8");
    let w = lab.connect("w");
    let odd = std::ffi::OsStr::from_bytes(b"bad\xff.tmp");
    fs::write(w.join(odd), "x\n").unwrap();
    lab.write(&w, ".gitignore", "*.tmp\n");
    // Force-add into real index so aigit-index inherits it on first snapshot.
    let status = std::process::Command::new("git")
        .current_dir(&w)
        .args(["add", "-f"])
        .arg(odd)
        .status()
        .unwrap();
    assert!(status.success());
    let r = lab.run(&w, &["publish"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "path", "{}", r.out);
}

// 仓库里有已提交但命中 .gitignore 的文件时，完整扫描先用进程内 gix 查 HEAD 过滤，
// 全部命中 HEAD 时不再对真实索引起第二次 git ls-files。
#[test]
fn committed_ignored_files_skip_second_ls_files_with_library() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("ignored-head-first");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", "*.ignored\n");
    lab.write(&w, "kept.ignored", "tracked in head\n");
    lab.git(&w, &["add", ".gitignore"]);
    lab.git(&w, &["add", "-f", "kept.ignored"]);
    lab.git(&w, &["commit", "-q", "-m", "commit ignored file"]);
    lab.ok(&w, &["land", "-m", "commit ignored file"]);
    lab.settle();

    lab.set_line(&w, "f.txt", 2, "edit-1");
    lab.ok(&w, &["publish"]);

    lab.set_line(&w, "f.txt", 3, "edit-2");
    let gits = traced_gits(&lab, &w, "trace-head-first", &["publish"]);
    let ls_files_count = gits.iter().filter(|g| g.as_str() == "ls-files").count();
    assert_eq!(
        ls_files_count, 1,
        "committed ignored files must short-circuit before real-index ls-files: {gits:?}"
    );
    assert!(!gits.iter().any(|g| g == "ls-tree"), "{gits:?}");
}
