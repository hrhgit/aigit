//! Concurrency, hooks, and race conditions when aligning the branch `main`
//! with main (docs/core/main-branch.md; docs/core/acceptance/README.md #44, #45, #46,
//! #47, #51, #52, #58, #102, #125).

use crate::common::{self, Lab, MAIN, aigit_bin, landed, mirror, moves_of_main, parents};
use std::fs;

// 那个目录里正有 aigit 命令在运行：不在它脚下挪，下一个命令再带。
#[test]
fn the_directory_is_not_moved_under_a_command_running_in_it() {
    let lab = Lab::new("m-busy");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["status"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        let release = common::ReleaseGate(&gate);
        assert!(gate.join("reached").exists());
        lab.set_line(&w1, "f.txt", 2, "two");
        assert!(landed(&lab.quiet(&w1, &["land", "--no-wait"])));
        // Drive one alignment attempt while status still owns the checkout.
        lab.quiet(&repo, &["queue", "run"]);
        assert!(!looking.is_finished());
        assert_ne!(lab.main(), start);
        assert_eq!(lab.branch_main(), start);
        assert_eq!(lab.line(&repo, "f.txt", 2), "2");
        drop(release);
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.status(&repo), "");
}

// 分支正要被往前带的那一刻，git 那边又动了它（有人推送进来，或者在那个目录里提交了）：
// 不盖掉。下一个命令把两边合起来。
#[test]
fn what_git_did_at_that_moment_is_not_overwritten() {
    for checked_out in [true, false] {
        let lab = Lab::new(if checked_out {
            "m-race-dir"
        } else {
            "m-race-ref"
        });
        lab.hook("cat > /dev/null; exit 0");
        let (repo, w1) = (lab.repo(), lab.connect("w1"));
        if !checked_out {
            lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
        }
        let start = lab.main();
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let gate = lab.root.join("gate");
        fs::create_dir_all(&gate).unwrap();
        let pause = format!("follow={}", gate.display());
        let own = std::thread::scope(|s| {
            let running = s.spawn(|| {
                lab.run(
                    &repo,
                    &["queue", "run"],
                    &[("AIGIT_TEST_PAUSE", pause.as_str())],
                    None,
                )
            });
            lab.wait_until("the runner to be about to move the branch", || {
                gate.join("reached").exists() || running.is_finished()
            });
            // Git moves the branch first.
            let own = if checked_out {
                lab.write(&repo, "own.txt", "own\n");
                lab.git(&repo, &["add", "own.txt"]);
                lab.git(&repo, &["commit", "-q", "-m", "own"]);
                lab.branch_main()
            } else {
                let tree = lab.git(&repo, &["rev-parse", &format!("{start}^{{tree}}")]);
                let made = ["commit-tree", &tree, "-p", &start, "-m", "pushed"];
                let pushed = lab.git(&repo, &made);
                lab.git(&repo, &["update-ref", "refs/heads/main", &pushed, &start]);
                pushed
            };
            fs::write(gate.join("go"), "").unwrap();
            let r = running.join().unwrap();
            assert_eq!(r.code, 0, "{} {}", r.out, r.err);
            own
        });
        assert_eq!(
            lab.branch_main(),
            own,
            "{checked_out}: what git did is still there"
        );
        let landing = lab.main();
        assert_ne!(landing, start);

        lab.ok(&w1, &["status"]);
        assert_eq!(parents(&lab, &lab.main()), [landing, own], "{checked_out}");
        assert_eq!(lab.branch_main(), lab.main(), "{checked_out}");
    }
}

// 队列里还有请求在等：命令不去带分支，留给处理程序在这一批做完时带一次。
#[test]
fn a_command_leaves_it_to_the_runner_while_requests_wait() {
    let lab = Lab::new("m-leave");
    let (repo, w1, w2) = (lab.repo(), lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.hook("cat > /dev/null; exit 0");
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.git(&repo, &["config", "--unset", "aigit.follow"]);

    lab.quiet(&w1, &["status"]);
    assert_eq!(lab.branch_main(), start, "left to the runner");
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
}

// 两个命令几乎同时看：一次只有一个去看分支、记“上次对齐的位置”，另一个这次不看，留给下一条命令。
// 先看的那个不会把位置记回它当时看到的旧位置。记回去的后果：之后用 git 把分支退回那个旧位置，
// 会被当成“git 没动过”，分支又被带回去。
#[test]
fn a_command_that_looked_earlier_does_not_put_back_what_it_saw() {
    let lab = Lab::new("m-seen");
    let repo = lab.repo();
    let seen = || {
        let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).unwrap();
        let ask = "SELECT value FROM state WHERE key='branch_seen:main'";
        db.query_row(ask, [], |r| r.get::<_, String>(0)).unwrap()
    };
    assert_eq!(seen(), lab.main(), "noted when the center was made");
    // Level at a place that is not noted yet (both put there by hand), so
    // that noting it is the last thing the first command does.
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let one = lab.branch_main();
    lab.git(&repo, &["update-ref", "refs/aigit/main", &one]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("seen={}", gate.display());
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            lab.run(
                &repo,
                &["ls"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("the first command to be about to note the branch", || {
            gate.join("reached").exists() || first.is_finished()
        });
        assert_ne!(seen(), one, "stopped before noting it");
        lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        lab.quiet(&repo, &["ls"]);
        assert_ne!(seen(), lab.branch_main(), "left to the one looking");
        fs::write(gate.join("go"), "").unwrap();
        let r = first.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(seen(), one, "what the first saw");
    lab.ok(&repo, &["ls"]);
    lab.settle();
    let two = lab.branch_main();
    assert_eq!(seen(), two, "the newer note stands");
    assert_eq!(lab.main(), two);
    // Resetting the branch back to `one` warns once and brings the branch back to `two`.
    lab.git(&repo, &["reset", "-q", "--hard", &one]);
    let r = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.contains("分支被退回或改写过"), "{}", r.err);
    assert_eq!(lab.main(), two, "main stays forward");
    assert_eq!(lab.branch_main(), two);
}

// 带动分支用的是 git read-tree 与 update-ref，本身不启动 git 的自动维护（gc --auto）：在放不到后台的
// 系统上（Windows），维护若阻塞合并，处理程序拿着锁会跟着等。批落地后处理程序在放开锁后单独跑
// `git maintenance run --auto`，而带动分支本身（`ls` 补带及 `read-tree`/`update-ref` 进程）绝不起维护。
#[test]
fn bringing_the_branch_forward_starts_no_upkeep_of_gits() {
    let lab = Lab::new("m-upkeep");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let trace = lab.root.join("trace");
    fs::create_dir_all(&trace).unwrap();
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let traced = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
    let r = lab.run(&repo, &["queue", "run"], &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    let mut saw_read_tree = false;
    let mut saw_update_ref = false;
    for file in fs::read_dir(&trace).unwrap() {
        let body = fs::read_to_string(file.unwrap().path()).unwrap();
        let is_read_tree = body.contains("\"name\":\"read-tree\"");
        let is_update_ref = body.contains("\"name\":\"update-ref\"");
        saw_read_tree |= is_read_tree;
        saw_update_ref |= is_update_ref;
        if is_read_tree || is_update_ref {
            assert!(
                !body.contains("\"maintenance\"") && !body.contains("\"gc\""),
                "branch advance itself must not spawn maintenance/gc: {body}"
            );
        }
    }
    assert!(saw_read_tree, "the advance must use read-tree");
    assert!(saw_update_ref, "the advance must use update-ref");

    // Standalone branch catch-up via `ls` (no landing batch) never runs maintenance either.
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&repo, &["queue", "run"]);
    assert_ne!(lab.branch_main(), lab.main());
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let trace_ls = lab.root.join("trace-ls");
    fs::create_dir_all(&trace_ls).unwrap();
    let traced_ls = [
        ("GIT_TRACE2_EVENT", trace_ls.to_str().unwrap()),
        ("AIGIT_NO_RUNNER", "1"),
    ];
    let r_ls = lab.run(&repo, &["ls"], &traced_ls, None);
    assert_eq!(r_ls.code, 0, "{} {}", r_ls.out, r_ls.err);
    assert_eq!(lab.branch_main(), lab.main());
    let mut ls_started = String::new();
    for file in fs::read_dir(&trace_ls).unwrap() {
        ls_started += &fs::read_to_string(file.unwrap().path()).unwrap();
    }
    assert!(ls_started.contains("\"read-tree\""), "{ls_started}");
    assert!(ls_started.contains("\"update-ref\""), "{ls_started}");
    assert!(!ls_started.contains("\"maintenance\""), "{ls_started}");
}

// 带动分支时会调用 git update-ref，git 会叫仓库里的钩子（reference-transaction）。钩子里再运行 aigit：
// 外面那条命令拿着目录和分支的锁在等 git，里面这条再去等，两边都走不了。所以里面这条直接拒绝。
#[test]
fn aigit_run_by_a_hook_of_a_git_we_started_refuses_instead_of_waiting() {
    let lab = Lab::new("m-nested");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let said = lab.root.join("said.txt");
    // The hook does not wait for it. Were it not refused, it would go ahead
    // once the command outside is done: the test would fail, not hang.
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\ngrep -q ' refs/heads/main$' || exit 0\n'{aigit}' --json status > '{}' 2>&1 &\n",
        said.display(),
        aigit = aigit_bin()
    );
    let hook = repo.join(".git/hooks/reference-transaction");
    common::write_exec(&hook, &script);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let r = lab.run(&repo, &["queue", "run"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        lab.branch_main(),
        lab.main(),
        "the branch was brought forward"
    );
    lab.wait_until("the command in the hook to answer", || {
        !lab.read(&lab.root, "said.txt").trim().is_empty()
    });
    let said = lab.read(&lab.root, "said.txt");
    assert!(said.contains("\"error\":\"nested\""), "{said}");
    assert!(said.contains("AIGIT_NESTED"), "says how: {said}");
    // The same command outside any hook is not affected.
    assert_eq!(mirror(&lab, &repo)["state"], "level");
}

// 一条命令刚读了“上次对齐的位置”，处理程序落了地、要把分支带到新主干：它等这条命令看完再带。
// 这条命令看到的是还没带的分支，不会把它当成“有人用 git 把分支退回去了”，主干不跟着退。
#[test]
fn a_branch_brought_forward_meanwhile_is_not_taken_for_one_put_back() {
    let lab = Lab::new("m-look");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("look={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["ls"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("the command to have begun to look", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point look was never reached"
        );
        let running = s.spawn(|| lab.run(&repo, &["queue", "run"], &[], None));
        lab.wait_until("the landing", || {
            lab.main() != start || running.is_finished()
        });
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.main_line("f.txt", 2), "two", "the landing is on main");
    assert_eq!(lab.commits_on_main(), 2);
    assert_eq!(lab.branch_main(), lab.main());
    let moves = moves_of_main(&lab);
    assert!(
        moves.iter().all(|e| e["data"]["rewritten"] == false),
        "{moves:?}"
    );
}

// 检出 main 分支的目录里，git 并入之后跑的钩子很慢：别的落地照样进主干，不等它。
// 钩子跑完，分支被带到最新的主干，而不是停在钩子开始时的那个。
#[test]
fn a_slow_hook_on_the_branch_does_not_hold_up_landings() {
    let lab = Lab::new("m-slow-hook");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let (inside, go) = (lab.root.join("hook-in"), lab.root.join("hook-go"));
    // Bounded: were landings held up, the test fails instead of hanging.
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\ngrep -q ' refs/heads/main$' || exit 0\ntouch '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 3000 ]; do sleep 0.01; i=$((i+1)); done\n",
        inside.display(),
        go.display()
    );
    let hook = repo.join(".git/hooks/reference-transaction");
    common::write_exec(&hook, &script);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let first = lab.main();
    lab.wait_until("the hook to start", || inside.exists());

    let started = std::time::Instant::now();
    lab.set_line(&w2, "f.txt", 8, "eight");
    let r = lab.ok(&w2, &["land"]);
    assert!(landed(&r), "{r}");
    assert!(started.elapsed().as_secs() < 15, "{:?}", started.elapsed());
    assert!(!go.exists());
    assert_eq!(lab.branch_main(), first, "the hook is still running");

    fs::write(&go, "").unwrap();
    let last = lab.main();
    assert_ne!(last, first);
    lab.wait_until("the branch to reach the last landing", || {
        lab.branch_main() == last
    });
}

// 处理程序落地后正在把分支带到主干、还没记下带到了哪里：这时候下一条命令不跟着对齐。
// 否则用户刚用 git 把主干退回去，会被当成“分支上有人提交了新东西”又拉回来。
#[test]
fn a_command_leaves_the_branch_alone_while_the_runner_brings_it_along() {
    let lab = Lab::new("m-turn");
    let repo = lab.repo();
    let first = lab.main();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("seen={}", gate.display());
    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the runner to be about to note the branch", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point seen was never reached"
        );
        let landed = lab.main();
        assert_ne!(landed, first);
        lab.git(&repo, &["update-ref", MAIN, &first, &landed]);
        let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(lab.main(), first, "main is where it was put back to");
        while !running.is_finished() {
            let _ = fs::write(gate.join("go"), "");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.main(), first);
}

// 刚查完检出 main 的目录、正要 merge --ff-only 的窗口里切走分支：
// 不应把新分支当成 main 记进 branch_seen，也不得让 refs/aigit/main 后退丢掉已落地提交。
#[test]
fn switching_branch_during_follow_does_not_move_main_back() {
    for pause_point in ["follow_checked_out", "follow_merge"] {
        let lab = Lab::new(&format!("m-switch-{pause_point}"));
        let (repo, w1) = (lab.repo(), lab.connect("w1"));
        let start = lab.main();
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let gate = lab.root.join("gate");
        fs::create_dir_all(&gate).unwrap();
        let pause = format!("{pause_point}={}", gate.display());
        let landed = std::thread::scope(|s| {
            let running = s.spawn(|| {
                lab.run(
                    &repo,
                    &["queue", "run"],
                    &[("AIGIT_TEST_PAUSE", pause.as_str())],
                    None,
                )
            });
            lab.wait_until("follow to pause before merge", || {
                gate.join("reached").exists() || running.is_finished()
            });
            assert!(
                gate.join("reached").exists(),
                "pause point {pause_point} was never reached"
            );
            let landed = lab.main();
            assert_ne!(landed, start);
            lab.git(&repo, &["switch", "-q", "-c", "topic"]);
            fs::write(gate.join("go"), "").unwrap();
            let r = running.join().unwrap();
            assert_eq!(r.code, 0, "{} {}", r.out, r.err);
            landed
        });
        if pause_point == "follow_checked_out" {
            assert_eq!(
                lab.git(&repo, &["rev-parse", "refs/heads/topic"]),
                start,
                "pre-merge check must leave topic untouched"
            );
        }
        // Next command must not mistake untouched refs/heads/main for a git reset.
        lab.ok(&w1, &["status"]);
        assert_eq!(
            lab.main(),
            landed,
            "{pause_point}: refs/aigit/main must not move back"
        );
        assert_eq!(lab.main_line("f.txt", 2), "two", "{pause_point}");
        assert_eq!(
            lab.branch_main(),
            landed,
            "{pause_point}: main branch advances on next align"
        );
        let moves = moves_of_main(&lab);
        assert!(
            moves.iter().all(|e| e["data"]["rewritten"] == false),
            "{pause_point}: {moves:?}"
        );
    }
}

// checked_out 之后、merge 之前用户在 main 上执行 git reset --hard：follow 不吞掉这次回退。
#[test]
fn resetting_main_before_follow_merge_is_not_overwritten() {
    let lab = Lab::new("m-reset-before-merge");
    let repo = lab.repo();
    let first = lab.main();
    lab.write(&repo, "extra.txt", "second\n");
    lab.git(&repo, &["add", "extra.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "second"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();
    let second = lab.main();
    assert_ne!(second, first);

    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_checked_out={}", gate.display());
    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("follow to pause after checked_out", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["reset", "-q", "--hard", &first]);
        fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(
        lab.branch_main(),
        first,
        "follow must not fast-forward over a concurrent git reset"
    );
}
