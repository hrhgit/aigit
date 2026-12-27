//! Guards and special branch states when aligning the branch `main` with main:
//! unchecked-out branch, rebase/merge midway, unrelated history, rewound main,
//! ignored files in the way, switching `aigit.main`, gone worktree, symbolic ref
//! (docs/core/main-branch.md; docs/core/acceptance/README.md #42, #43, #45, #48, #50, #57, #59, #60, #61, #83, #113).

use crate::common::{self, Lab, MAIN, landed, mirror, strings};
use serde_json::{Value, json};
use std::fs;

fn branch_note(lab: &Lab) -> Value {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).unwrap();
    let raw: String = db
        .query_row("SELECT value FROM state WHERE key='branch_note'", [], |r| {
            r.get(0)
        })
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

// main 分支没有被任何目录检出：只挪引用，从读到的位置挪。有目录在它上面 rebase 到一半：
// 不动，等它做完。
#[test]
fn a_branch_nobody_has_checked_out_is_moved_as_a_ref() {
    let lab = Lab::new("m-ref");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(
        lab.git(&repo, &["rev-parse", "HEAD"]),
        start,
        "the directory on another branch is left alone"
    );
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.status(&repo), "");
    let moved = lab.git(
        &repo,
        &["reflog", "show", "-1", "--format=%gs", "refs/heads/main"],
    );
    assert!(moved.starts_with("aigit"), "{moved}");

    // A rebase begun on the branch is off it until it is done.
    lab.git(&repo, &["switch", "-q", "main"]);
    let (code, _) = lab.git_code(&repo, &["rebase", "-q", "--exec", "false", "HEAD~1"]);
    assert_ne!(code, 0, "the rebase has stopped half way");
    assert_eq!(
        lab.branch(&repo),
        "",
        "and HEAD is off the branch meanwhile"
    );
    let held = lab.branch_main();
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), held);
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "blocked", "{m}");
    assert_eq!(m["alarm"], true, "{m}");
    assert!(m["why"].as_str().unwrap_or("").contains("rebase"), "{m}");
    // Done with, the next runner brings the branch forward.
    lab.git(&repo, &["rebase", "--abort"]);
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    assert_eq!(lab.status(&repo), "");
}

// A detached worktree reattaches after the runner picked a ref-only move.
#[test]
fn aborting_rebase_during_ref_only_follow_updates_the_checkout() {
    let lab = Lab::new("m-rebase-race");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let (code, _) = lab.git_code(&repo, &["rebase", "-q", "--exec", "false", "HEAD~1"]);
    assert_ne!(code, 0);
    assert_eq!(lab.branch(&repo), "");
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.quiet(&w2, &["land"])));

    let gate = lab.root.join("gate-ref-only");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_ref_only={}", gate.display());
    std::thread::scope(|scope| {
        let runner = scope.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        let release = common::ReleaseGate(&gate);
        lab.wait_until("runner selected ref-only follow", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["rebase", "--abort"]);
        drop(release);
        let result = runner.join().unwrap();
        assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    });
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    assert_eq!(lab.status(&repo), "");
}

// 两边没有共同的历史：不动，说一次。
#[test]
fn histories_with_nothing_in_common_are_left_apart() {
    let lab = Lab::new("m-unrelated");
    let (repo, w1) = (lab.repo(), lab.connect("w1"));
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let main = lab.main();
    // The branch is put on a commit that has no history at all.
    let tree = lab.git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let alone = lab.git(&repo, &["commit-tree", &tree, "-m", "alone"]);
    lab.git(&repo, &["update-ref", "refs/heads/main", &alone]);

    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "unrelated", "{m}");
    assert_eq!(m["alarm"], true, "{m}");
    assert_eq!(lab.main(), main);
    assert_eq!(lab.branch_main(), alone);
    lab.ok(&w1, &["status"]);
    let note = branch_note(&lab);
    assert_eq!(note["name"], "main", "{note}");
    assert_eq!(note["branch"], alone, "{note}");
    assert_eq!(note["main"], main, "{note}");
    assert_eq!(note["kind"], "unrelated", "{note}");
    assert_eq!(note["paths"], json!([]), "{note}");
}

// 有人直接把主干引用挪回去了：分支不跟着往回走（它只被往前带），说明原因。
#[test]
fn a_main_put_back_by_hand_does_not_take_the_branch_back() {
    let lab = Lab::new("m-back");
    let (repo, w1) = (lab.repo(), lab.connect("w1"));
    let start = lab.main();
    // On another branch here, so that only the ref would have to be moved.
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();
    assert_eq!(lab.branch_main(), landing);

    lab.git(&repo, &["update-ref", MAIN, &start]);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.main(), start);
    assert_eq!(
        lab.branch_main(),
        landing,
        "the branch only ever goes forward"
    );
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "apart", "{m}");
    let why = m["why"].as_str().unwrap_or("");
    assert!(why.contains("git reset --keep aigit/main"), "{m}");
}

// 那个目录里并入主干做到一半（冲突标记还没解）：就算 git 肯让它前进，也不在这时候挪它的 HEAD。
#[test]
fn a_directory_half_way_through_taking_main_in_is_left_alone() {
    let lab = Lab::new("m-midway");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let st = lab.ok(&repo, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);

    // What landed is taken back by another landing. Going forward would not
    // touch a single file now, so git would let the branch go.
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 5, "5");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let tree = |of: &str| lab.git(&repo, &["rev-parse", &format!("{of}^{{tree}}")]);
    assert_eq!(tree(MAIN), tree(&start));
    assert_eq!(
        lab.branch_main(),
        start,
        "not moved under a merge that is half done"
    );
    let m = mirror(&lab, &w1);
    assert!(m["why"].as_str().unwrap_or("").contains("做到一半"), "{m}");
}

// 检出 main 的目录里有个被 git 忽略的文件，落地的内容在同一个位置有了文件：git 平时会直接盖掉被忽略的
// 文件，带动分支时不让它盖。分支留在原地，说明原因；把文件挪走之后跟上。
#[test]
fn an_ignored_file_in_the_way_is_not_written_over() {
    let lab = Lab::new("m-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.write(&repo, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.on_main("local.txt"), "landed");
    assert_eq!(lab.read(&repo, "local.txt"), "kept here only\n");
    assert_eq!(lab.branch_main(), start);
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "blocked", "{m}");
    assert_eq!(m["alarm"], true, "{m}");
    assert!(m["why"].as_str().unwrap_or("").contains("local.txt"), "{m}");

    fs::rename(repo.join("local.txt"), lab.root.join("aside.txt")).unwrap();
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.read(&repo, "local.txt"), "landed\n");
}

// 把 aigit.main 改成另一个分支：给原来那个分支记下的位置不算数。新分支落后主干就被带上来，主干不往回退。
#[test]
fn naming_another_branch_does_not_take_main_back() {
    let lab = Lab::new("m-rename");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["branch", "feature"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let main = lab.main();
    lab.git(&repo, &["config", "aigit.main", "feature"]);
    lab.ok(&w1, &["status"]);
    lab.settle();
    assert_eq!(lab.main(), main, "main stays where it is");
    assert_eq!(lab.count("landed", None), 1);
    assert_eq!(
        lab.git(&repo, &["rev-parse", "feature"]),
        main,
        "the branch named now is brought to main"
    );
    let m = mirror(&lab, &w1);
    assert_eq!(m["branch"], "feature", "{m}");
    assert_eq!(m["state"], "level", "{m}");
}

// 83. 把 aigit.main 改成另一个分支：给原来那个分支记下的“被挡住了”不算在新分支头上，
//     哪怕两个分支在同一个提交上。新分支没人检出，下一条命令就把它带上来。
#[test]
fn what_held_one_branch_back_does_not_hold_another() {
    let lab = Lab::new("m-other");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.write(&repo, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start, "held back by the file in the way");

    lab.git(&repo, &["branch", "other", &start]);
    lab.git(&repo, &["config", "aigit.main", "other"]);
    // The command itself: nothing has been through the queue since.
    lab.ok(&w1, &["status"]);
    assert_eq!(
        lab.git(&repo, &["rev-parse", "refs/heads/other"]),
        lab.main(),
        "nothing holds this one"
    );
    assert_eq!(lab.read(&repo, "local.txt"), "kept here only\n");
    lab.settle();
}

// 83 续. 同样，给原来那个分支说过的“合不上”，对新分支要再说一次（事件里写的是新分支的名字）。
#[test]
fn what_was_told_of_one_branch_is_told_of_another() {
    let lab = Lab::new("m-other-apart");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();
    assert_eq!(mirror(&lab, &w1)["state"], "conflict");
    assert_eq!(branch_note(&lab)["name"], "main");
    assert_eq!(branch_note(&lab)["kind"], "conflict");

    lab.git(&repo, &["branch", "other", &own]);
    lab.git(&repo, &["config", "aigit.main", "other"]);
    let m = mirror(&lab, &w1);
    assert_eq!(m["branch"], "other", "{m}");
    assert_eq!(m["state"], "conflict", "{m}");
    assert_eq!(m["alarm"], true, "{m}");
    assert_eq!(branch_note(&lab)["name"], "other");
    assert_eq!(branch_note(&lab)["kind"], "conflict");
    lab.settle();
}

// 检出 main 的目录被直接删掉了（没有 git worktree prune）：git 还列着它，但它已经不在了。
// 分支当作没人检出，照样带上来。
#[test]
fn a_work_tree_that_is_gone_does_not_hold_the_branch_back() {
    let lab = Lab::new("m-gone");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["checkout", "-q", "--detach"]);
    let gone = lab.root.join("gone");
    let path = gone.to_str().unwrap();
    lab.git(&repo, &["worktree", "add", "-q", path, "main"]);
    fs::remove_dir_all(&gone).unwrap();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(mirror(&lab, &w1)["state"], "level");
}

// 配置的分支是个指向别处的符号引用：不当成“没有这个分支”悄悄过去。每条命令在标准错误里说，
// status 里也说；命令自己的事照常做完，两个名字都不动。
#[test]
fn a_branch_that_points_elsewhere_is_said_to_be_one() {
    let lab = Lab::new("m-symbolic");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["checkout", "-q", "-b", "other"]);
    lab.git(
        &repo,
        &["symbolic-ref", "refs/heads/main", "refs/heads/other"],
    );
    let other = lab.git(&repo, &["rev-parse", "other"]);
    let r = lab.run(&w1, &["status"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.contains("符号引用"), "{}", r.err);
    assert_eq!(r.json["mirror"]["state"], "bad_ref", "{}", r.out);
    assert!(lab.text(&w1, &["status"]).contains("没有和主干对齐"));
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.git(&repo, &["rev-parse", "other"]), other);
}

// 50. 对齐不了（比如主干引用被锁）：命令照常做完，只在标准错误里说明。
#[test]
fn align_failure_warns_on_stderr_and_command_succeeds() {
    let lab = Lab::new("m-align-err");
    let repo = lab.repo();
    lab.write(&repo, "g.txt", "on branch\n");
    lab.git(&repo, &["commit", "-q", "-am", "on branch"]);
    let lock = repo.join(".git/refs/aigit/main.lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "").unwrap();
    let r = lab.run(&repo, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "command still succeeds: {} {}", r.out, r.err);
    assert!(
        r.err.contains("没能对齐分支"),
        "expected alignment warning on stderr, got: {}",
        r.err
    );
    fs::remove_file(&lock).unwrap();
    let r = lab.run(&repo, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.main(), lab.branch_main());
}
