//! Force-tracked ignored files (`git add -f`) in a workdir that already has
//! a private `aigit-index`: add direction follows the user's real index across
//! full scans (`publish`/`sync`/`land`) and `publish --path`, with zero extra
//! git processes in steady state when the real index has not changed.
mod common;

use common::{Lab, MAIN};
use std::fs;
use std::path::{Path, PathBuf};

fn tree_files(lab: &Lab, dir: &Path, commit: &str) -> Vec<String> {
    let out = lab
        .command("git", dir)
        .args(["ls-tree", "-r", "--name-only", "-z", commit])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8(p.to_vec()).unwrap())
        .collect()
}

fn show_file(lab: &Lab, dir: &Path, commit: &str, path: &str) -> String {
    lab.git(dir, &["show", &format!("{commit}:{path}")])
}

/// Connect `w1`, seed `.gitignore` and a landed normal file so `aigit-index`
/// already exists before the test runs `git add -f`.
fn setup_landed_workdir(name: &str) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    let w = lab.connect("w1");
    lab.write(&w, ".gitignore", "ignored_dir/\n*.secret\ntarget/\n");
    lab.write(&w, "normal.txt", "v1\n");
    lab.git(&w, &["add", ".gitignore", "normal.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "seed gitignore and normal"]);
    lab.ok(&w, &["land", "-m", "seed"]);
    lab.settle();
    let gitdir = PathBuf::from(lab.git(&w, &["rev-parse", "--absolute-git-dir"]));
    assert!(
        gitdir.join("aigit-index").is_file(),
        "setup must leave an existing private aigit-index"
    );
    (lab, w)
}

fn traced_gits(lab: &Lab, dir: &Path, name: &str, args: &[&str]) -> Vec<String> {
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
            let mut words = argv.iter().skip(1);
            while let Some(word) = words.next() {
                if *word == "-C" || *word == "-c" || *word == "--git-dir" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push((
                        event["time"].as_str().unwrap_or("").to_string(),
                        word.to_string(),
                    ));
                    break;
                }
            }
        }
    }
    gits.sort();
    gits.into_iter().map(|(_, cmd)| cmd).collect()
}

// 1. 已落地过的目录，git add -f 被忽略目录下的新文件并提交，aigit land 把它落到主干。
#[test]
fn committed_force_added_ignored_file_lands_after_existing_private_index() {
    let (lab, w) = setup_landed_workdir("force-add-committed-land");
    lab.write(&w, "ignored_dir/forced.txt", "secret payload\n");
    lab.git(&w, &["add", "-f", "ignored_dir/forced.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "force track ignored file"]);

    let landed = lab.ok(&w, &["land", "-m", "land forced"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(
        main_files.contains(&"ignored_dir/forced.txt".to_string()),
        "main missing force-added file: {main_files:?}"
    );
    assert_eq!(
        show_file(&lab, &lab.repo(), MAIN, "ignored_dir/forced.txt"),
        "secret payload"
    );
}

// 2. 同时改了普通文件：两个都落，不会悄悄漏掉强制加的被忽略文件。
#[test]
fn force_added_ignored_file_and_normal_edit_both_land() {
    let (lab, w) = setup_landed_workdir("force-add-with-normal");
    lab.write(&w, "ignored_dir/forced.txt", "alongside normal\n");
    lab.git(&w, &["add", "-f", "ignored_dir/forced.txt"]);
    lab.write(&w, "normal.txt", "v2\n");
    lab.git(&w, &["add", "normal.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "both normal and forced"]);

    let landed = lab.ok(&w, &["land", "-m", "land both"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(
        main_files.contains(&"ignored_dir/forced.txt".to_string()),
        "{main_files:?}"
    );
    assert_eq!(
        show_file(&lab, &lab.repo(), MAIN, "ignored_dir/forced.txt"),
        "alongside normal"
    );
    assert_eq!(show_file(&lab, &lab.repo(), MAIN, "normal.txt"), "v2");
}

// 3. 只 git add -f 没提交：也会带入版本和主干。
#[test]
fn staged_only_force_added_ignored_file_is_included() {
    let (lab, w) = setup_landed_workdir("force-add-staged-only");
    lab.write(&w, "foo.secret", "staged secret\n");
    lab.git(&w, &["add", "-f", "foo.secret"]);

    let pub1 = lab.ok(&w, &["publish"]);
    let v1 = pub1["published"].as_str().unwrap();
    assert!(
        tree_files(&lab, &w, v1).contains(&"foo.secret".to_string()),
        "{pub1}"
    );

    let landed = lab.ok(&w, &["land", "-m", "land staged secret"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    assert_eq!(
        show_file(&lab, &lab.repo(), MAIN, "foo.secret"),
        "staged secret"
    );
}

// 4. publish --path：强制跟踪的被忽略文件（无论是否已有信任索引）记进版本；
//    没跟踪的被忽略文件（例如 target/ 下产物）绝不带入。
#[test]
fn publish_path_includes_force_tracked_and_skips_untracked_ignored_files() {
    let (lab, w) = setup_landed_workdir("force-add-publish-path");

    // 4a. 未在真实索引跟踪的被忽略文件，publish --path 不带入。
    lab.write(&w, "target/debug/out.bin", "build artifact\n");
    let skipped = lab.ok(&w, &["publish", "--path", "target/debug/out.bin"]);
    assert!(skipped["published"].is_null(), "{skipped}");

    // 4b. 刚落地完（尚无信任索引）时强制跟踪新文件，publish --path 记进版本且不带入 target/。
    lab.write(&w, "ignored_dir/first.txt", "first forced\n");
    lab.git(&w, &["add", "-f", "ignored_dir/first.txt"]);
    let p1 = lab.ok(&w, &["publish", "--path", "ignored_dir/first.txt"]);
    let v1 = p1["published"].as_str().unwrap();
    let files1 = tree_files(&lab, &w, v1);
    assert!(
        files1.contains(&"ignored_dir/first.txt".to_string()),
        "{files1:?}"
    );
    assert!(
        !files1.iter().any(|f| f.starts_with("target/")),
        "untracked ignored target/ must not enter version: {files1:?}"
    );

    // 4c. 已有信任索引时再 git add -f 第二个被忽略文件（未提交），publish --path 走快路径纳入，
    //     且后续全扫/落地不会漏掉它；同时对未跟踪的被忽略文件依然不带入。
    lab.write(&w, "ignored_dir/second.txt", "second forced\n");
    lab.git(&w, &["add", "-f", "ignored_dir/second.txt"]);
    lab.write(&w, "ignored_dir/untracked.txt", "must stay out\n");
    let p2 = lab.ok(&w, &["publish", "--path", "ignored_dir/second.txt"]);
    assert_eq!(p2["snapshot"], "paths", "{p2}");
    let v2 = p2["published"].as_str().unwrap();
    let files2 = tree_files(&lab, &w, v2);
    assert!(
        files2.contains(&"ignored_dir/second.txt".to_string()),
        "{files2:?}"
    );
    assert!(
        !files2.contains(&"ignored_dir/untracked.txt".to_string()),
        "{files2:?}"
    );

    // Untracked ignored file with trusted index also stays excluded.
    let p3 = lab.ok(&w, &["publish", "--path", "ignored_dir/untracked.txt"]);
    assert!(p3["published"].is_null(), "{p3}");

    // Subsequent land (full scan) keeps both force-tracked files and excludes untracked ones.
    let landed = lab.ok(&w, &["land", "-m", "land path forced"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    assert!(main_files.contains(&"ignored_dir/first.txt".to_string()));
    assert!(main_files.contains(&"ignored_dir/second.txt".to_string()));
    assert!(!main_files.contains(&"ignored_dir/untracked.txt".to_string()));
    assert!(!main_files.iter().any(|f| f.starts_with("target/")));
}

// 5. 带进去之后再改这个文件，后续 publish（全扫和 --path）照常跟。
#[test]
fn subsequent_edits_to_force_tracked_ignored_file_follow_full_and_path_publish() {
    let (lab, w) = setup_landed_workdir("force-add-follow-edits");
    lab.write(&w, "ignored_dir/tracked.txt", "v1\n");
    lab.git(&w, &["add", "-f", "ignored_dir/tracked.txt"]);

    let p1 = lab.ok(&w, &["publish"]);
    let v1 = p1["published"].as_str().unwrap();
    assert_eq!(show_file(&lab, &w, v1, "ignored_dir/tracked.txt"), "v1");

    // Edit and publish via --path (trusted fast path).
    lab.write(&w, "ignored_dir/tracked.txt", "v2-path\n");
    let p2 = lab.ok(&w, &["publish", "--path", "ignored_dir/tracked.txt"]);
    assert_eq!(p2["snapshot"], "paths", "{p2}");
    let v2 = p2["published"].as_str().unwrap();
    assert_eq!(
        show_file(&lab, &w, v2, "ignored_dir/tracked.txt"),
        "v2-path"
    );

    // Edit and publish via full scan.
    lab.write(&w, "ignored_dir/tracked.txt", "v3-full\n");
    let p3 = lab.ok(&w, &["publish"]);
    assert_eq!(p3["snapshot"], "full", "{p3}");
    let v3 = p3["published"].as_str().unwrap();
    assert_eq!(
        show_file(&lab, &w, v3, "ignored_dir/tracked.txt"),
        "v3-full"
    );

    // Land, then edit again and publish via both --path and full scan.
    lab.ok(&w, &["land", "-m", "land v3"]);
    lab.write(&w, "ignored_dir/tracked.txt", "v4-after-land\n");
    let p4 = lab.ok(&w, &["publish"]);
    let v4 = p4["published"].as_str().unwrap();
    assert_eq!(
        show_file(&lab, &w, v4, "ignored_dir/tracked.txt"),
        "v4-after-land"
    );

    lab.write(&w, "ignored_dir/tracked.txt", "v5-path-after-land\n");
    let p5 = lab.ok(&w, &["publish", "--path", "ignored_dir/tracked.txt"]);
    assert_eq!(p5["snapshot"], "paths", "{p5}");
    let v5 = p5["published"].as_str().unwrap();
    assert_eq!(
        show_file(&lab, &w, v5, "ignored_dir/tracked.txt"),
        "v5-path-after-land"
    );
}

// 6. 文件名含空格、中文以及前导冒号（literal pathspec）。
#[test]
fn force_added_ignored_paths_with_spaces_chinese_and_colon() {
    let (lab, w) = setup_landed_workdir("force-add-unicode-spaces");
    let paths = [
        "ignored_dir/中文 名称.txt",
        "ignored_dir/子 目录/带空格 文件.secret",
        ":(glob)weird name.secret",
    ];
    for p in paths {
        lab.write(&w, p, &format!("body:{p}\n"));
    }
    lab.git(
        &w,
        &[
            "--literal-pathspecs",
            "add",
            "-f",
            "--",
            paths[0],
            paths[1],
            paths[2],
        ],
    );

    let landed = lab.ok(&w, &["land", "-m", "land unicode spaces"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let main_files = tree_files(&lab, &lab.repo(), MAIN);
    for p in paths {
        assert!(
            main_files.contains(&p.to_string()),
            "missing {p}: {main_files:?}"
        );
        assert_eq!(show_file(&lab, &lab.repo(), MAIN, p), format!("body:{p}"));
    }

    // Subsequent edit with spaces + Chinese via --path also works.
    lab.write(&w, paths[0], "updated 中文\n");
    lab.ok(&w, &["publish"]);
    lab.write(&w, paths[0], "updated 中文 v2\n");
    let p_path = lab.ok(&w, &["publish", "--path", paths[0]]);
    assert_eq!(p_path["snapshot"], "paths", "{p_path}");
    let v = p_path["published"].as_str().unwrap();
    assert_eq!(show_file(&lab, &w, v, paths[0]), "updated 中文 v2");
}

// 7. 真实索引没变时，第二次 publish（全扫与 --path）不多起 git 进程。
#[test]
fn steady_state_publish_starts_no_extra_git_when_real_index_unchanged() {
    let (lab, w) = setup_landed_workdir("force-add-steady-procs");

    // Warm up one full publish after land so `real_index_stamp` matches `<gitdir>/index`.
    lab.write(&w, "normal.txt", "warm\n");
    lab.ok(&w, &["publish"]);

    // Steady-state full publish: real index unchanged -> only 1 ls-files (for drop_newly_ignored)
    // and 1 add (no second ls-files against real index, no extra git add -f).
    lab.write(&w, "normal.txt", "steady-full-1\n");
    let full1 = traced_gits(&lab, &w, "trace-full-1", &["publish"]);
    lab.write(&w, "normal.txt", "steady-full-2\n");
    let full2 = traced_gits(&lab, &w, "trace-full-2", &["publish"]);
    assert_eq!(full1, full2, "steady full publish git invocations drifted");
    assert_eq!(
        full2.iter().filter(|g| g.as_str() == "ls-files").count(),
        1,
        "steady full publish must run only 1 ls-files: {full2:?}"
    );
    assert_eq!(
        full2.iter().filter(|g| g.as_str() == "add").count(),
        1,
        "steady full publish must run only 1 add: {full2:?}"
    );
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(
            full2,
            vec!["add", "ls-files"],
            "with-lib steady full publish must only run add + ls-files: {full2:?}"
        );
        // Steady-state single-file publish --path starts 0 git processes.
        lab.write(&w, "normal.txt", "steady-path\n");
        let path_gits = traced_gits(&lab, &w, "trace-path", &["publish", "--path", "normal.txt"]);
        assert!(
            path_gits.is_empty(),
            "with-lib steady publish --path must start 0 git processes: {path_gits:?}"
        );
    }

    // Even after committing a force-added ignored file and warming once, steady full publish
    // with library still runs only 1 ls-files (real index unchanged + HEAD short-circuit).
    lab.write(&w, "ignored_dir/kept.txt", "kept\n");
    lab.git(&w, &["add", "-f", "ignored_dir/kept.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "commit kept"]);
    lab.write(&w, "normal.txt", "after-force-1\n");
    lab.ok(&w, &["publish"]);

    lab.write(&w, "normal.txt", "after-force-2\n");
    let after_force = traced_gits(&lab, &w, "trace-after-force", &["publish"]);
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(
            after_force,
            vec!["add", "ls-files"],
            "steady full publish after force-add commit must stay at add + ls-files: {after_force:?}"
        );
    } else {
        assert_eq!(
            after_force
                .iter()
                .filter(|g| g.as_str() == "ls-files")
                .count(),
            1,
            "NO_LIB steady full publish after force-add commit must run only 1 ls-files: {after_force:?}"
        );
    }
}

// 8. 边界情形：真实索引里有强制跟踪的被忽略路径但磁盘文件已删（不带入、不报错；重建后带入），
//    以及磁盘上被替换成普通目录（不会递归强制加入目录内未跟踪的被忽略文件）。
#[test]
fn missing_or_dir_replaced_force_added_path_is_handled_safely() {
    let (lab, w) = setup_landed_workdir("force-add-missing-and-dir");

    // 8a. Force-add then delete from worktree: skipped cleanly; recreating brings it in.
    lab.write(&w, "ignored_dir/ghost.txt", "v1\n");
    lab.git(&w, &["add", "-f", "ignored_dir/ghost.txt"]);
    fs::remove_file(w.join("ignored_dir/ghost.txt")).unwrap();

    lab.write(&w, "normal.txt", "normal-only\n");
    let p1 = lab.ok(&w, &["publish"]);
    let v1 = p1["published"].as_str().unwrap();
    assert!(!tree_files(&lab, &w, v1).contains(&"ignored_dir/ghost.txt".to_string()));

    // Recreate on disk without touching real index again: next full publish picks it up.
    lab.write(&w, "ignored_dir/ghost.txt", "reborn\n");
    let p2 = lab.ok(&w, &["publish"]);
    let v2 = p2["published"].as_str().unwrap();
    assert_eq!(show_file(&lab, &w, v2, "ignored_dir/ghost.txt"), "reborn");

    // 8b. Force-add file, then replace it on disk with a plain directory containing
    //     untracked ignored files: must not recursively force-add the directory contents.
    lab.write(&w, "ignored_dir/swap.txt", "was file\n");
    lab.git(&w, &["add", "-f", "ignored_dir/swap.txt"]);
    fs::remove_file(w.join("ignored_dir/swap.txt")).unwrap();
    lab.write(
        &w,
        "ignored_dir/swap.txt/leak.txt",
        "untracked inside dir\n",
    );

    lab.write(&w, "normal.txt", "normal-after-swap\n");
    let p3 = lab.ok(&w, &["publish"]);
    let v3 = p3["published"].as_str().unwrap();
    let files3 = tree_files(&lab, &w, v3);
    assert!(
        !files3.iter().any(|f| f.starts_with("ignored_dir/swap.txt")),
        "plain dir at force-added path must not pull in untracked children: {files3:?}"
    );
}

// 9. Unix 下：非 UTF-8 强制跟踪的被忽略文件在磁盘删除时不阻断 publish，存在时通过 NUL pathspec
//    正常送入索引并由内核按非 UTF-8 规则报 `path` 错误。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_force_added_ignored_path_uses_nul_pathspec_safely() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let (lab, w) = setup_landed_workdir("force-add-non-utf8");
    let odd = OsStr::from_bytes(b"bad\xff.secret");
    fs::write(w.join(odd), b"payload\n").unwrap();
    let st = lab
        .command("git", &w)
        .args(["add", "-f"])
        .arg(odd)
        .status()
        .unwrap();
    assert!(st.success());

    // Deleted on disk: real_index_deleted_raw skips it cleanly so normal publish succeeds.
    fs::remove_file(w.join(odd)).unwrap();
    lab.write(&w, "normal.txt", "v2\n");
    let ok = lab.ok(&w, &["publish"]);
    assert!(ok["published"].is_string(), "{ok}");

    // Present on disk: synced into private index via NUL pathspec, then rejected by kernel as `path`.
    fs::write(w.join(odd), b"payload\n").unwrap();
    let rej = lab.run(&w, &["publish"], &[], None);
    assert_eq!(rej.code, 1, "{} {}", rej.out, rej.err);
    assert_eq!(rej.json["error"], "path", "{}", rej.out);
}
