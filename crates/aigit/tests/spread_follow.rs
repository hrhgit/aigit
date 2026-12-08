//! Main automatically spreading into idle work directories
//! (docs/core/workdir.md; docs/core/acceptance.md #53, #56, #84, #126).
mod common;

use common::{Lab, landed, strings};
use serde_json::Value;
use std::path::Path;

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
        "cat > /dev/null\nif [ ! -e '{0}' ]; then : > '{0}'; echo '{{\"decision\":\"pending\",\"reason\":\"later\"}}'; fi",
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

// spread 进行中又有新的落地登记 spread_owed 时，先跑完旧主干的 runner 不会把 spread_owed 清空。
#[test]
fn spread_owed_survives_newer_owe_during_concurrent_spread() {
    let lab = Lab::new("s-owed-race");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("spread-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());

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
        lab.wait_until("runner1 in spread", || {
            gate.join("reached").exists() || runner1.is_finished()
        });
        assert!(gate.join("reached").exists());

        // Simulate a newer owe_spread arriving while runner1 is spreading the old main.
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.execute(
            "INSERT INTO meta(key, value) VALUES('spread_owed', '999') ON CONFLICT(key) DO UPDATE SET value='999'",
            [],
        )
        .unwrap();
        drop(db);

        std::fs::write(gate.join("go"), "").unwrap();
        let r1 = runner1.join().unwrap();
        assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    });

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let owed: String = db
        .query_row("SELECT value FROM meta WHERE key='spread_owed'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(owed, "999", "runner1 must not clear a newer spread_owed");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
}

// #11: spread_owed 清空后再次 owe_spread 使用永不清零的 spread_gen，防止 ABA 竞态丢失补发。
#[test]
fn spread_owed_generation_is_monotonic_and_resists_aba_race() {
    let lab = Lab::new("s-owed-aba");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("aba-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread_before_paid={}", gate.display());

    std::thread::scope(|s| {
        // Runner 1 lands M1 (spread_gen=1, spread_owed=1), spreads M1, reads current_main=M1,
        // and pauses right before spread_paid's write transaction.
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
        lab.wait_until("runner1 before spread_paid", || {
            gate.join("reached").exists() || runner1.is_finished()
        });
        assert!(gate.join("reached").exists());

        // Runner 2 clears spread_owed to "" after M1 is already spread.
        lab.quiet(&repo, &["queue", "run"]);
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let cleared: String = db
            .query_row("SELECT value FROM meta WHERE key='spread_owed'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(cleared, "", "runner2 cleared spread_owed");
        drop(db);

        // External git commit M2 on main -> quiet status runs mirror::align -> owe_spread.
        // Without a persistent monotonic `spread_gen`, this would write "1" again (ABA).
        lab.write(&repo, "m2.txt", "m2\n");
        lab.git(&repo, &["add", "m2.txt"]);
        lab.git(&repo, &["commit", "-q", "-m", "m2"]);
        lab.quiet(&repo, &["status"]);

        std::fs::write(gate.join("go"), "").unwrap();
        let r1 = runner1.join().unwrap();
        assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    });

    // Runner 1 must NOT have cleared M2's spread_owed (gen=2 != token=1).
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let owed: String = db
        .query_row("SELECT value FROM meta WHERE key='spread_owed'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(owed, "2", "ABA must not clear M2's spread_owed");
    drop(db);

    // Next normal command sees spread_owed and kicks a runner to catch up w2 to M2.
    lab.ok(&repo, &["status"]);
    lab.wait_until("w2 to receive M2", || w2.join("m2.txt").exists());
    assert_eq!(lab.read(&w2, "m2.txt"), "m2\n");
}
