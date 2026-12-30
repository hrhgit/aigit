//! Syncing and merging in work directories: interrupted merges, unfinished git
//! operations, concurrent edits and moving main, branch switches, ignored files
//! in the way, multi-round concurrent landings, and `AIGIT_NO_LIB`
//! (docs/core/workdir.md; docs/core/acceptance/README.md #16, #17, #22, #23, #25, #31, #57).

use crate::common::{self, Lab, MAIN, landed, strings};
use std::fs;

// 16. 并入主干在半路被打断：再运行一次就接上，不多出提交，暂存状态和 HEAD 对得上。
#[test]
fn an_interrupted_merge_is_finished_by_the_next_run() {
    for point in ["merge_files", "merge_index", "merge_head"] {
        let lab = Lab::new(point);
        lab.no_follow();
        let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
        // w1 has a commit of its own; w3 has only uncommitted work.
        lab.set_line(&w1, "f.txt", 2, "committed");
        lab.git(&w1, &["commit", "-q", "-am", "own commit"]);
        let own = lab.git(&w1, &["rev-parse", "HEAD"]);
        lab.write(&w1, "g.txt", "uncommitted\n");
        lab.write(&w3, "g.txt", "uncommitted\n");
        lab.set_line(&w2, "f.txt", 9, "theirs");
        assert!(landed(&lab.ok(&w2, &["land"])));
        let main = lab.main();

        for w in [&w1, &w3] {
            let died = lab.run(w, &["sync"], &[("AIGIT_FAILPOINT", point)], None);
            assert_eq!(died.code, 86, "{point}: {} {}", died.out, died.err);
            let r = lab.ok(w, &["sync"]);
            assert_eq!(r["behind"], false, "{point}: {r}");
            assert_eq!(lab.line(w, "f.txt", 9), "theirs");
            assert_eq!(lab.status(w), " M g.txt", "{point}");
        }
        assert_eq!(
            lab.git(&w1, &["log", "-1", "--format=%P"]),
            format!("{own} {main}"),
            "{point}: joined by one merge commit"
        );
        assert_eq!(
            lab.git(&w1, &["rev-list", "--count", "--merges", "HEAD"]),
            "1",
            "{point}"
        );
        assert_eq!(lab.git(&w3, &["rev-parse", "HEAD"]), main, "{point}");
    }
}

// 落地成功了，但这个目录随后没能跟上主干：两件事都照实说，不把落地报成失败。
#[test]
fn a_landing_is_reported_even_if_the_directory_cannot_catch_up() {
    let lab = Lab::new("catchup");
    lab.hook("cat > /dev/null; exit 0");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w2, "f.txt", 9, "theirs");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.set_line(&w1, "f.txt", 2, "mine");
    // Both land in one go. w1 then has to take in w2's part, and its file is saved at that moment.
    let r = lab.run(
        &w1,
        &["land"],
        &[("AIGIT_TEST_EDIT", "f.txt=scribble\n")],
        None,
    );
    lab.settle();
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["entry"]["state"], "landed", "{}", r.out);
    assert!(r.json["work"].is_null(), "{}", r.out);
    assert_eq!(r.json["work_error"]["error"], "changed", "{}", r.out);
    assert_eq!(lab.main_line("f.txt", 2), "mine");
    assert_eq!(lab.main_line("f.txt", 9), "theirs");
    assert_eq!(lab.read(&w1, "f.txt"), "scribble\n");
}

// 17. 目录里 git 自己的 merge、rebase 做到一半时，aigit 不记版本，不动 HEAD 和索引。
#[test]
fn nothing_moves_under_an_unfinished_git_operation() {
    let lab = Lab::new("busy");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.git(&w1, &["commit", "-q", "-am", "mine"]);
    lab.set_line(&w2, "f.txt", 2, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    // The author merges main by hand and git stops at the conflict.
    let (code, _) = lab.git_code(&w1, &["merge", "-q", "aigit/main"]);
    assert_ne!(code, 0);
    let head = lab.git(&w1, &["rev-parse", "HEAD"]);
    let merging = lab.git(&w1, &["rev-parse", "MERGE_HEAD"]);
    let status = lab.status(&w1);
    assert_eq!(status, "UU f.txt");
    let versions = lab.count("version", None);
    for cmd in [
        &["sync"][..],
        &["publish"],
        &["merge"],
        &["land"],
        &["abandon"],
    ] {
        let r = lab.run(&w1, cmd, &[], None);
        assert_eq!(r.code, 1, "{cmd:?}: {}", r.out);
        assert_eq!(r.json["error"], "git_busy", "{cmd:?}: {}", r.out);
    }
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), head);
    assert_eq!(lab.git(&w1, &["rev-parse", "MERGE_HEAD"]), merging);
    assert_eq!(lab.status(&w1), status);
    assert_eq!(lab.count("version", None), versions);
    lab.ok(&w1, &["status"]);

    // Once the merge is finished by hand, everything goes on as usual.
    lab.write(&w1, "f.txt", &common::LINES.replace("2\n", "both\n"));
    lab.git(&w1, &["commit", "-q", "-am", "merged by hand"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "both");
    assert_eq!(lab.status(&w1), "");
}

// 同步进行中主干一直在前进：把当时那个主干并进来一次就结束，不去追最新的。
#[test]
fn a_main_that_keeps_moving_is_taken_in_once() {
    let lab = Lab::new("moving");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "nine 0");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let mut stops = 0;
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        // Every time it is about to take main in, main moves once more.
        while !syncing.is_finished() && stops < 12 {
            if fs::remove_file(gate.join("reached")).is_ok() {
                stops += 1;
                lab.set_line(&w2, "f.txt", 9, &format!("nine {stops}"));
                assert!(landed(&lab.ok(&w2, &["land"])));
                assert!(!syncing.is_finished(), "w1 must still be merging");
                fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(stops, 1, "main is taken in once");
    assert_eq!(r.json["merged"], true);
    assert_eq!(r.json["behind"], false, "{}", r.out);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(
        lab.line(&w1, "f.txt", 9),
        "nine 1",
        "the main of that moment"
    );
    assert_eq!(lab.git(&w1, &["merge-base", "HEAD", MAIN]), lab.main());

    // And it lands like any other.
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r));
    assert_eq!(lab.main_line("f.txt", 2), "mine");
    assert_eq!(lab.main_line("f.txt", 9), "nine 1");
}

// 一条命令只在开头读一次文件。命令进行中目录里又改了别的文件：改动留着，下一条命令记下它。
#[test]
fn an_edit_made_during_a_command_waits_for_the_next() {
    let lab = Lab::new("midway");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to the merge", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.write(&w1, "g.txt", "late\n");
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(gate.join("reached").exists(), "it did stop at the merge");
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 9), "theirs", "main came in");
    assert_eq!(
        lab.read(&w1, "g.txt"),
        "late\n",
        "the late edit is untouched"
    );
    let first = r.json["published"].as_str().unwrap().to_string();
    assert_eq!(
        lab.git(&w1, &["show", &format!("{first}:g.txt")]),
        "g",
        "what was recorded is what the command read at its start"
    );

    let next = lab.ok(&w1, &["sync"]);
    let second = next["published"].as_str().unwrap().to_string();
    assert_ne!(first, second);
    assert_eq!(lab.git(&w1, &["show", &format!("{second}:g.txt")]), "late");
    assert_eq!(
        lab.git(&w1, &["show", &format!("{second}:f.txt")]),
        lab.read(&w1, "f.txt").trim_end()
    );
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "late");
}

// 几个目录同时、一轮接一轮地落地：每一次都落成，主干是一条直线，谁的内容都不少。
#[test]
fn several_directories_land_again_and_again_at_once() {
    if !common::expensive() {
        return;
    }
    const DIRS: usize = 6;
    const ROUNDS: usize = 4;
    let lab = Lab::new("rounds");
    let dirs: Vec<_> = (0..DIRS).map(|i| lab.connect(&format!("w{i}"))).collect();
    std::thread::scope(|s| {
        for (i, w) in dirs.iter().enumerate() {
            let lab = &lab;
            s.spawn(move || {
                let file = format!("p{i}.txt");
                for round in 0..ROUNDS {
                    let text = lab.read(w, &file) + &format!("{i} round {round}\n");
                    lab.write(w, &file, &text);
                    let r = lab.run(w, &["land"], &[], None);
                    assert_eq!(r.code, 0, "{i}/{round}: {} {}", r.out, r.err);
                    assert_eq!(r.json["entry"]["state"], "landed", "{i}/{round}: {}", r.out);
                    assert!(r.json["work_error"].is_null(), "{i}/{round}: {}", r.out);
                }
            });
        }
    });
    lab.settle();
    assert_eq!(lab.commits_on_main(), 1 + DIRS * ROUNDS);
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
    let whole = |i: usize| -> String { (0..ROUNDS).map(|r| format!("{i} round {r}\n")).collect() };
    for i in 0..DIRS {
        assert_eq!(lab.on_main(&format!("p{i}.txt")), whole(i).trim_end());
    }
    let entries = lab.entries();
    assert_eq!(entries.len(), DIRS * ROUNDS);
    assert!(
        entries.iter().all(|e| e["state"] == "landed"),
        "{entries:?}"
    );
    assert_eq!(lab.count("landed", None), DIRS * ROUNDS);
    // The directory on the branch main has been brought forward, and has
    // everything.
    let repo = lab.repo();
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
    for i in 0..DIRS {
        assert_eq!(lab.read(&repo, &format!("p{i}.txt")), whole(i));
    }
    // Every directory catches up with all the others.
    for w in &dirs {
        let st = lab.ok(w, &["sync"]);
        assert_eq!(st["behind"], false, "{st}");
        assert_eq!(lab.status(w), "");
        for i in 0..DIRS {
            assert_eq!(lab.read(w, &format!("p{i}.txt")), whole(i));
        }
    }
}

// 库用不了时，每个问题各起一个 git，结果一样。
#[test]
fn everything_works_with_one_git_per_question() {
    let mut lab = Lab::new("nolib");
    lab.env.push(("AIGIT_NO_LIB".into(), "1".into()));
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.write(&w2, "sub/new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "改第二行"])));
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(lab.on_main("sub/new.txt"), "new");
    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
    // The directory on the branch main has been brought forward, too.
    assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");

    // A conflict is found and resolved the same way.
    lab.set_line(&w1, "f.txt", 5, "five by w1");
    lab.set_line(&w2, "f.txt", 5, "five by w2");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let r = lab.run(&w2, &["land"], &[], None);
    assert_ne!(r.code, 0);
    assert_eq!(r.json["error"], "conflict", "{} {}", r.out, r.err);
    let st = lab.ok(&w2, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);
    lab.write(
        &w2,
        "f.txt",
        &lab.read(&w1, "f.txt").replace("five by w1", "five by both"),
    );
    assert!(landed(&lab.ok(&w2, &["land"])));
    assert_eq!(lab.main_line("f.txt", 5), "five by both");
}

// 命令进行中有人在这个目录里换了分支：动的是换过去的那个分支，原来那个分支不动，
// git 的暂存状态和 HEAD 对得上。
#[test]
fn a_branch_switched_to_during_a_command_is_the_one_that_moves() {
    let lab = Lab::new("switched");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let was = lab.branch(&w1);
    assert!(!was.is_empty());
    lab.git(&w1, &["branch", "other"]);
    lab.write(&w1, "mine.txt", "mine\n");
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to the merge", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.git(&w1, &["switch", "-q", "other"]);
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(gate.join("reached").exists(), "it did stop at the merge");
    assert_eq!(lab.branch(&w1), "refs/heads/other");
    assert_eq!(r.json["branch"], "refs/heads/other", "{}", r.out);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(
        lab.git(&w1, &["rev-parse", &was]),
        start,
        "the branch that was left stays where it was"
    );
    assert_eq!(lab.status(&w1), "?? mine.txt");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
}

// 把主干并进来之后、报告之前，主干又动了：照实说还落后，不去追。
#[test]
fn a_main_that_moved_after_the_merge_is_reported_as_ahead() {
    let lab = Lab::new("moved-after");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "nine 0");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to its report", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.set_line(&w2, "f.txt", 9, "nine 1");
        assert!(landed(&lab.ok(&w2, &["land"])));
        assert!(!syncing.is_finished(), "w1 must still be reporting");
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["merged"], true, "{}", r.out);
    assert_eq!(r.json["behind"], true, "{}", r.out);
    assert_eq!(r.json["main"], lab.main());
    assert_eq!(
        lab.line(&w1, "f.txt", 9),
        "nine 0",
        "the main of that moment"
    );
    let next = lab.ok(&w1, &["sync"]);
    assert_eq!(next["behind"], false, "{next}");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine 1");
}

// 被 git 忽略的文件挡在主干新增文件的位置上：git 自己会直接盖掉，aigit 不让。说明是哪些，一个文件都不改；
// 挪走之后照常并入。
#[test]
fn an_ignored_file_in_the_way_is_not_written_over() {
    let lab = Lab::new("ignored-way");
    lab.no_follow();
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\ncache/\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "local.txt", "kept here only\n");
    lab.write(&w2, "cache/x", "kept too\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.write(&w1, "cache", "a file on main\n");
    lab.write(&w1, "new.txt", "new\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    assert!(landed(&lab.ok(&w1, &["land"])));

    let r = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    assert_eq!(
        strings(&r.json["data"]["ignored"]),
        ["cache/x", "local.txt"],
        "{}",
        r.out
    );
    assert_eq!(r.json["data"]["ignored_count"], 2, "{}", r.out);
    assert_eq!(lab.read(&w2, "local.txt"), "kept here only\n");
    assert_eq!(lab.read(&w2, "cache/x"), "kept too\n");
    assert!(!w2.join("new.txt").exists(), "not one file was changed");

    fs::rename(w2.join("local.txt"), lab.root.join("aside.txt")).unwrap();
    fs::remove_dir_all(w2.join("cache")).unwrap();
    assert_eq!(lab.ok(&w2, &["sync"])["merged"], true);
    assert_eq!(lab.read(&w2, "local.txt"), "landed\n");
    assert_eq!(lab.read(&w2, "cache"), "a file on main\n");
}

// `aigit sync` 遇到冲突并不进来时退出码 1，文字与 JSON 字段照旧；
// `aigit publish`（只记版本）和 `aigit merge`（写入冲突标记供解决）遇冲突退出码仍为 0；
// 存在未解冲突标记时三者均报 unresolved（退出码 1）；解完后 `sync` 退出码 0。
#[test]
fn sync_conflict_exits_one_preserving_output_and_json_while_merge_and_publish_exit_zero() {
    let lab = Lab::new("sync-conflict-exit");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.set_line(&w1, "f.txt", 4, "landed four");
    lab.set_line(&w2, "f.txt", 4, "local four");
    assert!(landed(&lab.ok(&w1, &["land"])));

    // 1. `publish` records the conflicting version and exits 0.
    let pub_r = lab.run(&w2, &["publish"], &[], None);
    assert_eq!(pub_r.code, 0, "{} {}", pub_r.out, pub_r.err);
    assert!(
        pub_r.json["status"]["conflicts"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "{}",
        pub_r.out
    );

    // 2. `sync --json` cannot bring main in: exits 1 while keeping JSON fields intact.
    let sync_json = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(
        sync_json.code, 1,
        "aigit sync with conflict must exit 1: out={} err={}",
        sync_json.out, sync_json.err
    );
    assert_eq!(sync_json.json["ok"], true, "{}", sync_json.out);
    assert_eq!(
        strings(&sync_json.json["pending"]),
        ["f.txt"],
        "{}",
        sync_json.out
    );
    assert_eq!(sync_json.json["behind"], true, "{}", sync_json.out);
    assert_eq!(sync_json.json["merged"], false, "{}", sync_json.out);
    assert!(sync_json.json["mirror"].is_object(), "{}", sync_json.out);
    assert!(sync_json.json["status"].is_object(), "{}", sync_json.out);
    assert_eq!(lab.line(&w2, "f.txt", 4), "local four");

    // 3. Human-readable `sync` also exits 1 with the usual stdout text (not error stderr).
    let text_out = lab
        .command(common::aigit_bin(), &w2)
        .arg("sync")
        .output()
        .unwrap();
    assert_eq!(text_out.status.code(), Some(1), "{text_out:?}");
    let stdout = String::from_utf8_lossy(&text_out.stdout);
    let stderr = String::from_utf8_lossy(&text_out.stderr);
    assert!(stdout.contains("f.txt"), "stdout={stdout} stderr={stderr}");
    assert!(stderr.trim().is_empty(), "stderr={stderr}");

    // 4. `merge` writes conflict markers and exits 0.
    let merge_r = lab.run(&w2, &["merge"], &[], None);
    assert_eq!(merge_r.code, 0, "{} {}", merge_r.out, merge_r.err);
    assert_eq!(
        strings(&merge_r.json["unresolved"]),
        ["f.txt"],
        "{}",
        merge_r.out
    );

    // 5. While markers remain unresolved, sync/merge/publish all refuse with exit code 1.
    for cmd in [&["sync"][..], &["merge"], &["publish"]] {
        let r = lab.run(&w2, cmd, &[], None);
        assert_eq!(r.code, 1, "{cmd:?}: {}", r.out);
        assert_eq!(r.json["error"], "unresolved", "{cmd:?}: {}", r.out);
    }

    // 6. After resolving markers, `sync` finishes cleanly with exit code 0.
    lab.write(&w2, "f.txt", &common::LINES.replace("4\n", "merged four\n"));
    let fixed = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(fixed.code, 0, "{} {}", fixed.out, fixed.err);
    assert!(strings(&fixed.json["pending"]).is_empty(), "{}", fixed.out);
    assert_eq!(fixed.json["behind"], false, "{}", fixed.out);
}
