//! Regression tests for real-index (`<gitdir>/index`) stat refresh whenever
//! `workdir/write` writes worktree files without changing index entries
//! (same-HEAD `abandon`, `already_there` staged `sync`, and file-only `WriteStep`
//! rollback), while keeping unrelated dirty/untracked files and concurrent
//! `git add` edits intact.
mod common;

use common::{LINES, Lab, landed, next_second};
use std::fs;
use std::path::Path;

fn assert_clean_stat(lab: &Lab, dir: &Path, path: &str) {
    let diff = lab.git(dir, &["diff-files", "--name-only"]);
    assert!(
        !diff.lines().any(|l| l == path),
        "`git diff-files` false-positive on {path} in {}:\n{diff}",
        dir.display()
    );
    let dbg = lab.git(dir, &["ls-files", "--debug", path]);
    assert!(!dbg.contains("ctime: 0:0"), "zero ctime on {path}:\n{dbg}");
    assert!(!dbg.contains("mtime: 0:0"), "zero mtime on {path}:\n{dbg}");
    assert!(!dbg.contains("size: 0\t"), "zero size on {path}:\n{dbg}");
}

#[test]
fn abandon_unstaged_edit_refreshes_real_index_stat_across_second_boundary() {
    let lab = Lab::new("stat-abandon-unstaged");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Linked worktree with split-index enabled and main checkout alike.
    lab.git(&w1, &["update-index", "--split-index"]);
    for dir in [&w1, &repo] {
        lab.set_line(dir, "f.txt", 3, "to-abandon");
        lab.ok(dir, &["publish"]);
        next_second();
        lab.ok(dir, &["abandon"]);
        assert_clean_stat(&lab, dir, "f.txt");
        assert_eq!(lab.read(dir, "f.txt"), LINES);
    }
    assert!(
        !lab.git(&w1, &["rev-parse", "--shared-index-path"])
            .is_empty(),
        "split index layout must be preserved on stat-only refresh"
    );
}

#[test]
fn sync_with_already_staged_incoming_refreshes_stat_and_keeps_unrelated_dirty() {
    let lab = Lab::new("stat-sync-already-staged");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));

    // b lands f.txt line 2 = peer-v2.
    lab.set_line(&b, "f.txt", 2, "peer-v2");
    assert!(landed(&lab.ok(&b, &["land", "-m", "peer v2"])));

    // a stages the exact incoming content of f.txt, then reverts worktree f.txt
    // to base so `sync` rewrites f.txt on disk while `records` is empty (`already_there`).
    // Unrelated dirty g.txt and untracked file must stay unstaged.
    lab.set_line(&a, "f.txt", 2, "peer-v2");
    lab.git(&a, &["add", "f.txt"]);
    lab.write(&a, "f.txt", LINES);
    lab.set_line(&a, "g.txt", 1, "g-dirty-unstaged");
    lab.write(&a, "local_dirty.txt", "keep-unstaged\n");

    next_second();
    lab.ok(&a, &["sync"]);

    assert_clean_stat(&lab, &a, "f.txt");
    let porcelain = lab.git(&a, &["status", "--porcelain"]);
    assert!(porcelain.contains(" M g.txt"), "{porcelain}");
    assert!(porcelain.contains("?? local_dirty.txt"), "{porcelain}");
    assert!(!porcelain.contains("f.txt"), "{porcelain}");
}

#[test]
fn rollback_after_merge_files_crash_refreshes_stat_and_keeps_unrelated_dirty() {
    let lab = Lab::new("stat-rollback-merge-files");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));

    lab.set_line(&b, "f.txt", 2, "peer-v2");
    assert!(landed(&lab.ok(&b, &["land", "-m", "peer v2"])));

    lab.set_line(&a, "g.txt", 1, "g-dirty-unstaged");
    lab.write(&a, "local_dirty.txt", "keep-unstaged\n");

    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(crash.code, 86, "{}", crash.out);
    assert_eq!(lab.line(&a, "f.txt", 2), "peer-v2");

    next_second();
    // Recovery via `publish` rolls back f.txt from peer-v2 to base with `step.index == None`.
    lab.ok(&a, &["publish"]);

    assert_eq!(lab.read(&a, "f.txt"), LINES);
    assert_clean_stat(&lab, &a, "f.txt");
    let porcelain = lab.git(&a, &["status", "--porcelain"]);
    assert!(porcelain.contains(" M g.txt"), "{porcelain}");
    assert!(porcelain.contains("?? local_dirty.txt"), "{porcelain}");
    assert!(!porcelain.contains("f.txt"), "{porcelain}");
}

#[test]
fn abandon_stat_only_refresh_does_not_clobber_concurrent_git_add() {
    let lab = Lab::new("stat-abandon-concurrent-add");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 3, "to-abandon");

    let gate = lab.root.join("before_index_write");
    fs::create_dir(&gate).unwrap();
    let pause = format!("before_index_write={}", gate.display());
    let result = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &a,
                &["abandon"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("before_index_write", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());
        assert_eq!(lab.read(&a, "f.txt"), LINES);
        lab.write(&a, "g.txt", "concurrent-stage\n");
        lab.git(&a, &["add", "g.txt"]);
        fs::write(gate.join("go"), "").unwrap();
        running.join().unwrap()
    });
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    assert_eq!(lab.git(&a, &["show", ":g.txt"]), "concurrent-stage");
    lab.quiet(&a, &["publish"]);
    assert_eq!(lab.git(&a, &["show", ":g.txt"]), "concurrent-stage");
    assert_eq!(lab.line(&a, "f.txt", 3), "to-abandon");
}
