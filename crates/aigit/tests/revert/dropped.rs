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
    assert!(said.contains("有 2 个别的目录已经并过这些内容"), "{said}");
    assert!(
        said.contains(&format!("aigit revert --to {}", &before[..12])),
        "{said}"
    );
    // w1 that landed it and w2 that took it in.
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
        r.err.contains("有 2 个别的目录已经并过这些内容"),
        "fallback carrier count must match hook: {}",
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
    // What an aigit from before the line about branches wrote.
    let hook = repo.join(".git/hooks/reference-transaction");
    let now = std::fs::read_to_string(&hook).unwrap();
    let old: String = now
        .lines()
        .filter(|line| !line.contains("only refs/heads/"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(old, now);
    std::fs::write(&hook, &old).unwrap();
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
