//! Post-commit hook on the branch `main`: replaying commits onto main,
//! conflicts, uncommitted/ignored blockers, skip conditions, preserving
//! existing hooks, `core.hooksPath`, repeated `init`, and branch-move races
//! (docs/core/main-branch.md; docs/core/acceptance.md #131-#138).
mod common;

use common::{Lab, MAIN, landed, mirror, parents, strings};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Run `git` inside `lab`, returning `(code, stdout, stderr)`.
fn git_full(lab: &Lab, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1");
    c.env("PATH", common::test_path([lab.root.join("bin")]));
    for k in [
        "AIGIT_NESTED",
        "AIGIT_TEST_PAUSE",
        "GIT_DIR",
        "GIT_INDEX_FILE",
    ] {
        c.env_remove(k);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_exec(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A repository where main (`refs/aigit/main`) is one landing ahead of branch `main`.
fn ahead_lab(name: &str) -> (Lab, String, String) {
    let lab = Lab::new(name);
    let start = lab.main();
    let w1 = lab.connect("w1");
    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();
    assert_eq!(lab.branch_main(), start);
    (lab, start, landing)
}

// 131. 主干没动过时，在 main 上提交不动这个提交；amend 也不被接回旧提交上面。
#[test]
fn no_divergence_leaves_commit_untouched() {
    let lab = Lab::new("mh-level");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 9, "nine");
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-am", "plain"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(err.trim().is_empty(), "unexpected stderr: {err}");
    let head = lab.branch_main();
    assert!(out.contains(&head[..7]), "{out} vs {head}");
    assert_ne!(lab.main(), head, "hook alone does not advance main ref");

    assert_eq!(mirror(&lab, &repo)["state"], "level");
    assert_eq!(lab.main(), head);

    let (code, out, err) = git_full(&lab, &repo, &["commit", "--amend", "-m", "amended"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let amended = lab.branch_main();
    assert!(out.contains(&amended[..7]), "{out} vs {amended}");
    lab.ok(&repo, &["status"]);
    assert_eq!(lab.main(), amended);
    let log = lab.git(&repo, &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["amended", "init"]);
}

// 132. 主干已在父提交之后前进且合得上：接到主干后面，保留作者/提交者/时间/说明，
//      更新索引和工作区，保留未提交（含已暂存和未暂存）修改；对齐后没有合并提交。
// 138(部分). `aigit --help` 不列出内部钩子子命令。
#[test]
fn clean_commit_is_rebased_onto_main_preserving_metadata_and_edits() {
    let lab = Lab::new("mh-clean");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    assert!(!lab.text(&repo, &["--help"]).contains("main-hook"));

    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "landed.txt", "from w1\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();
    assert_ne!(lab.branch_main(), landing);

    lab.write(&repo, "g.txt", "unstaged g\n");
    lab.write(&repo, "staged.txt", "staged only\n");
    lab.git(&repo, &["add", "staged.txt"]);
    lab.write(&repo, "untracked.txt", "untracked\n");

    lab.git(&repo, &["add", "f.txt"]);
    let msg = "标题行\n\n第一段正文。\n\n第二段正文。\n";
    let envs = [
        ("GIT_AUTHOR_NAME", "Alice"),
        ("GIT_AUTHOR_EMAIL", "alice@example.invalid"),
        ("GIT_AUTHOR_DATE", "1700000000 +0800"),
        ("GIT_COMMITTER_NAME", "Bob"),
        ("GIT_COMMITTER_EMAIL", "bob@example.invalid"),
        ("GIT_COMMITTER_DATE", "1700000100 -0500"),
    ];
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", msg, "--", "f.txt"], &envs);
    assert_eq!(code, 0, "{out} {err}");

    let rebased = lab.branch_main();
    assert!(!out.contains(&rebased[..7]), "{out} vs {rebased}");
    assert_eq!(parents(&lab, &rebased), [landing]);
    let meta = lab.git(
        &repo,
        &[
            "log",
            "-1",
            "--format=%an|%ae|%ad|%cn|%ce|%cd",
            "--date=raw",
            &rebased,
        ],
    );
    assert_eq!(
        meta,
        "Alice|alice@example.invalid|1700000000 +0800|Bob|bob@example.invalid|1700000100 -0500"
    );
    assert_eq!(
        lab.git(&repo, &["log", "-1", "--format=%B", &rebased]),
        msg.trim_end()
    );
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    assert_eq!(lab.read(&repo, "landed.txt"), "from w1\n");
    assert_eq!(lab.read(&repo, "g.txt"), "unstaged g\n");
    assert_eq!(lab.read(&repo, "staged.txt"), "staged only\n");
    assert_eq!(lab.read(&repo, "untracked.txt"), "untracked\n");
    assert_eq!(
        lab.status(&repo),
        " M g.txt\nA  staged.txt\n?? untracked.txt"
    );
    assert!(
        lab.git(&repo, &["reflog", "show", "-1", "--format=%gs", "main"])
            .contains("aigit")
    );

    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(lab.main(), rebased);
    assert_eq!(lab.branch_main(), rebased);
    assert_eq!(
        lab.git(&repo, &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
}

// 133. 和主干冲突：不动这个提交，在 stderr 说冲突文件并提示 git merge aigit/main；
//      解决后提交，两边对齐且主干上的落地记录还在。
#[test]
fn conflicting_commit_is_kept_and_settled_with_git_merge() {
    let lab = Lab::new("mh-conflict");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r), "{r}");
    let change = r["entry"]["change"].as_str().unwrap().to_string();
    lab.settle();
    let landing = lab.main();

    let (code, out, err) = git_full(&lab, &repo, &["commit", "-am", "conflict"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(err.contains("f.txt"), "{err}");
    assert!(err.contains("git merge aigit/main"), "{err}");
    let own = lab.branch_main();
    assert_eq!(parents(&lab, &own), [start]);
    assert_eq!(lab.main(), landing);

    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "conflict", "{m}");
    assert_eq!(strings(&m["paths"]), ["f.txt"]);

    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let before = lab.main();
    assert_ne!(before, landing);

    let (mcode, _) = lab.git_code(&repo, &["merge", "-q", "aigit/main"]);
    assert_ne!(mcode, 0);
    let fixed = common::LINES
        .replace("5\n", "both five\n")
        .replace("9\n", "nine\n");
    lab.write(&repo, "f.txt", &fixed);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-am", "settled"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let settled = lab.branch_main();
    assert_eq!(parents(&lab, &settled), [own, before]);

    assert_eq!(mirror(&lab, &w1)["state"], "level");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.main_line("f.txt", 5), "both five");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["landed"][0]["main"], landing.as_str(), "{shown}");
}

// 134. 被未提交的修改或被忽略的文件挡住：不算冲突，不动提交，照两边都动了处理，status 说明。
#[test]
fn uncommitted_edit_and_ignored_file_block_without_conflict() {
    let lab = Lab::new("mh-blocked");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 9, "dirty nine");
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();

    lab.write(&repo, "g.txt", "committed g\n");
    lab.git(&repo, &["add", "g.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "only g", "--", "g.txt"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(!err.contains("冲突"), "{err}");
    assert!(!err.contains("git merge aigit/main"), "{err}");
    let own = lab.branch_main();
    assert_eq!(parents(&lab, &own), [start]);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.line(&repo, "f.txt", 9), "dirty nine");

    let st = lab.ok(&w1, &["status"]);
    assert_eq!(parents(&lab, &lab.main()), [landing, own.clone()]);
    assert_eq!(lab.branch_main(), own);
    assert_eq!(st["mirror"]["state"], "blocked", "{st}");
    assert_eq!(st["mirror"]["dirty"], true, "{st}");
    assert_eq!(st["mirror"]["alarm"], false, "{st}");
    assert!(st["mirror"]["why"].as_str().unwrap_or("").contains("f.txt"));
    let text = lab.text(&w1, &["status"]);
    assert!(
        text.contains("主检出") && text.contains("有没提交的修改") && text.contains("aigit sync"),
        "{text}"
    );
    assert!(!text.contains("警报："), "{text}");

    let lab2 = Lab::new("mh-ignored");
    let repo2 = lab2.repo();
    lab2.write(&repo2, ".gitignore", "local.txt\n");
    lab2.git(&repo2, &["add", ".gitignore"]);
    lab2.git(&repo2, &["commit", "-q", "-m", "ignore"]);
    lab2.ok(&repo2, &["status"]);
    let w2 = lab2.connect("w2");
    let start2 = lab2.main();
    lab2.write(&repo2, "local.txt", "precious ignored\n");
    lab2.write(&w2, "local.txt", "landed\n");
    lab2.git(&w2, &["add", "-f", "local.txt"]);
    assert!(landed(&lab2.ok(&w2, &["land"])));
    lab2.settle();

    lab2.write(&repo2, "g.txt", "edit g\n");
    lab2.git(&repo2, &["add", "g.txt"]);
    let (code, out, err) = git_full(&lab2, &repo2, &["commit", "-m", "edit g"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(!err.contains("冲突"), "{err}");
    assert_eq!(lab2.read(&repo2, "local.txt"), "precious ignored\n");
    assert_eq!(parents(&lab2, &lab2.branch_main()), [start2]);
}

// 135(上). 不在 aigit.main 分支上、aigit.mainHook=false、AIGIT_NESTED、commit.gpgsign=true 不动提交。
#[test]
fn skip_when_off_main_disabled_nested_or_gpgsign() {
    let (lab, start, _) = ahead_lab("mh-skip-branch");
    let repo = lab.repo();
    lab.git(&repo, &["switch", "-q", "-c", "other"]);
    lab.write(&repo, "other.txt", "o\n");
    lab.git(&repo, &["add", "other.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "on other"]);
    assert_eq!(
        parents(&lab, &lab.git(&repo, &["rev-parse", "HEAD"])),
        [start.as_str()]
    );
    lab.git(&repo, &["checkout", "-q", "--detach", &start]);
    lab.write(&repo, "det.txt", "d\n");
    lab.git(&repo, &["add", "det.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "detached"]);
    assert_eq!(
        parents(&lab, &lab.git(&repo, &["rev-parse", "HEAD"])),
        [start]
    );

    let (lab, start, _) = ahead_lab("mh-skip-off");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.write(&repo, "a.txt", "a\n");
    lab.git(&repo, &["add", "a.txt"]);
    assert_eq!(git_full(&lab, &repo, &["commit", "-m", "off"], &[]).0, 0);
    assert_eq!(parents(&lab, &lab.branch_main()), [start]);

    let (lab, start, _) = ahead_lab("mh-skip-nested");
    let repo = lab.repo();
    lab.write(&repo, "a.txt", "a\n");
    lab.git(&repo, &["add", "a.txt"]);
    let (c, o, e) = git_full(
        &lab,
        &repo,
        &["commit", "-m", "nested"],
        &[("AIGIT_NESTED", "1")],
    );
    assert_eq!(c, 0, "{o} {e}");
    assert_eq!(parents(&lab, &lab.branch_main()), [start.as_str()]);
    let r = lab.run(&repo, &["main-hook"], &[("AIGIT_NESTED", "1")], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.is_empty(), "{}", r.err);
    assert_eq!(parents(&lab, &lab.branch_main()), [start]);

    let (lab, start, _) = ahead_lab("mh-skip-gpg");
    let repo = lab.repo();
    lab.git(&repo, &["config", "commit.gpgsign", "true"]);
    lab.write(&repo, "a.txt", "a\n");
    lab.git(&repo, &["add", "a.txt"]);
    let (c, o, e) = git_full(&lab, &repo, &["commit", "--no-gpg-sign", "-m", "gpg"], &[]);
    assert_eq!(c, 0, "{o} {e}");
    assert_eq!(parents(&lab, &lab.branch_main()), [start]);
}

// 135(下). 正在 cherry-pick、rebase、merge 时不动提交。
#[test]
fn skip_during_cherry_pick_rebase_and_merge() {
    let (lab, start, _) = ahead_lab("mh-skip-cp");
    let repo = lab.repo();
    lab.git(&repo, &["switch", "-q", "-c", "side"]);
    lab.write(&repo, "cp.txt", "cp\n");
    lab.git(&repo, &["add", "cp.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "side"]);
    let cp = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["switch", "-q", "main"]);
    let (c, o, e) = git_full(&lab, &repo, &["cherry-pick", &cp], &[]);
    assert_eq!(c, 0, "{o} {e}");
    assert_eq!(parents(&lab, &lab.branch_main()), [start]);

    let (lab, start, _) = ahead_lab("mh-skip-rebase");
    let repo = lab.repo();
    lab.write(&repo, "r.txt", "r\n");
    lab.git(&repo, &["add", "r.txt"]);
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.git(&repo, &["commit", "-q", "-m", "r"]);
    lab.git(&repo, &["config", "--unset", "aigit.mainHook"]);
    let (c, o, e) = git_full(&lab, &repo, &["rebase", "-f", &start], &[]);
    assert_eq!(c, 0, "{o} {e}");
    assert_eq!(parents(&lab, &lab.branch_main()), [start]);

    let (lab, start, _) = ahead_lab("mh-skip-merge");
    let repo = lab.repo();
    lab.git(&repo, &["switch", "-q", "-c", "side", &start]);
    lab.write(&repo, "g.txt", "side g\n");
    lab.git(&repo, &["commit", "-q", "-am", "side g"]);
    let side = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["switch", "-q", "main"]);
    lab.write(&repo, "g.txt", "main g\n");
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.git(&repo, &["commit", "-q", "-am", "main g"]);
    let first = lab.branch_main();
    lab.git(&repo, &["config", "--unset", "aigit.mainHook"]);
    assert_ne!(lab.git_code(&repo, &["merge", "-q", "side"]).0, 0);
    lab.write(&repo, "g.txt", "both g\n");
    let (c, o, e) = git_full(&lab, &repo, &["commit", "-am", "merged side"], &[]);
    assert_eq!(c, 0, "{o} {e}");
    assert_eq!(parents(&lab, &lab.branch_main()), [first, side]);
}

// 136. 原来已有 post-commit：先照常运行原来的再做这一步；对已有中心再跑 init 能补装，
//      装过的不重复装。
#[test]
fn existing_post_commit_hook_is_preserved_and_init_is_idempotent() {
    let lab = Lab::empty("mh-orig");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", common::LINES);
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);

    let log_file = lab.root.join("orig-hook.log");
    let hook_path = repo.join(".git/hooks/post-commit");
    write_exec(
        &hook_path,
        &format!(
            "#!/bin/sh\ngit rev-parse HEAD >> '{}'\n",
            log_file.display()
        ),
    );

    let r1 = lab.ok(&repo, &["init"]);
    assert_eq!(r1["main_hook"]["state"], "installed", "{r1}");
    assert_eq!(r1["main_hook"]["orig"], "post-commit.aigit-orig", "{r1}");
    assert!(repo.join(".git/hooks/post-commit.aigit-orig").is_file());

    let snapshot = fs::read_to_string(&hook_path).unwrap();
    let r2 = lab.ok(&repo, &["init"]);
    assert_eq!(r2["main_hook"]["state"], "existing", "{r2}");
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), snapshot);

    lab.no_follow();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();

    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "own"], &[]);
    assert_eq!(code, 0, "{out} {err}");

    let logged: Vec<String> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let rebased = lab.branch_main();
    assert_eq!(logged.len(), 1, "original hook ran once: {logged:?}");
    assert_ne!(logged[0], rebased, "original hook ran before rebase");
    assert_eq!(parents(&lab, &rebased), [landing]);

    fs::remove_file(&hook_path).unwrap();
    fs::remove_file(repo.join(".git/hooks/post-commit.aigit-orig")).unwrap();
    let r3 = lab.ok(&repo, &["init"]);
    assert_eq!(r3["main_hook"]["state"], "installed", "{r3}");
    assert!(hook_path.is_file());

    // Outdated pure-aigit hook is upgraded on re-init; a chained hook is left alone.
    let current = fs::read_to_string(&hook_path).unwrap();
    fs::write(
        &hook_path,
        "#!/bin/sh\n# aigit-main-hook\n# old version\nexit 0\n",
    )
    .unwrap();
    let r4 = lab.ok(&repo, &["init"]);
    assert_eq!(r4["main_hook"]["state"], "upgraded", "{r4}");
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), current);

    let chained =
        "#!/bin/sh\n# aigit-main-hook\norig=\"$hook_dir/\"post-commit.aigit-orig\nexit 0\n";
    fs::write(&hook_path, chained).unwrap();
    let r5 = lab.ok(&repo, &["init"]);
    assert_eq!(r5["main_hook"]["state"], "existing", "{r5}");
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), chained);
}

// 137. 设了 core.hooksPath 的仓库不装钩子，不改那个目录里的文件，init 和 status 都说明原因。
#[test]
fn core_hooks_path_skips_installation_and_reports_why() {
    let lab = Lab::empty("mh-hookspath");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", common::LINES);
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);

    let custom = lab.root.join("custom-hooks");
    fs::create_dir_all(&custom).unwrap();
    lab.write(&custom, "keep.txt", "untouched\n");
    lab.git(
        &repo,
        &["config", "core.hooksPath", custom.to_str().unwrap()],
    );

    assert!(lab.text(&repo, &["init"]).contains("core.hooksPath"));
    assert!(!repo.join(".git/hooks/post-commit").exists());
    assert!(!custom.join("post-commit").exists());
    assert_eq!(lab.read(&custom, "keep.txt"), "untouched\n");

    let init_json = lab.ok(&repo, &["init"]);
    assert_eq!(init_json["main_hook"]["state"], "skipped", "{init_json}");
    assert_eq!(
        init_json["main_hook"]["hooks_path"],
        custom.to_str().unwrap()
    );

    let st = lab.ok(&repo, &["status"]);
    assert_eq!(st["main_hook"]["state"], "skipped", "{st}");
    assert_eq!(st["main_hook"]["hooks_path"], custom.to_str().unwrap());
    assert!(lab.text(&repo, &["status"]).contains("core.hooksPath"));

    lab.git(&repo, &["config", "--unset", "core.hooksPath"]);
    assert_eq!(lab.ok(&repo, &["init"])["main_hook"]["state"], "installed");
    assert!(repo.join(".git/hooks/post-commit").is_file());
    assert!(lab.ok(&repo, &["status"])["main_hook"].is_null());
}

// 138(上). 移动分支前分支被人动过则不盖掉；钩子出错时不让 git commit 失败。
#[test]
fn branch_moved_meanwhile_and_hook_error_do_not_fail_commit() {
    let (lab, _, _) = ahead_lab("mh-race");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("main_hook_move={}", gate.display());
    let external = std::thread::scope(|s| {
        let committing = s.spawn(|| {
            git_full(
                &lab,
                &repo,
                &["commit", "-m", "own"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
            )
        });
        lab.wait_until("main-hook pause", || {
            gate.join("reached").exists() || committing.is_finished()
        });
        let orig = lab.branch_main();
        let tree = lab.git(&repo, &["rev-parse", &format!("{orig}^{{tree}}")]);
        let ext = lab.git(
            &repo,
            &["commit-tree", &tree, "-p", &orig, "-m", "external"],
        );
        lab.git(&repo, &["update-ref", "refs/heads/main", &ext, &orig]);
        fs::write(gate.join("go"), "").unwrap();
        let (code, out, err) = committing.join().unwrap();
        assert_eq!(code, 0, "{out} {err}");
        assert!(err.contains("中途被别的程序移动"), "{err}");
        ext
    });
    assert_eq!(lab.branch_main(), external);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2", "rolled back cleanly");

    let (lab2, _, _) = ahead_lab("mh-err");
    let repo2 = lab2.repo();
    lab2.write(&repo2, "own.txt", "own\n");
    lab2.git(&repo2, &["add", "own.txt"]);
    let gate2 = lab2.root.join("gate2");
    fs::create_dir_all(&gate2).unwrap();
    let pause2 = format!("main_hook_move={}", gate2.display());
    let lock = repo2.join(".git/refs/heads/main.lock");
    std::thread::scope(|s| {
        let committing = s.spawn(|| {
            git_full(
                &lab2,
                &repo2,
                &["commit", "-m", "own"],
                &[("AIGIT_TEST_PAUSE", pause2.as_str())],
            )
        });
        lab2.wait_until("main-hook pause", || {
            gate2.join("reached").exists() || committing.is_finished()
        });
        fs::write(&lock, "").unwrap();
        fs::write(gate2.join("go"), "").unwrap();
        let (code, out, err) = committing.join().unwrap();
        assert_eq!(code, 0, "git commit succeeded: {out} {err}");
        assert!(err.contains("aigit:"), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    });
    fs::remove_file(&lock).unwrap();
}

// 138(下). 检出 main 的 linked worktree 共用同一份钩子。
#[test]
fn linked_worktree_on_main_shares_the_hook() {
    let (lab, _, landing) = ahead_lab("mh-linked");
    let repo = lab.repo();
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    let wt = lab.root.join("wt-main");
    lab.git(
        &repo,
        &["worktree", "add", "-q", wt.to_str().unwrap(), "main"],
    );
    lab.write(&wt, "from-wt.txt", "wt\n");
    lab.git(&wt, &["add", "from-wt.txt"]);
    let (code, out, err) = git_full(&lab, &wt, &["commit", "-m", "in linked wt"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(parents(&lab, &lab.branch_main()), [landing]);
    assert_eq!(lab.line(&wt, "f.txt", 2), "two");
    assert_eq!(lab.status(&wt), "");
}

// 连续两次 git 提交中间夹着新落地（中间没跑 aigit 命令）：两笔提交都顺序接到最新主干后面。
#[test]
fn consecutive_commits_with_interleaved_landings_both_rebase() {
    let (lab, _, m1) = ahead_lab("mh-consec");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    lab.write(&repo, "c1.txt", "c1\n");
    lab.git(&repo, &["add", "c1.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "c1"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let c1_rebased = lab.branch_main();
    assert_eq!(parents(&lab, &c1_rebased), [m1.as_str()]);

    // Simulate another landing M2 arriving on refs/aigit/main (parent=M1) before
    // any aigit command runs mirror::align to take C1' into refs/aigit/main.
    lab.write(&w2, "m2.txt", "m2\n");
    lab.git(&w2, &["add", "m2.txt"]);
    let m2_tree = lab.git(&w2, &["write-tree"]);
    let m2 = lab.git(&repo, &["commit-tree", &m2_tree, "-p", &m1, "-m", "m2"]);
    lab.git(&repo, &["update-ref", MAIN, &m2, &m1]);
    assert_eq!(lab.main(), m2);

    // Second consecutive commit on main should replay both c1 and c2 onto M2.
    lab.write(&repo, "c2.txt", "c2\n");
    lab.git(&repo, &["add", "c2.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "c2"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let c2_rebased = lab.branch_main();
    let c1_parent = parents(&lab, &c2_rebased);
    assert_eq!(c1_parent.len(), 1);
    assert_eq!(parents(&lab, &c1_parent[0]), [m2.as_str()]);
    assert_eq!(lab.read(&repo, "m2.txt"), "m2\n");
    assert_eq!(lab.read(&repo, "c1.txt"), "c1\n");
    assert_eq!(lab.read(&repo, "c2.txt"), "c2\n");
    assert_eq!(lab.status(&repo), "");
}

// 带非 UTF-8 commitEncoding（如 ISO-8859-1）的提交变基后保留编码头和原始消息字节。
#[test]
fn non_utf8_encoding_commit_is_rebased_preserving_raw_bytes() {
    let (lab, _, landing) = ahead_lab("mh-encoding");
    let repo = lab.repo();
    lab.write(&repo, "enc.txt", "enc\n");
    lab.git(&repo, &["add", "enc.txt"]);
    let msg_file = lab.root.join("latin1.msg");
    // Latin-1 "café\n" = b"caf\xe9\n" (invalid UTF-8).
    fs::write(&msg_file, b"caf\xe9\n").unwrap();
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &[
            "-c",
            "i18n.commitEncoding=ISO-8859-1",
            "commit",
            "-F",
            msg_file.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "{out} {err}");
    let rebased = lab.branch_main();
    assert_eq!(parents(&lab, &rebased), [landing.as_str()]);

    let raw = Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "commit", &rebased])
        .output()
        .unwrap()
        .stdout;
    assert!(
        raw.windows(b"encoding ISO-8859-1".len())
            .any(|w| w == b"encoding ISO-8859-1"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
    assert!(
        raw.ends_with(b"\n\ncaf\xe9\n"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
}

// main-hook 在 read-tree 之后、update-ref 之前崩溃：留下恢复日志，下一条 aigit 命令自动补完分支移动。
#[test]
fn main_hook_crash_before_update_ref_recovers_on_next_command() {
    let (lab, _, landing) = ahead_lab("mh-crash");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &["commit", "-m", "own"],
        &[("AIGIT_FAILPOINT", "main_hook_before_ref")],
    );
    assert_eq!(code, 0, "{out} {err}");
    assert!(lab.data().join("mainhook.json").is_file());
    let unmoved = lab.branch_main();
    assert_ne!(parents(&lab, &unmoved), [landing.as_str()]);

    // Running aigit in any worktree finishes the branch move and clears the journal.
    let w2 = lab.connect("w2");
    lab.ok(&w2, &["status"]);
    assert!(!lab.data().join("mainhook.json").exists());
    let recovered = lab.branch_main();
    assert_eq!(parents(&lab, &recovered), [landing.as_str()]);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "own.txt"), "own\n");
    assert_eq!(lab.status(&repo), "");
}
