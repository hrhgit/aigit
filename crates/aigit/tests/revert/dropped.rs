//! Main put back with git, and a directory that had taken in what was
//! dropped (docs/core/main-branch.md, "退回主干";
//! docs/core/acceptance.md #139, #143).
use crate::common::Lab;
use serde_json::Value;
use std::path::PathBuf;

/// w1 lands line 2. w2 has a change of its own (line 8), published on a
/// main that has that landing. Returns w1, w2, w2's change, and the main
/// before the landing.
fn landed_and_taken_in(lab: &Lab) -> (PathBuf, PathBuf, String, String) {
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    lab.set_line(&w2, "f.txt", 8, "eight");
    lab.quiet(&w2, &["sync"]);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two", "w2 took the landing in");
    let change = lab.change(&w2);
    (w1, w2, change, before)
}

fn dropped(lab: &Lab) -> Vec<Value> {
    let of = |e: &Value| e["kind"] == "landings_dropped";
    lab.events().into_iter().filter(of).collect()
}

#[test]
fn what_was_put_back_with_git_comes_back_with_the_next_landing_and_is_told() {
    let lab = Lab::new("dropped-back");
    let (_w1, w2, change, before) = landed_and_taken_in(&lab);
    let landing = lab.main();
    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    let said = lab.text(&repo, &["ls"]);
    assert_eq!(lab.main(), before, "main followed the branch back");
    // The person who put it back was told by git's hook, not again here.
    assert!(!said.contains("丢下了"), "{said}");

    let told = dropped(&lab);
    assert_eq!(told.len(), 1, "{told:?}");
    let d = &told[0]["data"];
    assert_eq!(d["main"], before.as_str());
    assert_eq!(d["landings"][0]["landing"], landing.as_str());
    assert_eq!(d["landings"][0]["paths"][0], "f.txt");
    assert_eq!(d["carriers"][0]["change"], change.as_str(), "{d}");
    assert_eq!(d["carriers"][0]["landings"][0], landing.as_str());

    // w2 is told as long as it has them.
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["carried"][0]["landing"], landing.as_str(), "{st}");
    let words = lab.text(&w2, &["status"]);
    assert!(words.contains("下次落地会把它们带回主干"), "{words}");
    assert!(words.contains("git revert --no-edit"), "{words}");
    // A directory that never took it in is not.
    let w3 = lab.connect("w3");
    assert_eq!(lab.ok(&w3, &["status"])["carried"], serde_json::json!([]));

    // Reading main again does not say it again.
    lab.quiet(&repo, &["ls"]);
    assert_eq!(dropped(&lab).len(), 1);

    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
    assert_eq!(lab.main_line("f.txt", 2), "two", "brought back");
    // Back in main: nothing more to say.
    assert_eq!(lab.ok(&w2, &["status"])["carried"], serde_json::json!([]));
}

#[test]
fn taken_out_by_git_revert_in_the_directory_it_stays_out() {
    let lab = Lab::new("dropped-out");
    let (_w1, w2, _change, before) = landed_and_taken_in(&lab);
    let landing = lab.main();
    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);
    lab.git(&w2, &["stash", "-q"]);
    lab.git(&w2, &["revert", "--no-edit", &landing]);
    lab.git(&w2, &["stash", "pop", "-q"]);
    assert_eq!(lab.ok(&w2, &["status"])["carried"], serde_json::json!([]));
    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 2), "2", "not brought back");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

#[test]
fn put_back_with_aigit_revert_to_it_does_not_come_back() {
    let lab = Lab::new("dropped-revert-to");
    let (_w1, w2, _change, before) = landed_and_taken_in(&lab);
    let repo = lab.repo();
    let r = lab.ok(&repo, &["revert", "--to", &before]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert!(dropped(&lab).is_empty(), "nothing dropped: history is kept");
    assert_eq!(lab.ok(&w2, &["status"])["carried"], serde_json::json!([]));
    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
    assert_eq!(lab.main_line("f.txt", 2), "2", "taken out of w2 as well");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
}

#[test]
fn the_one_who_puts_main_back_is_told_when_landings_are_dropped() {
    let lab = Lab::new("dropped-hook");
    let (_w1, _w2, _change, before) = landed_and_taken_in(&lab);
    let repo = lab.repo();
    let said = lab.git_said(&repo, &["reset", "--hard", &before]);
    assert!(said.contains("丢下了 1 次落地（f.txt）"), "{said}");
    assert!(said.contains("有 1 个别的目录已经并过这些内容"), "{said}");
    assert!(
        said.contains(&format!("aigit revert --to {}", &before[..12])),
        "{said}"
    );
    // Only w2's change is open (kernel carrier definition; closed w1 is not counted).
    // Told there: the command that takes main back does not say it again.
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(!r.err.contains("丢下了"), "{}", r.err);
    assert_eq!(dropped(&lab).len(), 1);
}

#[test]
fn moves_that_drop_no_landing_are_not_told_of() {
    let lab = Lab::new("dropped-quiet");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    // Forward, with git.
    lab.set_line(&repo, "f.txt", 5, "five");
    let said = lab.git_said(&repo, &["commit", "-am", "by git"]);
    assert!(!said.contains("aigit："), "{said}");
    lab.quiet(&repo, &["ls"]);
    // Back over a commit of git's own only.
    let said = lab.git_said(&repo, &["reset", "--hard", "HEAD~1"]);
    assert!(!said.contains("丢下了"), "{said}");
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(!r.err.contains("丢下了"), "{}", r.err);
    assert!(dropped(&lab).is_empty());
    // Another branch going back drops nothing from main.
    lab.git(&repo, &["branch", "other"]);
    let said = lab.git_said(&repo, &["branch", "-f", "other", "HEAD~1"]);
    assert!(!said.contains("丢下了"), "{said}");
    // Switched off with the post-commit hook's switch: not told either.
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    let said = lab.git_said(&repo, &["reset", "--hard", "HEAD~1"]);
    assert!(!said.contains("丢下了"), "{said}");
}

#[test]
fn without_the_hook_the_next_command_tells() {
    let lab = Lab::new("dropped-no-hook");
    let (_w1, _w2, _change, before) = landed_and_taken_in(&lab);
    let repo = lab.repo();
    std::fs::remove_file(repo.join(".git/hooks/reference-transaction")).unwrap();
    let said = lab.git_said(&repo, &["reset", "--hard", &before]);
    assert!(!said.contains("丢下了"), "{said}");
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(r.err.contains("丢下了 1 次落地（f.txt）"), "{}", r.err);
    assert!(
        r.err.contains("有 1 个别的目录已经并过这些内容"),
        "fallback carrier count must match hook and event: {}",
        r.err
    );
    assert!(r.err.contains("aigit revert --to"), "{}", r.err);
    // Once.
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(!r.err.contains("丢下了"), "{}", r.err);
}

#[test]
fn a_hook_that_was_there_still_gets_every_call() {
    let lab = Lab::empty("dropped-orig");
    let repo = lab.repo();
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap_or(());
    lab.git(
        &lab.root,
        &["init", "-q", "-b", "main", repo.to_str().unwrap()],
    );
    let seen = lab.root.join("seen.txt");
    let hook = repo.join(".git/hooks/reference-transaction");
    crate::common::write_exec(
        &hook,
        &format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\ncat >> '{}'\n",
            seen.display(),
            seen.display()
        ),
    );
    lab.write(&repo, "f.txt", "1\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    let r = lab.ok(&repo, &["init"]);
    assert_eq!(r["main_hook"]["moved"], "installed", "{r}");
    assert_eq!(
        r["main_hook"]["moved_orig"], "reference-transaction.aigit-orig",
        "{r}"
    );
    assert!(
        repo.join(".git/hooks/reference-transaction.aigit-orig")
            .exists()
    );
    std::fs::write(&seen, "").unwrap();
    lab.write(&repo, "f.txt", "2\n");
    lab.git(&repo, &["commit", "-q", "-am", "two"]);
    let got = std::fs::read_to_string(&seen).unwrap();
    assert!(got.contains("committed"), "{got}");
    assert!(got.contains("refs/heads/main"), "{got}");
    // Run again: not installed twice.
    assert_eq!(lab.ok(&repo, &["init"])["main_hook"]["moved"], "existing");
}

#[test]
fn init_writes_an_older_hook_of_ours_again() {
    let lab = Lab::empty("dropped-upgrade");
    let repo = lab.repo();
    lab.git(
        &lab.root,
        &["init", "-q", "-b", "main", repo.to_str().unwrap()],
    );
    lab.write(&repo, "f.txt", "1\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    lab.ok(&repo, &["init"]);
    // What an older aigit wrote (with legacy BRANCHES_ONLY comment and no config).
    let hook = repo.join(".git/hooks/reference-transaction");
    let now = std::fs::read_to_string(&hook).unwrap();
    let old = format!("{now}# aigit: only refs/heads/ moves are looked at\n");
    assert_ne!(old, now);
    std::fs::write(&hook, &old).unwrap();
    lab.git(
        &repo,
        &["config", "--local", "--unset", "aigit.mainHookChained"],
    );
    let r = lab.ok(&repo, &["init"]);
    assert_eq!(r["main_hook"]["moved"], "upgraded", "{r}");
    assert_eq!(r["main_hook"]["state"], "existing", "{r}");
    assert_eq!(std::fs::read_to_string(&hook).unwrap(), now);
    assert!(
        !repo
            .join(".git/hooks/reference-transaction.aigit-orig")
            .exists()
    );
    assert_eq!(lab.ok(&repo, &["init"])["main_hook"]["moved"], "existing");
}

// dropped::carried 在只读 status 下不写 merges 表；内容回到主干后 dropped 记录被自动清理。
#[test]
fn dropped_rows_are_pruned_and_status_does_not_mutate_merges_cache() {
    let lab = Lab::new("dropped-prune-ro");
    let (_w1, w2, _change, before) = landed_and_taken_in(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);

    // Clear merges cache so carried() hits a cold cache during read-only status.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM merges", []).unwrap();
    let dropped_before: i64 = db
        .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dropped_before, 1);
    drop(db);

    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["carried"].as_array().unwrap().len(), 1, "{st}");

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let merges_after_status: i64 = db
        .query_row("SELECT COUNT(*) FROM merges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        merges_after_status, 0,
        "read-only status must not write to merges table"
    );
    drop(db);

    // Once w2 lands and brings the dropped content back to main, dropped is pruned.
    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let dropped_after: i64 = db
        .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dropped_after, 0, "resolved dropped row must be pruned");
}

// 主干退回后出现与被丢落地同一行冲突的无关提交（且另一文件仍停在 before）时，
// 不应误判“主干已拿回内容”而提前删掉 dropped 追踪；部分拿回同样保留，全部拿回后才清理。
#[test]
fn unrelated_conflicting_edit_on_main_does_not_drop_tracked_landing() {
    let lab = Lab::new("dropped-conflict-bug");
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 lands changes to two files: f.txt line 2 and extra.txt.
    lab.set_line(&w1, "f.txt", 2, "from-L");
    lab.write(&w1, "extra.txt", "extra-from-L\n");
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    let landing = lab.main();
    lab.settle();

    // w2 syncs so it carries L in its HEAD and files.
    lab.quiet(&w2, &["sync"]);
    assert_eq!(lab.line(&w2, "f.txt", 2), "from-L");
    assert_eq!(lab.read(&w2, "extra.txt"), "extra-from-L\n");

    // Reset main back to `before`, recording L in `dropped`.
    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);

    let dropped_count = || -> i64 {
        rusqlite::Connection::open(lab.data().join("state.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(dropped_count(), 1);

    // 1. Unrelated commit on main edits the same line of f.txt while extra.txt stays at `before`.
    lab.set_line(&repo, "f.txt", 2, "unrelated-on-main");
    lab.git(&repo, &["commit", "-q", "-am", "unrelated edit on f.txt"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        dropped_count(),
        1,
        "unrelated conflicting edit on main must not delete dropped row"
    );
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(
        st["carried"].as_array().unwrap().len(),
        1,
        "carrier must still be warned after unrelated conflicting edit: {st}"
    );
    assert_eq!(st["carried"][0]["landing"], landing.as_str());

    // 2. Partial restoration (extra.txt restored, f.txt still unrelated) must still keep tracking.
    lab.write(&repo, "extra.txt", "extra-from-L\n");
    lab.git(&repo, &["add", "extra.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "partial restore"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(dropped_count(), 1, "partial restore must keep dropped row");
    assert_eq!(
        lab.ok(&w2, &["status"])["carried"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. Full content restoration (plus another unrelated line) resolves and prunes L.
    lab.set_line(&repo, "f.txt", 2, "from-L");
    lab.set_line(&repo, "f.txt", 9, "extra-main-line");
    lab.git(&repo, &["commit", "-q", "-am", "restore L content"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(dropped_count(), 0, "full content restoration must prune L");
    assert_eq!(lab.ok(&w2, &["status"])["carried"], serde_json::json!([]));

    // 4. Single-file variant: main edits the exact same line to a different value.
    let before2 = lab.main();
    lab.quiet(&w1, &["sync"]);
    lab.set_line(&w1, "f.txt", 5, "single-L");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    lab.quiet(&w2, &["sync"]);
    lab.git(&repo, &["reset", "-q", "--hard", &before2]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(dropped_count(), 1);
    lab.set_line(&repo, "f.txt", 5, "single-other");
    lab.git(
        &repo,
        &["commit", "-q", "-am", "unrelated single-file edit"],
    );
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        dropped_count(),
        1,
        "single-file conflicting edit on main must not drop tracked landing"
    );
    assert_eq!(
        lab.ok(&w2, &["status"])["carried"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn traced_merge_trees(lab: &Lab, dir: &std::path::Path, name: &str, args: &[&str]) -> usize {
    let trace = lab.root.join(name);
    std::fs::create_dir_all(&trace).unwrap();
    let traced = [
        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ("AIGIT_NO_RUNNER", "1"),
    ];
    let r = lab.run(dir, args, &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let mut count = 0;
    for file in std::fs::read_dir(&trace).unwrap() {
        for line in std::fs::read_to_string(file.unwrap().path())
            .unwrap()
            .lines()
        {
            let ev: Value = serde_json::from_str(line).unwrap();
            if ev["event"] != "start" {
                continue;
            }
            if ev["argv"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a.as_str() == Some("merge-tree"))
            {
                count += 1;
            }
        }
    }
    count
}

// 内置 git 库下，存在多条 dropped 记录时，携带目录的 status、主干无关推进和原样重落
// 经树条目比对短路，不触发 git merge-tree 风暴；高竞争持锁分支也不在写锁内起 merge-tree。
#[test]
fn dropped_checks_avoid_merge_tree_storm_with_library() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("dropped-no-storm");
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    for i in 0..5 {
        lab.write(&w1, &format!("d{i}.txt"), &format!("val {i}\n"));
        assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
        lab.settle();
    }
    lab.quiet(&w2, &["sync"]);

    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);
    // Clear merges cache so any merge3 fallback would spawn git merge-tree.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM merges", []).unwrap();
    drop(db);

    // 1. Carrier status must report all 5 dropped landings with 0 merge-tree processes.
    let st = lab.quiet(&w2, &["status", "--no-plugins"]);
    assert_eq!(st["carried"].as_array().unwrap().len(), 5, "{st}");
    assert_eq!(
        traced_merge_trees(&lab, &w2, "t-status", &["status", "--no-plugins"]),
        0,
        "carrier status should short-circuit via gix tree entries"
    );

    // 2. Unrelated main commit -> dropped::resolved runs with 0 merge-tree processes.
    lab.write(&repo, "unrelated.txt", "hello\n");
    lab.git(&repo, &["add", "unrelated.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "unrelated"]);
    assert_eq!(
        traced_merge_trees(&lab, &repo, "t-unrelated", &["ls"]),
        0,
        "unrelated main advance should short-circuit via gix tree entries"
    );

    // 3. Exact re-land of d0.txt -> resolved with 0 merge-tree processes, pruned from 5 to 4.
    lab.write(&repo, "d0.txt", "val 0\n");
    lab.git(&repo, &["add", "d0.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "reland d0"]);
    assert_eq!(
        traced_merge_trees(&lab, &repo, "t-reland", &["ls"]),
        0,
        "exact re-land should short-circuit via gix tree entries"
    );
    let left: i64 = rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 4, "d0.txt should be pruned while d1..d4 remain");
}

// #27：携带目录在被丢落地改过的文件的不相邻行继续修改并提交后，status 仍说它携带该落地。
// 文件内容怎么合并由 git merge-tree 判断（不在进程内猜文本），只读的 status 不写合并缓存。
#[test]
fn carrier_disjoint_edit_on_dropped_file_is_still_carried() {
    let lab = Lab::new("dropped-carrier-disjoint");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let init = (0..12).map(|i| format!("line-{i}\n")).collect::<String>();
    lab.write(&w1, "shared.txt", &init);
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let before = lab.main();

    // Landing modifies line 1, then gets dropped by git reset on main.
    let landed = init.replace("line-1\n", "LANDED-1\n");
    lab.write(&w1, "shared.txt", &landed);
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    lab.quiet(&w2, &["sync"]);

    // Carrier w2 modifies a disjoint line (line 10) and commits on its branch.
    let carried_edit = landed.replace("line-10\n", "LOCAL-10\n");
    lab.write(&w2, "shared.txt", &carried_edit);
    lab.git(&w2, &["add", "shared.txt"]);
    lab.git(&w2, &["commit", "-q", "-m", "local disjoint edit"]);

    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM merges", []).unwrap();
    drop(db);

    let mt = traced_merge_trees(&lab, &w2, "t-disjoint", &["status", "--no-plugins"]);
    assert!(
        mt <= 2,
        "carried and on-main checks are one merge each: {mt}"
    );
    let st = lab.quiet(&w2, &["status", "--no-plugins"]);
    assert_eq!(st["carried"].as_array().unwrap().len(), 1, "{st}");
    let cached: i64 = rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM merges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cached, 0, "read-only status must not write merges cache");
}

// #18：高竞争持锁路径（AIGIT_TEST_HELD=1）记下主干时跳过 dropped::resolved，
// 下一次无竞争 reconcile 即使主干未再前进也应在锁外补清已恢复的 dropped 行。
#[test]
fn deferred_dropped_cleanup_runs_on_next_uncontended_reconcile() {
    let lab = Lab::new("dropped-held-defer");
    let before = lab.main();
    let w1 = lab.connect("w1");
    lab.write(&w1, "d.txt", "val\n");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();

    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);
    let count_dropped = || -> i64 {
        rusqlite::Connection::open(lab.data().join("state.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count_dropped(), 1);

    // Restore content on `refs/aigit/main`, then run a single `reconcile` via the
    // contended held-lock path (`op: main` invokes `reconcile` once without `mirror`).
    lab.write(&repo, "d.txt", "val\n");
    lab.git(&repo, &["add", "d.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "restore d"]);
    let restored = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &restored]);
    let req = serde_json::json!({"op": "main"}).to_string();
    let held = lab.run(
        &repo,
        &["request"],
        &[("AIGIT_TEST_HELD", "1"), ("AIGIT_NO_RUNNER", "1")],
        Some(&req),
    );
    assert_eq!(held.code, 0, "{} {}", held.out, held.err);
    assert_eq!(
        count_dropped(),
        1,
        "contended held-lock path must defer dropped::resolved"
    );

    // Read-only `op: main` leaves deferred `dropped` untouched; the next write path prunes it.
    let next_ro = lab.run(&repo, &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&req));
    assert_eq!(next_ro.code, 0, "{} {}", next_ro.out, next_ro.err);
    assert_eq!(
        count_dropped(),
        1,
        "read-only op: main must not prune deferred dropped row"
    );
    let adv = serde_json::json!({"op": "advance", "commit": restored}).to_string();
    let next_w = lab.run(&repo, &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&adv));
    assert_eq!(next_w.code, 0, "{} {}", next_w.out, next_w.err);
    assert_eq!(
        count_dropped(),
        0,
        "next uncontended write-path reconcile must prune deferred dropped row"
    );
}
