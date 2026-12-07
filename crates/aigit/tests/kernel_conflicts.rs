//! Conflict detection and refresh recovery, event ordering, merge attributes,
//! and synthetic-commit merge fallback
//! (docs/core/acceptance.md #7, #13, #19, #27, #28, #111, #124;
//! docs/core/merge.md, docs/core/platforms.md).
mod common;

use common::{Lab, MAIN, strings};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

// 7. 冲突出现和消失各通知一次，不重复。
#[test]
fn conflicts_are_announced_once() {
    let lab = Lab::new("conflicts");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    let (c1, c2) = (lab.change(&w1), lab.change(&w2));

    let conflicts = seen["status"]["conflicts"].as_array().unwrap().clone();
    assert_eq!(conflicts.len(), 1, "{seen}");
    assert_eq!(conflicts[0]["with"], c1);
    assert_eq!(strings(&conflicts[0]["paths"]), ["f.txt"]);
    assert_eq!(lab.count("conflict_found", Some(&c1)), 1);
    assert_eq!(lab.count("conflict_found", Some(&c2)), 1);
    // The other side reads about it the next time it looks.
    let news = lab.ok(&w1, &["sync"])["events"].clone();
    assert!(
        news.as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "conflict_found" && e["data"]["with"] == c2),
        "{news}"
    );

    // More versions with the same conflict: no new announcement.
    lab.write(&w1, "g.txt", "g1\n");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    assert_eq!(lab.count("conflict_found", None), 2);
    assert_eq!(lab.count("conflict_cleared", None), 0);

    // One side moves away: cleared, once for each.
    lab.set_line(&w2, "f.txt", 2, "2");
    lab.set_line(&w2, "f.txt", 9, "nine");
    let calm = lab.ok(&w2, &["sync"]);
    assert!(calm["status"]["conflicts"].as_array().unwrap().is_empty());
    assert_eq!(lab.count("conflict_cleared", Some(&c1)), 1);
    assert_eq!(lab.count("conflict_cleared", Some(&c2)), 1);
    assert_eq!(lab.count("conflict_found", None), 2);

    // A conflict with main: found when main moves, shown, resolved by hand.
    let w3 = lab.connect("w3");
    lab.set_line(&w3, "f.txt", 2, "from w3");
    lab.ok(&w3, &["sync"]);
    let c3 = lab.change(&w3);
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    let with_main = |c: &str| {
        lab.events()
            .iter()
            .filter(|e| {
                e["kind"] == "conflict_found" && e["change"] == c && e["data"]["with"].is_null()
            })
            .count()
    };
    assert_eq!(with_main(&c3), 1);

    let blocked = lab.ok(&w3, &["sync"]);
    assert_eq!(strings(&blocked["pending"]), ["f.txt"]);
    assert_eq!(blocked["behind"], true);
    assert_eq!(
        lab.line(&w3, "f.txt", 2),
        "from w3",
        "a conflict changes no file"
    );
    assert_eq!(lab.read(&w3, "g.txt"), "g\n");
    let refused = lab.run(&w3, &["land"], &[], None);
    assert_eq!(refused.json["error"], "conflict");

    let marked = lab.ok(&w3, &["merge"]);
    assert_eq!(strings(&marked["unresolved"]), ["f.txt"]);
    let text = lab.read(&w3, "f.txt");
    assert!(
        text.contains("<<<<<<< ") && text.contains("from w3") && text.contains("from w1"),
        "{text}"
    );
    assert_eq!(lab.read(&w3, "g.txt"), "g1\n", "the rest of main came in");
    assert_eq!(
        lab.run(&w3, &["sync"], &[], None).json["error"],
        "unresolved"
    );
    assert_eq!(
        lab.run(&w3, &["publish"], &[], None).json["error"],
        "unresolved"
    );

    lab.write(&w3, "f.txt", &common::LINES.replace("2\n", "from both\n"));
    let fixed = lab.ok(&w3, &["sync"]);
    assert_eq!(fixed["behind"], false);
    assert!(
        fixed["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{fixed}"
    );
    assert_eq!(with_main(&c3), 1);
    let cleared = lab
        .events()
        .iter()
        .filter(|e| {
            e["kind"] == "conflict_cleared"
                && e["change"] == c3.as_str()
                && e["data"]["with"].is_null()
        })
        .count();
    assert_eq!(cleared, 1);
    assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "from both");
}

// 多个目录同时发布互相冲突的版本：每一对冲突每一方恰好通知一次。
#[test]
fn concurrent_conflicts_are_counted_once() {
    let lab = Lab::new("pairs");
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.set_line(w, "f.txt", 2, &format!("from {i}"));
    }
    std::thread::scope(|s| {
        for w in &dirs {
            let lab = &lab;
            s.spawn(move || {
                lab.ok(w, &["sync"]);
            });
        }
    });
    assert_eq!(
        lab.count("conflict_found", None),
        5 * 4,
        "ten pairs, each told to both sides once"
    );
    for w in &dirs {
        assert_eq!(
            lab.ok(w, &["status"])["status"]["conflicts"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
}

// 13. 事件序号严格递增，按序号读不丢不重。
#[test]
fn events_are_read_in_order() {
    let lab = Lab::new("events");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "a");
    lab.set_line(&w2, "f.txt", 2, "b");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    lab.ok(&w1, &["land"]);
    lab.settle();

    let all = lab.events();
    assert!(all.len() > 8);
    for (i, e) in all.iter().enumerate() {
        assert_eq!(e["seq"], i as i64 + 1, "no gaps, no repeats");
    }
    let mut paged = vec![];
    let mut since = 0;
    loop {
        let page = lab.ok(
            &lab.repo(),
            &["events", "--since", &since.to_string(), "--limit", "3"],
        );
        let events = page["events"].as_array().unwrap().clone();
        if events.is_empty() {
            break;
        }
        since = page["next"].as_i64().unwrap();
        paged.extend(events);
    }
    assert_eq!(paged, all);

    let c2 = lab.change(&w2);
    let mine = lab.ok(&lab.repo(), &["events", "--change", &c2])["events"].clone();
    assert!(
        mine.as_array()
            .unwrap()
            .iter()
            .all(|e| e["change"] == c2.as_str() || e["change"].is_null())
    );
    assert!(
        mine.as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "conflict_found")
    );
    // Asking for news that is not there yet returns after the wait, empty.
    let none = lab.ok(
        &lab.repo(),
        &["events", "--since", &since.to_string(), "--wait", "1"],
    );
    assert!(none["events"].as_array().unwrap().is_empty());
}

// 老版本的 git 不能直接合并三棵树：换一种做法，结果一样。
#[test]
fn merging_through_commits_gives_the_same_result() {
    let mut lab = Lab::new("synthetic");
    lab.env
        .push(("AIGIT_TEST_GIT_VERSION".into(), "2.38".into()));
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.set_line(&w1, "f.txt", 2, "a");
    lab.set_line(&w2, "f.txt", 2, "b");
    lab.set_line(&w3, "f.txt", 9, "c");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    assert_eq!(seen["status"]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(strings(&seen["status"]["conflicts"][0]["paths"]), ["f.txt"]);
    assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "a");
    assert_eq!(lab.main_line("f.txt", 9), "c");
    assert_eq!(strings(&lab.ok(&w2, &["sync"])["pending"]), ["f.txt"]);
}

// 19. 主干变了、或者有了新版本，冲突要重算。重算之前进程死了，下一个命令补上，
//     通知不丢也不重复。
#[test]
fn conflict_refresh_survives_an_interruption() {
    // Main moves under an open change.
    let lab = Lab::new("stale-main");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);
    lab.set_line(&lab.repo(), "f.txt", 2, "theirs");
    lab.git(&lab.repo(), &["commit", "-qam", "outside"]);
    let died = lab.run(
        &lab.repo(),
        &["ls"],
        &[("AIGIT_FAILPOINT", "after_main")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(
        strings(&shown["conflicts"][0]["paths"]),
        ["f.txt"],
        "{shown}"
    );
    assert_eq!(lab.count("conflict_found", Some(&change)), 1);
    lab.ok(&lab.repo(), &["ls"]);
    assert_eq!(lab.count("conflict_found", Some(&change)), 1);

    // A new version conflicts with another change.
    let lab = Lab::new("stale-version");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.quiet(&w1, &["publish"]);
    let first = lab.change(&w1);
    lab.set_line(&w2, "f.txt", 2, "two");
    let died = lab.run(
        &w2,
        &["publish"],
        &[
            ("AIGIT_FAILPOINT", "after_version"),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let shown = lab.ok(&lab.repo(), &["show", &first]);
    assert_eq!(shown["conflicts"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(lab.count("conflict_found", Some(&first)), 1);
    // The directory that died picks its version up again, and nothing is said
    // twice. Not even when the clock has moved on: the same content recorded
    // in another second would be another commit, and so another version.
    std::thread::sleep(Duration::from_millis(1100));
    let again = lab.quiet(&w2, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 1, "{again}");
    let again = lab.ok(&w2, &["sync"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 1, "{again}");
    assert_eq!(lab.count("conflict_found", Some(&first)), 1);
    // What is changed after that is a second version, following the first.
    lab.write(
        &w2, "g.txt", "more
",
    );
    let more = lab.ok(&w2, &["sync"]);
    assert!(more["published"].is_string(), "{more}");
    assert_eq!(more["status"]["versions"], 2, "{more}");

    // The same, when the first command afterwards is `sync`, and when the
    // files were changed before it.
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
        std::thread::sleep(Duration::from_millis(1100));
        if edit {
            lab.write(
                &w, "g.txt", "more
",
            );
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

#[test]
fn main_record_survives_a_conflict_refresh_error() {
    let lab = Lab::new("refresh-error");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    let published = lab.ok(&w, &["publish"]);
    let change = published["status"]["change"]["id"].as_str().unwrap();
    lab.set_line(&lab.repo(), "f.txt", 2, "theirs");
    lab.git(&lab.repo(), &["commit", "-qam", "outside"]);
    let next = lab.branch_main();
    lab.git(&lab.repo(), &["update-ref", MAIN, &next]);

    let first = lab.run(
        &lab.repo(),
        &["status"],
        &[("AIGIT_TEST_ERRORPOINT", "conflict_refresh")],
        None,
    );
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    assert!(
        first.err.contains("没能重算冲突：测试用冲突重算错误"),
        "{}",
        first.err
    );
    assert_eq!(first.json["main"], next);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let recorded: String = db
        .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(recorded, next);
    let owed = || {
        db.query_row("SELECT COUNT(*) FROM stale WHERE change_id=''", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(owed(), 1);
    let conflicts: i64 = db
        .query_row("SELECT COUNT(*) FROM conflicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(conflicts, 0);

    let recovered = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(strings(&recovered["conflicts"][0]["paths"]), ["f.txt"]);
    assert_eq!(owed(), 0);
}

// 冲突重算一次只让一个进程做。占着的那个迟迟不放：等一小会儿就自己算，不一直等下去。
#[test]
fn a_refresh_that_is_held_up_does_not_hold_the_others() {
    let lab = Lab::new("held");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let c1 = lab.change(&w1);

    let held = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lab.data().join("refresh.lock"))
        .unwrap();
    held.lock().unwrap();
    let start = Instant::now();
    let seen = lab.ok(&w2, &["sync"]);
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() > Duration::from_millis(1500),
        "it did wait for the one that was at it: {:?}",
        start.elapsed()
    );
    let conflicts = seen["status"]["conflicts"].as_array().unwrap().clone();
    assert_eq!(conflicts.len(), 1, "{seen}");
    assert_eq!(conflicts[0]["with"], c1);
    assert_eq!(lab.count("conflict_found", None), 2);

    drop(held);
    // Nothing was left owing: the next look finds the same.
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(
        st["status"]["conflicts"].as_array().unwrap().len(),
        1,
        "{st}"
    );
    assert_eq!(lab.count("conflict_found", None), 2);
}

// 合并看被合进去那一边提交的 .gitattributes，不看命令是在哪个目录里跑的：同样的三棵树，结果一样。
#[test]
fn a_merge_does_not_depend_on_where_the_command_runs() {
    let lab = Lab::new("attr-cwd");
    let repo = lab.repo();
    let exclude = repo.join(".git").join("info").join("exclude");
    std::fs::write(exclude, ".gitattributes\n").unwrap();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    lab.write(&w2, ".gitattributes", "f.txt merge=union\n");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.ok(&w2, &["publish"]);
    let c1 = lab.change(&w1);
    let r = lab.request(json!({"op": "status", "change": c1}));
    let found = r.json["conflicts"].as_array().map_or(0, Vec::len);
    assert_eq!(found, 1, "{}", r.out);
}
