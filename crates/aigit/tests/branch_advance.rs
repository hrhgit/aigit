//! Single branch-advance entry (`mirror::branch::advance`), reflog power-cut
//! recovery, leftover `following`/`merging` guards, lock contention under
//! non-English locale, `AlreadyThere` convergence, unified `take_in` trailer
//! rejection, and single-output mirror formatting (W01, W23, W25, kstream #13–#14).
mod common;

use common::{Lab, MAIN, landed, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn branch_seen(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row(
        "SELECT value FROM state WHERE key='branch_seen:main'",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn branch_note(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key='branch_note'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .filter(|s| !s.is_empty())
}

fn work_json_path(lab: &Lab, dir: &Path) -> std::path::PathBuf {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    Path::new(&gitdir).join("aigit-work.json")
}

// W01 #1 (blind spot): clean main checkout switches to `topic` during `follow_merge`;
// double `<gitdir>/HEAD` check catches it, rolls back `read-tree`, leaves `topic` and `main` at m0.
#[test]
fn clean_follow_switch_window_rolls_back_and_leaves_topic_untouched() {
    let lab = Lab::new("ba-clean-switch");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-clean-switch");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_merge={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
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
        lab.wait_until("follow paused before read-tree", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["switch", "-q", "-c", "topic"]);
        fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });

    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/topic"]), m0);
    assert_eq!(lab.branch_main(), m0);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.status(&repo), "");
}

// W01 #2: `publish` finishing a pending `merging` on main checkout switched to
// `topic` during `finalize_move_head` rolls back index on `topic` and leaves
// `refs/heads/main` unmoved.
#[test]
fn finalize_switch_window_rolls_back_index_and_leaves_main_unmoved() {
    let lab = Lab::new("ba-finalize-switch");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.no_follow();

    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_ne!(m1, m0);

    // Leave a settled `merging` record on `main` (conflict merge -> resolved on disk)
    // so `publish` invokes `finalize` and hits the `finalize_move_head` pause window.
    lab.set_line(&repo, "f.txt", 2, "repo-edit");
    lab.quiet(&repo, &["merge"]);
    assert!(lab.read(&repo, "f.txt").contains("<<<<<<<"));
    lab.set_line(&repo, "f.txt", 2, "resolved");

    let gate = lab.root.join("gate-fin-switch");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("finalize_move_head={}", gate.display());
    std::thread::scope(|s| {
        let finishing = s.spawn(|| {
            lab.run(
                &repo,
                &["publish"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("publish finalize paused before update-ref", || {
            gate.join("reached").exists() || finishing.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["switch", "-q", "-c", "topic"]);
        fs::write(gate.join("go"), "").unwrap();
        let r = finishing.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });

    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/topic"]), m0);
    assert_eq!(lab.branch_main(), m0);
    // Index on `topic` must be rolled back to m0's tree (no staged diff against HEAD).
    assert_eq!(lab.git(&repo, &["diff", "--cached", "--name-only"]), "");
}

// Forward-only main: both power-cut branch ref loss (with or without reflog)
// and human `git reset --hard` keep `refs/aigit/main` forward and bring `refs/heads/main` back.
#[test]
fn power_cut_ref_loss_and_human_reset_both_bring_branch_back_to_main() {
    // (a) Power-cut branch ref loss -> main stays at m1, branch is brought back to m1.
    let lab = Lab::new("ba-reflog-powercut");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

    lab.git(
        &repo,
        &[
            "update-ref",
            "--no-deref",
            "-m",
            "aigit: follow main",
            "refs/heads/main",
            &m0,
        ],
    );
    lab.git(&repo, &["read-tree", "--reset", "-u", &m0]);
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.main(), m1, "refs/aigit/main stays at m1");
    assert_eq!(lab.branch_main(), m1, "must re-advance main branch");

    // (b) Human `git reset --hard m0` -> main stays at m1, branch is brought back to m1.
    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    let st = lab.run(&w1, &["status"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(st.err.contains("分支被退回或改写过"), "{}", st.err);
    assert_eq!(lab.main(), m1);
    assert_eq!(lab.branch_main(), m1);

    // (c) `core.logAllRefUpdates = false` (no reflog) -> also keeps main at head1 and brings branch back.
    let lab2 = Lab::new("ba-no-reflog");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w2");
    let base = lab2.main();
    lab2.set_line(&w2, "f.txt", 2, "two");
    assert!(landed(&lab2.ok(&w2, &["land"])));
    lab2.settle();
    let head1 = lab2.main();
    lab2.git(&repo2, &["config", "core.logAllRefUpdates", "false"]);
    let _ = fs::remove_file(repo2.join(".git/logs/refs/heads/main"));
    lab2.git(
        &repo2,
        &["update-ref", "--no-deref", "refs/heads/main", &base],
    );
    lab2.git(&repo2, &["read-tree", "--reset", "-u", &base]);
    lab2.ok(&w2, &["status"]);
    assert_eq!(
        lab2.main(),
        head1,
        "without reflog, main still stays forward"
    );
    assert_eq!(lab2.branch_main(), head1);
    assert_ne!(head1, base);
}

// W01 #5: leftover `following` after switching branch never fast-forwards the new branch
// nor publishes main's files on the old base; the record stays until `sync` brings main in
// (more in `follow_command_half.rs`).
#[test]
fn leftover_following_on_switched_branch_aborts_without_fast_forwarding() {
    let lab = Lab::new("ba-stale-follow");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.quiet(&repo, &["sync"]); // enlist
    lab.quiet(&repo, &["hold", "h", "--for", "600"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    let m0_tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m1_tree = lab.git(&repo, &["rev-parse", &format!("{m1}^{{tree}}")]);

    // Write m1's file content + leftover `following` targeting `refs/heads/main`.
    lab.set_line(&repo, "f.txt", 2, "two");
    let wj_path = work_json_path(&lab, &repo);
    let mut wj: Value = serde_json::from_str(&fs::read_to_string(&wj_path).unwrap()).unwrap();
    wj["following"] = json!({
        "main": m1, "base": m0, "head": m0,
        "branch": "refs/heads/main",
        "from": m0_tree, "to": m1_tree,
    });
    fs::write(&wj_path, serde_json::to_vec_pretty(&wj).unwrap()).unwrap();
    lab.quiet(&repo, &["hold", "--release", "h"]);

    // Switch to `topic` at m0 and run `publish`: refuses with `stale_follow`, keeps `following`,
    // and leaves `topic` at m0 with 0 open changes.
    lab.git(&repo, &["switch", "-q", "-c", "topic"]);
    let r = lab.run(&repo, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(
        r.code, 0,
        "publish must refuse stale leftover following: {}",
        r.out
    );
    assert_eq!(r.json["error"], "stale_follow", "{}", r.out);
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/topic"]), m0);
    assert!(
        r.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("aigit sync")
    );
    let wj_after: Value = serde_json::from_str(&fs::read_to_string(&wj_path).unwrap()).unwrap();
    assert!(wj_after["following"].is_object(), "{wj_after}");
    assert_eq!(
        lab.quiet(&repo, &["ls"])["changes"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "must not publish main's files onto old base m0"
    );
}

// W01 #6 Part A: `branch.lock` held transiently at `center()` after `git reset --hard m0`:
// under forward-only main, `sync` brings `refs/heads/main` back to `m1` while keeping untracked files.
#[test]
fn sync_on_main_after_git_reset_brings_branch_back_preserving_untracked() {
    let lab = Lab::new("ba-reset-busy-lock");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_eq!(lab.branch_main(), m1);

    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    lab.write(&repo, "local.txt", "keep\n");

    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lab.data().join("branch.lock"))
        .unwrap();
    lock.lock().unwrap();
    let sync_r = std::thread::scope(|s| {
        let handle = s.spawn(|| lab.run(&repo, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None));
        std::thread::sleep(Duration::from_millis(80));
        drop(lock);
        handle.join().unwrap()
    });
    assert_eq!(sync_r.code, 0, "{} {}", sync_r.out, sync_r.err);
    assert!(sync_r.err.contains("分支被退回或改写过"), "{}", sync_r.err);
    assert_eq!(lab.main(), m1, "refs/aigit/main stays forward");
    assert_eq!(lab.branch_main(), m1, "sync brings main branch back to m1");
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "local.txt"), "keep\n");
}

// W01 #6 Part B: external rewrite of `refs/aigit/main` during auto-follow finalize
// returns cleanly in one attempt (no 4×20ms busy loop, no leftover `merging`).
#[test]
fn external_main_rewrite_during_auto_finalize_clears_merging_without_spin() {
    let lab = Lab::new("ba-rewrite-finalize");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.quiet(&repo, &["sync"]);

    let script = "#!/bin/sh\ninput=$(cat)\nnew=$(printf '%s' \"$input\" | sed -n 's/.*\"new_main\":\"\\([0-9a-f]*\\)\".*/\\1/p')\ngit show \"$new:f.txt\" > f.txt\n";
    let cmd = lab.root.join("follow-ok.sh");
    write_exec(&cmd, script);
    lab.git(
        &repo,
        &["config", "aigit.followCommand", cmd.to_str().unwrap()],
    );

    lab.quiet(&repo, &["hold", "h", "--for", "600"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    // Finish the landing without a background runner competing for the follow lock.
    let queued = lab.quiet(&w1, &["land", "--no-wait"]);
    lab.settle();
    assert_eq!(
        lab.entry(queued["entry"]["entry"].as_i64().unwrap())["state"],
        "landed"
    );
    assert_eq!(lab.branch_main(), m0);
    lab.quiet(&repo, &["hold", "--release", "h"]);

    let gate = lab.root.join("gate-rewrite-fin");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("catch_up_before_finalize={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &w1,
                &["status"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("auto finalize paused", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        if !gate.join("reached").exists() {
            let result = runner.join().unwrap();
            panic!("auto finalize did not pause: {} {}", result.out, result.err);
        }
        lab.git(&repo, &["update-ref", MAIN, &m0]);
        let t0 = Instant::now();
        fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        // Only a guard against hanging: what follows the gate is the rest of
        // `aigit status`, dozens of git processes under AIGIT_NO_LIB=1, which
        // took 3 s on a loaded machine. The old spin (4×20 ms) is far below
        // any wall-clock bound; the state checks below are what show it is gone.
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    });

    let wj: Value =
        serde_json::from_str(&fs::read_to_string(work_json_path(&lab, &repo)).unwrap()).unwrap();
    assert!(wj["merging"].is_null(), "merging must be cleared: {wj}");
    assert!(wj["catch_up_error"].is_null(), "{wj}");
    assert_eq!(lab.branch_main(), m0);
}

// W23 #1 + #2 + kstream #14: ref lock contention returns `Busy` without recording
// `branch_note` (even under `LANG=zh_CN.UTF-8` with no English stderr), and concurrent
// convergence (`AlreadyThere`) silently succeeds and updates `branch_seen`.
#[test]
fn ref_lock_busy_and_already_there_do_not_rely_on_english_stderr() {
    let lab = Lab::new("ba-w23-k14");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let lock = repo.join(".git/refs/heads/main.lock");
    fs::write(&lock, "").unwrap();

    // Run under Chinese locale if compiled locally, else C; either way `LockBusy` must not alarm.
    let mut envs = vec![("AIGIT_NO_RUNNER", "1")];
    let locpath = Path::new("/home/user/wt/wdfix3-scripts/locale");
    if locpath.join("zh_CN.UTF-8").exists() {
        envs.push(("LOCPATH", locpath.to_str().unwrap()));
        envs.push(("LANG", "zh_CN.UTF-8"));
    }
    let r = lab.run(&repo, &["queue", "run"], &envs, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.branch_main(), m0);
    assert_eq!(
        branch_note(&lab),
        None,
        "transient ref lock must return Busy, never persist branch_note"
    );
    fs::remove_file(&lock).unwrap();

    // kstream #14: concurrent writer moves `refs/heads/main` to `m1` right during `follow` ->
    // `AlreadyThere` converges silently and updates `branch_seen` to `m1`.
    let m1 = lab.main();
    let gate = lab.root.join("gate-k14");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow={}", gate.display());
    std::thread::scope(|s| {
        let cmd = s.spawn(|| {
            lab.run(
                &w1,
                &["status"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("follow paused before update-ref", || {
            gate.join("reached").exists() || cmd.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["update-ref", "refs/heads/main", &m1, &m0]);
        fs::write(gate.join("go"), "").unwrap();
        let r = cmd.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert!(
            r.err.trim().is_empty(),
            "AlreadyThere must not print stderr: {}",
            r.err
        );
    });
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);
}

// W25 #1: `mirror::align::take_in` delegates to `aigit_core::advance`, so forged
// `Aigit-Change`/`Aigit-Version` trailers on `refs/heads/main` are rejected with `apart`.
#[test]
fn take_in_rejects_forged_aigit_trailers_on_main_branch() {
    let lab = Lab::new("ba-w25-trailer");
    let repo = lab.repo();
    let m0 = lab.main();
    lab.write(&repo, "forged.txt", "forged\n");
    lab.git(&repo, &["add", "forged.txt"]);
    let msg = "forged landing\n\nAigit-Change: 0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567\n";
    lab.git(&repo, &["commit", "-q", "-m", msg]);

    let st = lab.quiet(&repo, &["status"]);
    assert_eq!(
        lab.main(),
        m0,
        "forged Aigit-* trailer must not enter refs/aigit/main"
    );
    assert_eq!(st["mirror"]["state"], "apart", "{st}");
    assert_eq!(st["mirror"]["alarm"], true, "{st}");
}

// kstream #13: `land` prints mirror status once via unified `mirror_line`; unconfigured
// `followCommand` never leaks `aigit.followCommand` text into `branch_note`.
#[test]
fn land_prints_dirty_mirror_once_and_never_mentions_unconfigured_follow_command() {
    let lab = Lab::new("ba-k13-land");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // First landing establishes the dirty-blocked `branch_note` once the runner's
    // async `after_batch` `mirror::align` completes (Acceptance #102: `land`
    // intentionally returns without waiting for `mirror::align`).
    lab.set_line(&repo, "f.txt", 5, "dirty-main");
    lab.set_line(&w1, "f.txt", 5, "landed-five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let status_text = lab.text(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        status_text.matches("有没提交的修改").count(),
        1,
        "status must print dirty mirror line once:\n{status_text}"
    );
    assert!(
        !status_text.contains("aigit.followCommand"),
        "{status_text}"
    );
    assert!(!status_text.contains("警报："), "{status_text}");
    assert!(
        !branch_note(&lab)
            .unwrap_or_default()
            .contains("aigit.followCommand")
    );

    // Second landing from w2 immediately prints the dirty mirror line once with
    // `behind_count == 2` (even before the runner's async `after_batch` refreshes
    // `branch_note.main`) and never mentions `aigit.followCommand` or `警报：`.
    lab.set_line(&w2, "f.txt", 8, "eight");
    let land_text = lab.text(&w2, &["land"]);
    assert_eq!(
        land_text.matches("有没提交的修改").count(),
        1,
        "land must print dirty mirror line once:\n{land_text}"
    );
    assert!(land_text.contains("main 落后主干 2 次落地"), "{land_text}");
    assert!(!land_text.contains("aigit.followCommand"), "{land_text}");
    assert!(!land_text.contains("警报："), "{land_text}");
    lab.settle();
    assert!(
        !branch_note(&lab)
            .unwrap_or_default()
            .contains("aigit.followCommand")
    );
}

// L3 hot path: when `main == branch` and no directory is due, `mirror::align` reuses
// the `refs/aigit/main` commit read by `take_in` (`op: "main"` = 1 read). A pure-read
// command (`ls`, `op: "changes"`) reuses the `close_gone` cache at exit (2 reads total);
// `queue ls` issues `op: "queue"` (which may land entries, W12), so exit re-runs
// `close_gone` (3 reads total; `mirror::align` itself still does 0 extra reads).
#[test]
fn align_hot_path_reads_main_ref_once_in_no_lib_mode() {
    let lab = Lab::new("ba-l3-hot-path");
    let repo = lab.repo();
    lab.quiet(&repo, &["queue", "run"]);

    let count_reads = |name: &str, args: &[&str]| -> usize {
        let trace = lab.root.join(name);
        fs::create_dir_all(&trace).unwrap();
        let r = lab.run(
            &repo,
            args,
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_NO_LIB", "1"),
                ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ],
            None,
        );
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        let mut reads = 0usize;
        for entry in fs::read_dir(&trace).unwrap() {
            for line in fs::read_to_string(entry.unwrap().path()).unwrap().lines() {
                let ev: Value = serde_json::from_str(line).unwrap();
                if ev["event"] == "start"
                    && ev["argv"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(MAIN)))
                {
                    reads += 1;
                }
            }
        }
        reads
    };

    assert_eq!(
        count_reads("trace-l3-ls", &["ls"]),
        2,
        "pure-read ls: one main read for prepare/align and one for op:changes; finish reuses cache"
    );
    assert_eq!(
        count_reads("trace-l3-queue", &["queue", "ls"]),
        3,
        "queue ls: op:queue may land entries (W12), so finish re-checks close_gone"
    );
}

// Blocked dirty mirror note stays visible when main advances further before the
// runner's async `after_batch` `mirror::align` updates `branch_note.main`.
#[test]
fn dirty_blocked_mirror_note_persists_while_main_advances_before_align() {
    let lab = Lab::new("ba-blocked-persist");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.set_line(&repo, "f.txt", 5, "dirty-main");
    lab.set_line(&w1, "f.txt", 5, "landed-five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    // Advance `refs/aigit/main` by one more commit WITHOUT running `mirror::align`
    // (simulating the window between a 2nd landing and the runner's `after_batch`).
    let m1 = lab.main();
    lab.set_line(&w2, "f.txt", 8, "eight");
    let pub2 = lab.ok(&w2, &["publish"]);
    let v2 = pub2["published"].as_str().unwrap();
    let v2_tree = lab.git(&repo, &["rev-parse", &format!("{v2}^{{tree}}")]);
    let m2 = lab.git(&repo, &["commit-tree", &v2_tree, "-p", &m1, "-m", "m2"]);
    lab.git(&repo, &["update-ref", MAIN, &m2]);

    // Pause `mirror::align` by holding `branch.lock` while `status` inspects `mirror::state`.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lab.data().join("branch.lock"))
        .unwrap();
    lock.lock().unwrap();
    let st = lab.run(
        &w2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    drop(lock);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert_eq!(st.json["mirror"]["state"], "blocked", "{}", st.out);
    assert_eq!(st.json["mirror"]["dirty"], true, "{}", st.out);
    assert_eq!(st.json["mirror"]["behind_count"], 2, "{}", st.out);
}
