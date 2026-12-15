//! Main automatically spreading into idle work directories
//! (docs/core/workdir.md; docs/core/acceptance/README.md #53, #56, #84, #126).
mod common;

use common::{Lab, ReleaseGate, landed, strings};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

// 53. 别处落地之后，没有命令在跑的工作目录自己跟上：文件、HEAD、分支一起到主干。
//     那里自己的修改留着，替它记下的版本一个不多。下一条命令说明这件事，sync 说过之后不再说。
#[test]
fn a_landing_reaches_the_work_directories_nobody_is_at_work_in() {
    let lab = Lab::new("s-reach");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let start = lab.main();
    lab.write(&w2, "mine.txt", "mine\n");
    lab.ok(&w2, &["publish"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    let main = lab.main();
    for w in [&w2, &w3] {
        assert_eq!(head(&lab, w), main);
        assert_eq!(lab.line(w, "f.txt", 2), "two");
        assert_eq!(lab.read(w, "new.txt"), "new\n");
    }
    assert_eq!(lab.branch(&w2), "refs/heads/aigit/w2");
    assert_eq!(lab.git(&w2, &["rev-parse", "aigit/w2"]), main);
    assert_eq!(lab.status(&w2), "?? mine.txt", "its own work is as it was");
    assert_eq!(lab.status(&w3), "");
    let moved = lab.git(&w2, &["reflog", "show", "-1", "--format=%gs", "HEAD"]);
    assert!(moved.starts_with("aigit"), "git's record says who: {moved}");

    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["caught_up_from"], start.as_str(), "{st}");
    assert_eq!(st["status"]["versions"], 1, "nothing was recorded for it");
    assert!(lab.text(&w2, &["status"]).contains("自动并进"));
    let synced = lab.ok(&w2, &["sync"]);
    assert_eq!(synced["caught_up_from"], start.as_str(), "{synced}");
    assert_eq!(synced["merged"], false, "{synced}");
    assert_eq!(lab.ok(&w2, &["status"])["caught_up_from"], Value::Null);
    assert_eq!(lab.ok(&w3, &["status"])["caught_up_from"], start.as_str());
}

// 53. 落地时没有等（--no-wait）：落地之后这个目录也自己跟上。它的文件和主干里的一样，不算挡路，
//     并入后自动关掉改动并留一次最近落地提示。处理程序报出它带了哪些目录。
#[test]
fn a_directory_that_landed_without_waiting_follows_too() {
    let lab = Lab::new("s-nowait");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w2, "other.txt", "other\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&w2, &["land", "--no-wait"]);
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(run["processed"], 2, "{run}");
    assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    let main = lab.main();
    for w in [&w1, &w2] {
        assert_eq!(head(&lab, w), main);
        assert_eq!(lab.status(w), "");
        assert_eq!(lab.line(w, "f.txt", 2), "two");
        assert_eq!(lab.read(w, "other.txt"), "other\n");
    }
    let st = lab.ok(&w1, &["status"]);
    assert!(
        st["status"].is_null(),
        "catch_up closes landed change: {st}"
    );
    assert!(st["last_landed"]["change"].is_string(), "{st}");
    assert_eq!(
        lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        0
    );
    let again = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&again), [""; 0], "{again}");
}

// 56. 没用过 aigit 的普通 worktree 不碰，在里面看状态也不算用过；在里面 sync 过就算。
#[test]
fn a_work_tree_aigit_was_never_put_to_work_in_is_left_alone() {
    let lab = Lab::new("s-plain");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let (plain, synced) = (lab.root.join("plain"), lab.root.join("synced"));
    for (dir, branch) in [(&plain, "side"), (&synced, "mine")] {
        let dir = dir.to_str().unwrap();
        lab.git(&repo, &["worktree", "add", "-q", "-b", branch, dir, "main"]);
    }
    let start = lab.main();
    lab.ok(&plain, &["status"]);
    assert_eq!(lab.ok(&synced, &["sync"])["merged"], false);
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &plain), start);
    assert_eq!(lab.git(&repo, &["rev-parse", "side"]), start);
    assert_eq!(lab.line(&plain, "f.txt", 2), "2");
    assert_eq!(lab.status(&plain), "");
    assert_eq!(head(&lab, &synced), lab.main());
    assert_eq!(lab.line(&synced, "f.txt", 2), "two");
}

// 56. 关掉 aigit.follow：工作目录也都不自己动。
#[test]
fn switched_off_no_directory_moves_by_itself() {
    let lab = Lab::new("s-off");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.git(&lab.repo(), &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(lab.ok(&w2, &["sync"])["merged"], true);
}

// 53. 在 main 上用 git 做的提交进了主干：下一条 aigit 命令发现它，处理程序同样带到各个工作目录。
#[test]
fn a_commit_made_with_git_reaches_the_work_directories() {
    let lab = Lab::new("s-git");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.write(&w1, "mine.txt", "mine\n");
    lab.write(&repo, "outside.txt", "by hand\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "by hand"]);
    lab.ok(&repo, &["status"]);
    lab.wait_until("the runner started by status to bring outside.txt", || {
        w1.join("outside.txt").exists()
    });
    lab.settle();
    assert_eq!(lab.read(&w1, "outside.txt"), "by hand\n");
    assert_eq!(head(&lab, &w1), lab.main());
    assert_eq!(lab.main(), lab.branch_main());
    assert_eq!(lab.status(&w1), "?? mine.txt");
}

// 84. 落地请求被 hook 放在一边等着（“还要等”）的目录：没有命令在里面等结果，
//     和别的没人在用的目录一样跟上主干；它自己的修改留着，等着的请求不受影响。
#[test]
fn a_directory_whose_landing_was_put_aside_is_brought_along() {
    let lab = Lab::new("s-aside");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let asked = lab.root.join("asked");
    lab.hook(&format!(
        "cat > /dev/null\nif [ ! -e '{0}' ]; then : > '{0}'; echo '{{\"decision\":\"pending\",\"about\":\"version\",\"reason\":\"later\"}}'; fi",
        asked.display()
    ));
    lab.write(&w2, "g.txt", "aside\n");
    let put_aside = lab.run(&w2, &["land"], &[], None);
    assert_eq!(put_aside.code, 2, "{} {}", put_aside.out, put_aside.err);
    assert_eq!(
        put_aside.json["entry"]["state"], "waiting",
        "{}",
        put_aside.out
    );
    let id = put_aside.json["entry"]["entry"].as_i64().unwrap();

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(
        head(&lab, &w2),
        lab.main(),
        "brought along while its request waits"
    );
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "g.txt"), "aside\n");
    assert_eq!(lab.entry(id)["state"], "waiting");

    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.wait_until("the request asked again to land", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.on_main("g.txt"), "aside");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    // Runner's `catch_up` already brought main into `w2` and closed the landed change.
    assert!(lab.ok(&w2, &["status"])["status"].is_null());
    assert_eq!(
        lab.ok(&lab.repo(), &["ls"])["changes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

// 目录里自己用 git 提交过：并进来时多一个合并提交，自己的提交和没提交的修改都留着。
#[test]
fn a_directory_with_commits_of_its_own_gets_a_merge_commit() {
    let lab = Lab::new("s-commits");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "own.txt", "own\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "own commit"]);
    let own = head(&lab, &w2);
    lab.write(&w2, "g.txt", "uncommitted\n");
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    let main = lab.main();
    assert_eq!(
        lab.git(&w2, &["log", "-1", "--format=%P"]),
        format!("{own} {main}")
    );
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "own.txt"), "own\n");
    assert_eq!(lab.status(&w2), " M g.txt");
}

// 126. 处理程序记下主干之后就死了，没来得及把主干带进各个目录：下一条命令发现还有没带过去的主干，
//      启动处理程序补上。
#[test]
fn a_landing_whose_runner_died_still_reaches_the_directories() {
    let lab = Lab::new("s-died");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.quiet(&w2, &["sync"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let r = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_main")],
        None,
    );
    assert_eq!(r.code, 86, "{} {}", r.out, r.err);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    lab.ok(&repo, &["status"]);
    lab.wait_until("the idle directory to follow", || {
        lab.line(&w2, "f.txt", 2) == "two"
    });
}

// 第一个执行者已读 M1 的目录任务，第二个执行者按 M2 追平。迟到的 M1 任务不能覆盖 M2。
#[test]
fn stale_follow_pass_cannot_overwrite_a_newer_target() {
    let lab = Lab::new("s-target-race");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let m1 = lab.main();
    assert_ne!(m1, m0);

    let gate = lab.root.join("spread-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread_before_open={}", gate.display());

    std::thread::scope(|s| {
        let runner1 = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("runner1 selected work for M1", || {
            gate.join("reached").exists() || runner1.is_finished()
        });
        assert!(gate.join("reached").exists());
        assert_eq!(head(&lab, &w2), m0);

        // Only the explicit second runner should get a chance to follow M2.
        lab.git(&repo, &["config", "aigit.mainHook", "false"]);
        lab.write(&repo, "m2.txt", "m2\n");
        lab.git(&repo, &["add", "m2.txt"]);
        lab.git(&repo, &["commit", "-q", "-m", "m2"]);
        lab.quiet(&repo, &["status"]);

        let m2 = lab.main();
        assert_ne!(m2, m1);
        let r2 = lab.quiet(&repo, &["queue", "run"]);
        assert_eq!(head(&lab, &w2), m2, "{r2}");
        lab.assert_followed(&w2, &m2);
        assert!(!runner1.is_finished(), "runner1 must still be paused");

        // If the first worker observes the new round it may visit it, but
        // it must also be safe to exit if the second worker settled it.
        lab.wait_until("first runner finishes after its stale round", || {
            if std::fs::remove_file(gate.join("reached")).is_ok() {
                std::fs::write(gate.join("go"), "").unwrap();
            }
            runner1.is_finished()
        });
        let r1 = runner1.join().unwrap();
        assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
        assert_eq!(lab.main(), m2);
    });

    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(head(&lab, &w2), lab.main());
    lab.assert_followed(&w2, &lab.main());
    assert_eq!(lab.read(&w2, "m2.txt"), "m2\n");
}

#[test]
fn status_distinguishes_caught_up_range_and_subsequent_behind() {
    let lab = Lab::new("s-caught-up-behind");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    // 1. First automatic catch-up: M0 -> M1.
    lab.set_line(&w1, "f.txt", 2, "m1");
    land(&lab, &w1);
    let m1 = lab.main();
    let st1 = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(st1["caught_up_from"], m0.as_str(), "{st1}");
    assert_eq!(st1["caught_up_to"], m1.as_str(), "{st1}");
    assert_eq!(st1["behind"], false, "{st1}");
    let t1 = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        t1.contains(&format!(
            "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {}，并到 {}）。",
            &m0[..8],
            &m1[..8]
        )),
        "{t1}"
    );
    assert!(!t1.contains("还没并入"), "{t1}");

    // 2. Second automatic catch-up before any sync: range extends to M0 -> M2.
    lab.write(&w1, "second.txt", "m2\n");
    land(&lab, &w1);
    let m2 = lab.main();
    let st2 = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(st2["caught_up_from"], m0.as_str(), "{st2}");
    assert_eq!(st2["caught_up_to"], m2.as_str(), "{st2}");

    // 3. Hold w2 so M3 does not auto-catch-up: both caught-up and behind appear clearly.
    lab.ok(&w2, &["hold", "busy"]);
    lab.write(&w1, "third.txt", "m3\n");
    land(&lab, &w1);
    let st3 = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(st3["caught_up_from"], m0.as_str(), "{st3}");
    assert_eq!(st3["caught_up_to"], m2.as_str(), "{st3}");
    assert_eq!(st3["behind"], true, "{st3}");
    let t3 = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        t3.contains(&format!(
            "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {}，并到 {}）。",
            &m0[..8],
            &m2[..8]
        )),
        "{t3}"
    );
    assert!(
        t3.contains("在那之后主干又有新内容还没并入，运行 aigit sync。"),
        "{t3}"
    );

    // 4. After sync clears caught_up, a later behind alone uses the plain sentence.
    lab.ok(&w2, &["hold", "--release", "busy"]);
    let synced = lab.ok(&w2, &["sync"]);
    assert_eq!(synced["caught_up_from"], m0.as_str(), "{synced}");
    assert_eq!(synced["caught_up_to"], m2.as_str(), "{synced}");
    let after_sync = lab.ok(&w2, &["status", "--no-plugins"]);
    assert!(after_sync["caught_up_from"].is_null(), "{after_sync}");
    assert!(after_sync["caught_up_to"].is_null(), "{after_sync}");

    lab.ok(&w2, &["hold", "busy"]);
    lab.write(&w1, "fourth.txt", "m4\n");
    land(&lab, &w1);
    let t4 = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        t4.contains("主干有新内容还没并入，运行 aigit sync。"),
        "{t4}"
    );
    assert!(!t4.contains("在那之后"), "{t4}");
}

// 55. 被占着的目录暂缓，其他目录照常跟进。关掉后台唤醒，放开占位后一直没有新的落地，
//     主动跑一次 queue run 就补看已接入目录的基线，把它带到主干，不另做提交。没在占位的
//     目录和放开前一样，没被这次补看多动一下。
#[test]
fn queue_run_brings_a_directory_released_after_the_last_landing() {
    let lab = Lab::new("s-release-quiet");
    let repo = lab.repo();
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.ok(&w2, &["hold", "build"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    let main = lab.main();
    assert_eq!(head(&lab, &w3), main);
    assert_ne!(head(&lab, &w2), main, "a held directory is skipped");
    let w3_reflog = lab.git(&w3, &["reflog", "--format=%H"]);

    lab.quiet(&w2, &["hold", "--release", "build"]);
    assert_ne!(head(&lab, &w2), main, "background runners are disabled");
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(run["running"], false, "{run}");
    assert_eq!(brought(&run), ["w2"], "{run}");
    assert_eq!(head(&lab, &w2), main);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.commits_on_main(), 2);
    assert_eq!(lab.git(&w3, &["reflog", "--format=%H"]), w3_reflog);

    let idle = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&idle), [""; 0], "{idle}");
}

#[test]
fn publish_json_exposes_dir_id_and_inventory_prunes_removed_worktrees() {
    let lab = Lab::new("s-dir-id-prune");
    let repo = lab.repo();
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let gitdir_of = |dir: &Path| PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]));
    let w1_id = fs::read_to_string(gitdir_of(&w1).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();
    let w2_id = fs::read_to_string(gitdir_of(&w2).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();
    let w3_id = fs::read_to_string(gitdir_of(&w3).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();

    // `publish --json` and `status --json` expose stable `dir_id` for tracked dirs,
    // and `null` for an untracked plain git worktree.
    lab.set_line(&w1, "f.txt", 2, "v1");
    let pub_r = lab.ok(&w1, &["publish"]);
    assert_eq!(pub_r["dir_id"], w1_id.as_str(), "{pub_r}");
    let st_r = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(st_r["dir_id"], w1_id.as_str(), "{st_r}");
    let plain = lab.root.join("plain-wt");
    lab.git(
        &repo,
        &["worktree", "add", "-q", plain.to_str().unwrap(), "HEAD"],
    );
    let plain_st = lab.ok(&plain, &["status", "--no-plugins"]);
    assert!(plain_st["dir_id"].is_null(), "{plain_st}");

    // Land once so w1, w2, w3 all exist in `follow_dir`.
    land(&lab, &w1);
    let db = rusqlite::Connection::open(lab.data().join("cli/state.db")).unwrap();
    let follow_ids = || -> Vec<String> {
        let mut s = db
            .prepare("SELECT dir_id FROM follow_dir ORDER BY dir_id")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert!(follow_ids().contains(&w2_id));
    assert!(follow_ids().contains(&w3_id));

    // Remove w2 completely (Gone) and temporarily hide w3's root (Unreachable, gitdir kept).
    fs::remove_dir_all(&w2).unwrap();
    lab.git(&repo, &["worktree", "prune"]);
    let w3_moved = lab.root.join("w3-away");
    fs::rename(&w3, &w3_moved).unwrap();

    // Next landing runs full inventory: Gone w2 is pruned, Unreachable w3 is retained.
    lab.set_line(&w1, "f.txt", 2, "v2");
    land(&lab, &w1);
    let after = follow_ids();
    assert!(
        !after.contains(&w2_id),
        "pruned Gone worktree must be removed: {after:?}"
    );
    assert!(
        after.contains(&w3_id),
        "temporarily Unreachable worktree must be retained: {after:?}"
    );
    assert!(
        after.contains(&w1_id),
        "live worktree must be retained: {after:?}"
    );
    fs::rename(&w3_moved, &w3).unwrap();
}
