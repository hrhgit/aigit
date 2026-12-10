//! Reset, amend, and rebase on `aigit.main`: main only moves forward,
//! one-time stderr notices, and deferring rewrites in background runners
//! (`queue run` / `plugin run`) so notices always reach a foreground command
//! (docs/core/main-branch.md, "退回主干").
use super::common::{Lab, landed, mirror, moves_of_main, parents, strings};
use std::fs;
use std::path::Path;

fn expect_rewrite_notice(err: &str, old: &str, new: &str) {
    let want = format!(
        "aigit: main 分支被退回或改写过（{} → {}）。主干只往前加，不跟着退；要撤回落地用 aigit revert <落地提交>，要回到某个提交用 aigit revert --to <提交>。",
        &old[..12],
        &new[..12]
    );
    assert_eq!(
        err.matches(&want).count(),
        1,
        "want `{want}` once in:\n{err}"
    );
}

// main 分支被 git reset / 兼容 amend / 兼容 rebase 时，主干只往前加：
// reset 带回分支；不冲突的 amend、rebase 并成合并提交，每次挪动 stderr 恰好说一次。
#[test]
fn reset_and_compatible_rewrites_keep_main_moving_forward() {
    // 1. `git reset --hard <old>`: main stays forward, branch is brought back, notice printed once.
    let lab = Lab::new("m-fwd-reset");
    let repo = lab.repo();
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();
    let kept = lab.main();
    assert_eq!(lab.branch_main(), kept);

    lab.git(&repo, &["reset", "-q", "--hard", &start]);
    let r1 = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &kept, &start);
    assert_eq!(lab.main(), kept, "main must stay at kept");
    assert_eq!(
        lab.branch_main(),
        kept,
        "branch must be brought back to main"
    );
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    assert_eq!(mirror(&lab, &repo)["state"], "level");
    let r2 = lab.run(&repo, &["ls"], &[], None);
    assert!(
        !r2.err.contains("分支被退回或改写过"),
        "notice must not repeat: {}",
        r2.err
    );

    // 2. Compatible `git commit --amend`: joined into a merge commit on main, notice printed once.
    lab.git(&repo, &["commit", "-q", "--amend", "-m", "said again"]);
    let amended = lab.branch_main();
    assert_ne!(amended, kept);
    let r1 = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &kept, &amended);
    let merged = lab.main();
    assert_eq!(parents(&lab, &merged), vec![kept.clone(), amended.clone()]);
    assert_eq!(lab.branch_main(), merged);
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    let last = moves_of_main(&lab).pop().unwrap();
    assert_eq!(last["data"]["rewritten"], false, "{last}");
    let r2 = lab.run(&repo, &["ls"], &[], None);
    assert!(!r2.err.contains("分支被退回或改写过"), "{}", r2.err);

    // 3. `git rebase` creating diverged non-conflicting history: merged on main, notice once.
    let lab_r = Lab::new("m-fwd-rebase");
    let repo_r = lab_r.repo();
    let start_r = lab_r.main();
    lab_r.set_line(&repo_r, "f.txt", 3, "three");
    lab_r.git(&repo_r, &["commit", "-q", "-am", "commit-3"]);
    lab_r.set_line(&repo_r, "f.txt", 8, "eight");
    lab_r.git(&repo_r, &["commit", "-q", "-am", "commit-8"]);
    lab_r.ok(&repo_r, &["ls"]);
    lab_r.settle();
    let before_r = lab_r.main();

    lab_r.git(&repo_r, &["rebase", "-q", "--onto", &start_r, "HEAD~1"]);
    let rebased = lab_r.branch_main();
    assert_ne!(rebased, before_r);
    let r1 = lab_r.run(&repo_r, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &before_r, &rebased);
    let joined_r = lab_r.main();
    assert_eq!(
        parents(&lab_r, &joined_r),
        vec![before_r.clone(), rebased.clone()]
    );
    assert_eq!(lab_r.branch_main(), joined_r);
    assert_eq!(lab_r.main_line("f.txt", 3), "three");
    assert_eq!(lab_r.main_line("f.txt", 8), "eight");
}

// 改写分支造成冲突或携带落地说明行时：不动主干，分别记成 conflict / landing_outside，
// 且 stderr 提示只说一次（主干继续前进也不重复说）。
#[test]
fn conflicting_and_landing_amend_are_reported_once() {
    // 1. Conflicting `git commit --amend`: recorded as `conflict` in `branch_note`, notice once.
    let lab_c = Lab::new("m-fwd-conflict");
    let repo_c = lab_c.repo();
    lab_c.set_line(&repo_c, "f.txt", 9, "nine");
    lab_c.git(&repo_c, &["commit", "-q", "-am", "first nine"]);
    lab_c.ok(&repo_c, &["ls"]);
    lab_c.settle();
    let before_c = lab_c.main();

    lab_c.set_line(&repo_c, "f.txt", 9, "amended nine");
    lab_c.git(
        &repo_c,
        &["commit", "-q", "--amend", "-am", "conflict amend"],
    );
    let bad = lab_c.branch_main();
    let r1 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &before_c, &bad);
    assert_eq!(lab_c.main(), before_c);
    assert_eq!(lab_c.branch_main(), bad);
    assert_eq!(r1.json["mirror"]["state"], "conflict", "{}", r1.out);
    assert_eq!(strings(&r1.json["mirror"]["paths"]), ["f.txt"]);
    let r2 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert!(!r2.err.contains("分支被退回或改写过"), "{}", r2.err);
    // Even after main advances via another landing, the same branch tip does not re-warn.
    let w_c = lab_c.connect("wc");
    lab_c.set_line(&w_c, "f.txt", 2, "two");
    assert!(landed(&lab_c.ok(&w_c, &["land"])));
    lab_c.settle();
    let r3 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert!(!r3.err.contains("分支被退回或改写过"), "{}", r3.err);
    assert_eq!(r3.json["mirror"]["state"], "conflict", "{}", r3.out);

    // 2. `git commit --amend` on a landing commit (keeping Aigit-* trailers): `landing_outside`.
    let lab_l = Lab::new("m-fwd-landing-amend");
    let repo_l = lab_l.repo();
    let w_l = lab_l.connect("wl");
    lab_l.set_line(&w_l, "f.txt", 2, "two");
    assert!(landed(&lab_l.ok(&w_l, &["land"])));
    lab_l.settle();
    let landed_commit = lab_l.main();
    assert_eq!(lab_l.branch_main(), landed_commit);
    lab_l.git(
        &repo_l,
        &[
            "commit",
            "-q",
            "--amend",
            "--no-edit",
            "--date=2001-01-01T00:00:00",
        ],
    );
    let amended_land = lab_l.branch_main();
    let r1 = lab_l.run(&repo_l, &["status", "--no-plugins"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &landed_commit, &amended_land);
    assert_eq!(lab_l.main(), landed_commit);
    assert_eq!(r1.json["mirror"]["state"], "apart", "{}", r1.out);
    assert_eq!(r1.json["mirror"]["reason"], "landing_outside", "{}", r1.out);
}

/// Start `queue run` paused right after landing (`runner_landed`, before `after_batch`),
/// run `rewrite_branch` on `repo` while the runner is alive, then let the runner finish.
/// Returns `(lab, c1, landed_main, rewritten_branch)`.
fn run_paused_runner_with_rewrite(
    label: &str,
    rewrite_branch: impl FnOnce(&Lab, &Path, &str),
) -> (Lab, String, String, String) {
    let lab = Lab::new(label);
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "hand"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();
    let c1 = lab.main();
    assert_eq!(lab.branch_main(), c1);

    lab.hook("cat > /dev/null; exit 0");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("runner_landed={}", gate.display());
    let rewritten = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("runner to pause after landing before after_batch", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "runner_landed pause point must have been reached"
        );
        rewrite_branch(&lab, &repo, &m0);
        let after_rewrite = lab.branch_main();
        fs::write(gate.join("go"), "").unwrap();
        let res = runner.join().unwrap();
        assert_eq!(res.code, 0, "{} {}", res.out, res.err);
        assert!(
            !res.err.contains("分支被退回或改写过"),
            "background runner must not swallow rewrite notice: {}",
            res.err
        );
        after_rewrite
    });
    let landed_main = lab.main();
    assert_ne!(landed_main, c1, "landing must still advance main");
    // Startup align of `queue run` and `plugin run` must also defer the rewrite,
    // and neither `plugin run` nor `request` may kick a background `queue run`
    // for a deferred reset (`needs_align` must respect `moved_back`).
    let queue_log = repo.join(".git/aigit/queue.log");
    let _ = fs::remove_file(&queue_log);
    for args in [&["queue", "run"][..], &["plugin", "run"][..]] {
        let bg = lab.run(&repo, args, &[], None);
        assert_eq!(bg.code, 0, "{} {}", bg.out, bg.err);
        assert!(
            !bg.err.contains("分支被退回或改写过"),
            "{args:?} must not swallow rewrite notice: {}",
            bg.err
        );
    }
    let req = lab.run(
        &repo,
        &["request"],
        &[],
        Some("{\"protocol\":2,\"op\":\"main\"}\n"),
    );
    assert_eq!(req.code, 0, "{} {}", req.out, req.err);
    assert!(
        !queue_log.exists(),
        "deferred rewrite must not kick a background queue run (queue.log appeared)"
    );
    (lab, c1, landed_main, rewritten)
}

// 后台程序活着、收尾对齐前分支被 git reset：后台不动分支、不说提示；下一条前台命令说一次并带回主干。
#[test]
fn background_runner_defers_reset_until_next_foreground_command() {
    let (lab, c1, landed_main, reset_to) =
        run_paused_runner_with_rewrite("m-bg-reset", |l, r, m0| {
            l.git(r, &["reset", "-q", "--hard", m0]);
        });
    let repo = lab.repo();
    assert_eq!(
        lab.branch_main(),
        reset_to,
        "background runner must leave reset branch untouched"
    );
    assert_eq!(lab.main(), landed_main);

    let fg = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    expect_rewrite_notice(&fg.err, &c1, &reset_to);
    assert_eq!(lab.main(), landed_main);
    assert_eq!(lab.branch_main(), landed_main);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    let fg2 = lab.run(&repo, &["ls"], &[], None);
    assert!(!fg2.err.contains("分支被退回或改写过"), "{}", fg2.err);
}

// 后台程序活着、收尾对齐前分支被 git commit --amend：后台不动分支也不并入；下一条前台命令说一次并合并。
#[test]
fn background_runner_defers_amend_until_next_foreground_command() {
    let (lab, c1, landed_main, amended) =
        run_paused_runner_with_rewrite("m-bg-amend", |l, r, _m0| {
            l.git(r, &["commit", "-q", "--amend", "-m", "amended mid-runner"]);
        });
    let repo = lab.repo();
    assert_ne!(amended, c1);
    assert_eq!(
        lab.branch_main(),
        amended,
        "background runner must leave amended branch untouched"
    );
    assert_eq!(
        lab.main(),
        landed_main,
        "background runner must not merge amended branch"
    );
    assert_eq!(parents(&lab, &landed_main), vec![c1.clone()]);

    let fg = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    expect_rewrite_notice(&fg.err, &c1, &amended);
    let joined = lab.main();
    assert_eq!(
        parents(&lab, &joined),
        vec![landed_main.clone(), amended.clone()]
    );
    assert_eq!(lab.branch_main(), joined);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    let fg2 = lab.run(&repo, &["ls"], &[], None);
    assert!(!fg2.err.contains("分支被退回或改写过"), "{}", fg2.err);
}

// 后台程序照常处理非改写情形：分支上多了新的前进提交时，后台对齐照常收进主干。
#[test]
fn background_runner_still_aligns_forward_branch_commit() {
    let lab = Lab::new("m-bg-fwd");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "forward"]);
    let own = lab.branch_main();
    assert_ne!(lab.main(), own);

    let bg = lab.run(&repo, &["queue", "run"], &[], None);
    assert_eq!(bg.code, 0, "{} {}", bg.out, bg.err);
    assert_eq!(
        lab.main(),
        own,
        "background runner must still take in forward commits"
    );
    assert_eq!(lab.branch_main(), own);
}
