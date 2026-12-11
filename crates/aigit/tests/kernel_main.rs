//! Publishing/syncing versions, helper adoption and crash recall, reconciling
//! external commits and rewritten main history, and schema migration
//! (docs/core/acceptance/README.md #9, #10, #11, #14, #26, #27, #33, #34, #123;
//! docs/core/merge.md, docs/core/storage.md).
mod common;

use common::{Lab, MAIN, helper_version, queued};
use serde_json::{Value, json};
use std::time::Duration;

// 9. 并入主干不丢工作目录里的内容；并入中途文件被改，整体放弃。
#[test]
fn merging_main_in_keeps_local_work() {
    let lab = Lab::new("keep");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.write(&w1, "notes.txt", "not added to git\n");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab.settle();

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(r["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 9), "theirs");
    assert_eq!(lab.read(&w1, "notes.txt"), "not added to git\n");
    // What was uncommitted is still uncommitted, on top of the new main.
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&w1), " M f.txt\n?? notes.txt");

    // Main moves again; this time a file is saved in the middle of merging.
    lab.set_line(&w2, "f.txt", 5, "five");
    lab.write(&w2, "new.txt", "new\n");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let before = lab.read(&w1, "f.txt");
    let torn = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_TEST_EDIT", "f.txt=scribble\n")],
        None,
    );
    assert_eq!(torn.code, 1);
    assert_eq!(torn.json["error"], "changed", "{}", torn.out);
    assert_eq!(
        lab.read(&w1, "f.txt"),
        "scribble\n",
        "the late edit is what is on disk"
    );
    assert!(
        !w1.join("new.txt").exists(),
        "nothing of the merge was applied"
    );
    assert_eq!(lab.read(&w1, "notes.txt"), "not added to git\n");
    // The state before merging was recorded as a version first.
    let shown = lab.ok(&lab.repo(), &["show", &lab.change(&w1)]);
    let versions = shown["all_versions"].as_array().unwrap();
    let kept = versions.iter().any(|v| {
        lab.git(
            &lab.repo(),
            &["show", &format!("{}:f.txt", v["commit"].as_str().unwrap())],
        ) == before.trim_end()
    });
    assert!(kept);

    lab.write(&w1, "f.txt", &before);
    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 5), "five");
    assert_eq!(lab.read(&w1, "new.txt"), "new\n");
}

// 10. 发布时带的“接着哪一版”不是最新版，拒绝。
// 别人替作者发的新版本，作者下次 sync 接进文件。
#[test]
fn stale_versions_are_refused_and_helper_versions_adopted() {
    let lab = Lab::new("stale");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    let v1 = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.set_line(&w, "f.txt", 2, "two");
    let v2 = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = lab.change(&w);
    let base = lab.main();

    // A helper worked from the first version; the author has moved on since.
    let old = helper_version(&lab, &change, &v1, &base, "g.txt", "helped\n");
    let refused = lab.request(json!({
        "op": "publish", "change": change, "commit": old, "expect": {"latest": v1}
    }));
    assert_eq!(refused.code, 1);
    assert_eq!(refused.json["error"], "changed");
    assert_eq!(refused.json["data"]["latest"], v2);
    assert_eq!(lab.ok(&lab.repo(), &["show", &change])["versions"], 2);

    // Worked from the newest version: accepted.
    let good = helper_version(&lab, &change, &v2, &base, "g.txt", "helped\n");
    let accepted = lab.request(json!({
        "op": "publish", "change": change, "commit": good, "expect": {"latest": v2}
    }));
    assert_eq!(accepted.code, 0, "{}", accepted.out);
    assert_eq!(accepted.json["latest"]["seq"], 3);

    // The author meanwhile edited something else; sync brings the helper's work in.
    lab.set_line(&w, "f.txt", 9, "nine");
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(lab.read(&w, "g.txt"), "helped\n");
    assert_eq!(lab.line(&w, "f.txt", 2), "two");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine");
    assert_eq!(r["status"]["versions"], 4);
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.on_main("g.txt"), "helped");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
}

// 11. 有人直接用 git 改了主干，照常工作。
#[test]
fn plain_git_commits_on_main_are_fine() {
    let lab = Lab::new("outside");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "w2 nine");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    let c2 = lab.change(&w2);

    // Someone commits the ordinary way on the branch main.
    lab.write(&lab.repo(), "outside.txt", "by hand\n");
    lab.set_line(&lab.repo(), "f.txt", 9, "outside nine");
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "by hand"]);

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(lab.read(&w1, "outside.txt"), "by hand\n");
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    let moved: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0]["data"]["external"], 1);
    // The other change now conflicts with main, and is told so.
    let told = lab
        .events()
        .iter()
        .filter(|e| {
            e["kind"] == "conflict_found"
                && e["change"] == c2.as_str()
                && e["data"]["with"].is_null()
        })
        .count();
    assert_eq!(told, 1);

    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    let log = lab.git(&lab.repo(), &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["w1", "by hand", "init"]);
    // The directory that commit was made in is brought forward.
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");
    assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "mine");
}

// 14. 主干的历史被人改写：落地记录跟着主干走。还在主干里的落地不重复通知，
//     不在主干里的不再算落地，后面的版本不会因此丢内容。
#[test]
fn rewritten_main_is_read_again() {
    let lab = Lab::new("rewrite");
    let start = lab.main();
    let w = lab.connect("w1");
    lab.write(&w, "a.txt", "a\n");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let change = entry["change"].as_str().unwrap().to_string();
    // More work in the same change while the first part waits in the queue.
    lab.write(&w, "b.txt", "b\n");
    lab.quiet(&w, &["publish"]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.on_main("a.txt"), "a");
    assert_eq!(lab.count("landed", Some(&change)), 1);

    // Direct `git update-ref refs/aigit/main` outside aigit replaces the landing commit
    // with another one carrying the same trailers: reconcile re-reads the first-parent line.
    let old = lab.main();
    assert_eq!(lab.branch_main(), old);
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{old}^{{tree}}")]);
    let msg = lab.git(&lab.repo(), &["log", "-1", "--format=%B", &old]);
    let replaced = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", &start, "-m", &msg],
    );
    assert_ne!(replaced, old);
    lab.git(&lab.repo(), &["update-ref", MAIN, &replaced]);
    let shown = lab.quiet(&lab.repo(), &["show", &change]);
    assert_eq!(lab.main(), replaced);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["main"], replaced.as_str());
    // 外部改写换掉了落地提交。两个提交各有一次 landed。
    assert_eq!(lab.count("landed", Some(&change)), 2);
    assert_eq!(lab.count("reverted", Some(&change)), 1);

    // Then `refs/aigit/main` is directly moved back to `start` outside aigit.
    lab.git(&lab.repo(), &["update-ref", MAIN, &start]);
    let shown = lab.quiet(&lab.repo(), &["show", &change]);
    assert_eq!(lab.main(), start);
    assert!(shown["landed"].as_array().unwrap().is_empty(), "{shown}");

    // The rest of the change lands with everything in it, not only what came after the first part.
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    assert_eq!(lab.on_main("a.txt"), "a");
    assert_eq!(lab.on_main("b.txt"), "b");
    assert_eq!(lab.commits_on_main(), 2);
}

// 旧版本建的中心没有后来才加的表：打开时补上，照常工作。
#[test]
fn a_center_made_by_an_older_version_gets_the_newer_table() {
    let lab = Lab::new("older");
    let db = lab.data().join("state.db");
    let tables = || -> i64 {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='diffs'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(tables(), 1);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE diffs; PRAGMA user_version=0;")
        .unwrap();
    assert_eq!(tables(), 0);

    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(tables(), 1);
}

// 旧版本建的中心缺少新增索引：打开时 `schema_mark` 不同，自动补建全部 5 条索引。
#[test]
fn an_older_center_gains_the_new_indexes_on_open() {
    let lab = Lab::new("older-indexes");
    let db_path = lab.data().join("state.db");
    let expected = [
        "changes_state",
        "queue_change",
        "queue_candidate",
        "queue_reverts",
        "conflicts_b",
    ];
    let present = || -> usize {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        expected
            .iter()
            .filter(|name| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                    [*name],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap()
            })
            .count()
    };
    assert_eq!(present(), expected.len());
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "DROP INDEX changes_state;
             DROP INDEX queue_change;
             DROP INDEX queue_candidate;
             DROP INDEX queue_reverts;
             DROP INDEX conflicts_b;
             PRAGMA user_version=1100204805;",
        )
        .unwrap();
    assert_eq!(present(), 0);

    lab.ok(&lab.repo(), &["ls"]);
    assert_eq!(
        present(),
        expected.len(),
        "opening an older center must recreate all 5 indexes"
    );
}

// 发布记下了、这个目录没来得及记住就断了，之后别人又接着发了一版：作者再发布时，
// 不把别人那一版当成自己的，也不拿自己的旧内容盖在它上面。
#[test]
fn a_helpers_version_is_not_taken_for_ones_own() {
    let lab = Lab::new("recall");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    let died = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_FAILPOINT", "after_version")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let change = lab.change(&w);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["versions"], 1, "{shown}");
    let v1 = shown["version"]["commit"].as_str().unwrap().to_string();
    let base = lab.main();
    let helped = helper_version(&lab, &change, &v1, &base, "g.txt", "helped\n");
    let accepted = lab.request(json!({
        "op": "publish", "change": change, "commit": helped, "expect": {"latest": v1}
    }));
    assert_eq!(accepted.code, 0, "{}", accepted.out);

    // The author's files are what the first version says: nothing new to record.
    let again = lab.ok(&w, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["versions"], 2, "{shown}");
    assert_eq!(shown["version"]["commit"], helped.as_str());

    // An edit made without the helper's version is refused, as it always was.
    lab.set_line(&w, "f.txt", 9, "nine");
    let refused = lab.run(&w, &["publish"], &[], None);
    assert_eq!(refused.json["error"], "changed", "{}", refused.out);
    assert_eq!(lab.ok(&lab.repo(), &["show", &change])["versions"], 2);

    // sync takes the helper's version into the files, then records the edit on top.
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.read(&w, "g.txt"), "helped\n");
    assert_eq!(lab.line(&w, "f.txt", 2), "one");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine");
    assert_eq!(r["status"]["versions"], 3, "{r}");
}

// 后来的一版记下了、目录没来得及记住就断了：再发布一次，不报“版本旧了”，也不多出一版。
#[test]
fn a_later_publish_that_died_is_noted_by_the_next() {
    let lab = Lab::new("recall-later");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    lab.ok(&w, &["publish"]);
    lab.set_line(&w, "f.txt", 2, "two");
    let died = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_FAILPOINT", "after_version")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    // A commit made in another second is another commit.
    common::next_second();
    let again = lab.ok(&w, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 2, "{again}");

    lab.set_line(&w, "f.txt", 2, "three");
    let next = lab.ok(&w, &["publish"]);
    assert!(next["published"].is_string(), "{next}");
    assert_eq!(next["status"]["versions"], 3, "{next}");
}

// 有人用 git 把原主干并到另一条线的第二父提交下（原主干仍是新主干的后代）：
// 算往前走（rewritten=false），两边够得着的落地都算生效。
#[test]
fn a_main_whose_first_parent_line_was_swapped_is_read_again() {
    let lab = Lab::new("swapped");
    let repo = lab.repo();
    let root = lab.main();
    let (_wb, change_b, _) = queued(&lab, "wb", 9, "from b");
    lab.ok(&repo, &["queue", "run"]);
    let b = lab.main();
    lab.git(&repo, &["update-ref", MAIN, &root]);
    lab.quiet(&repo, &["status"]);
    let (_wa, change_a, _) = queued(&lab, "wa", 2, "from a");
    lab.quiet(&repo, &["queue", "run"]);
    let a = lab.main();
    let landed_of = |change: &str| {
        lab.quiet(&repo, &["show", change])["landed"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(landed_of(&change_a).len(), 1);
    assert!(landed_of(&change_b).is_empty());

    // b's line becomes the first-parent line; a's comes in as the second parent.
    lab.git(&repo, &["switch", "-q", "--detach", &b]);
    lab.git(&repo, &["merge", "-q", "--no-ff", "-m", "swap", &a]);
    let tip = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", MAIN, &tip, &a]);
    lab.git(&repo, &["switch", "-q", "main"]);
    assert_eq!(lab.main_line("f.txt", 2), "from a");
    assert_eq!(lab.main_line("f.txt", 9), "from b");

    let of_b = landed_of(&change_b);
    assert_eq!(of_b.len(), 1, "{of_b:?}");
    assert_eq!(of_b[0]["main"], b.as_str());
    let of_a = landed_of(&change_a);
    assert_eq!(of_a.len(), 1, "side-branch landing remains live: {of_a:?}");
    assert_eq!(of_a[0]["main"], a.as_str());
    assert_eq!(lab.count("landed", Some(&change_a)), 1);
    let moves: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert_eq!(moves.last().unwrap()["data"]["rewritten"], false);

    // And work goes on from there.
    let w = lab.connect("w3");
    lab.set_line(&w, "f.txt", 5, "five");
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 读主干的时候总有别人抢先记下更新的主干：改成拿着库读，照样读得对。
#[test]
fn main_read_with_the_database_held_is_read_the_same() {
    let mut lab = Lab::new("held-main");
    lab.env.push(("AIGIT_TEST_HELD".into(), "1".into()));
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab.settle();
    assert_eq!(lab.commits_on_main(), 3);
    lab.settle();

    // A commit made with plain git on the branch main, then direct `update-ref` rewrites main.
    let before_plain = lab.main();
    lab.write(&repo, "plain.txt", "plain\n");
    lab.git(&repo, &["add", "plain.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "plain"]);
    lab.ok(&repo, &["status"]);
    lab.settle();
    let plain = lab.main();
    assert_eq!(plain, lab.branch_main());
    let plain_tree = lab.git(&repo, &["rev-parse", &format!("{plain}^{{tree}}")]);
    let rewritten = lab.git(
        &repo,
        &[
            "commit-tree",
            &plain_tree,
            "-p",
            &before_plain,
            "-m",
            "plain, said again",
        ],
    );
    assert_ne!(rewritten, plain);
    lab.git(&repo, &["update-ref", MAIN, &rewritten]);
    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["main"], lab.main());
    assert_eq!(lab.read(&w1, "plain.txt"), "plain\n");
    let moves: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert!(moves.iter().any(|e| e["data"]["rewritten"] == true));
    assert_eq!(lab.count("landed", None), 2, "each landing announced once");

    lab.set_line(&w1, "f.txt", 5, "five");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 读主干读到一半时别人记下了更新的主干：先读到的旧位置不能盖掉已经记好的，不制造一次并未发生的改写。
#[test]
fn an_old_look_at_main_does_not_undo_what_was_recorded_since() {
    let lab = Lab::new("old-look");
    lab.no_follow();
    let repo = lab.repo();
    let (_w, change, _entry) = queued(&lab, "w1", 2, "two");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("main_read={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(r#"{"protocol":2,"op":"main"}"#),
            )
        });
        lab.wait_until("the request to have begun to look", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point main_read was never reached"
        );
        lab.quiet(&repo, &["queue", "run"]);
        while !looking.is_finished() {
            let _ = std::fs::write(gate.join("go"), "");
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.count("landed", Some(&change)), 1);
    let rewrites = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced" && e["data"]["rewritten"] == true)
        .count();
    assert_eq!(rewrites, 0);
}

// 27. 首次发布记下后进程中断，随后直接 sync（文件未改或已继续改）都不重复记旧版。
#[test]
fn a_first_publish_that_died_is_noted_by_sync() {
    for edit in [false, true] {
        let lab = Lab::new("died-publishing");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let env = [
            ("AIGIT_FAILPOINT", "after_version"),
            ("AIGIT_NO_RUNNER", "1"),
        ];
        let died = lab.run(&w, &["publish"], &env, None);
        assert_eq!(died.code, 86, "{} {}", died.out, died.err);
        common::next_second();
        if edit {
            lab.write(&w, "g.txt", "more\n");
        }
        let again = lab.ok(&w, &["sync"]);
        assert_eq!(again["published"].is_string(), edit, "{again}");
        assert_eq!(
            again["status"]["versions"],
            if edit { 2 } else { 1 },
            "{again}"
        );
        let r = lab.ok(&w, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.on_main("g.txt"), if edit { "more" } else { "g" });
    }
}

// 提交说明非末尾段落里的伪 Aigit-* 行不算落地（只认末尾 trailer 段落）。
#[test]
fn non_trailer_aigit_lines_in_plain_commit_are_ignored() {
    let lab = Lab::new("non-trailer");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "edit");
    let ver = lab.quiet(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch = lab.change(&w);
    let repo = lab.repo();
    lab.write(&repo, "g.txt", "changed\n");
    lab.git(&repo, &["add", "g.txt"]);
    let msg = format!("subject\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n\nfooter: plain");
    lab.git(&repo, &["commit", "-q", "-m", &msg]);
    let show = lab.ok(&repo, &["show", &ch]);
    assert!(
        show["landed"].as_array().unwrap().is_empty(),
        "non-trailer Aigit-* lines must not count as landed: {show}"
    );
}
