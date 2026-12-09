//! Spread triggers (`op:advance`, no main branch, `request --stream`, non-ff
//! rewrite guard), index-trust preservation, `hold` non-blocking skip,
//! `followCommand` error isolation, and missing-worktree recovery during `settle`
//! (migrated from round-named `spread_and_follow_fixes.rs`).
mod common;

use common::{AIGIT, Lab, MAIN, WAIT_LIMIT, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn work_json(lab: &Lab, dir: &Path) -> Value {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let text = fs::read_to_string(Path::new(&gitdir).join("aigit-work.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn main_checkout_reverted_edit_closes_when_spread_seen_already_matches_main() {
    let lab = Lab::new("cs-hold-empty");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    lab.set_line(&repo, "f.txt", 2, "temp");
    lab.quiet(&repo, &["publish"]);
    let c1 = lab.change(&repo);
    lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);
    lab.quiet(&repo, &["hold", "--key", "h", "--for", "600"]);

    lab.write(&w2, "other.txt", "other\n");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    lab.quiet(&repo, &["hold", "--key", "h", "--release"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.branch_main(), lab.main());
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "empty", "{shown}");

    let lab2 = Lab::new("cs-blocked-empty");
    let repo2 = lab2.repo();
    let w3 = lab2.connect("w3");
    lab2.set_line(&repo2, "f.txt", 5, "conflict-local");
    lab2.quiet(&repo2, &["publish"]);
    let c2 = lab2.change(&repo2);

    lab2.set_line(&w3, "f.txt", 5, "conflict-landed");
    lab2.quiet(&w3, &["land", "--no-wait"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    assert_ne!(lab2.branch_main(), lab2.main());

    lab2.git(&repo2, &["checkout", "-q", "--", "f.txt"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    assert_eq!(lab2.branch_main(), lab2.main());
    let shown2 = lab2.ok(&repo2, &["show", &c2]);
    assert_eq!(shown2["change"]["state"], "closed", "{shown2}");
    assert_eq!(shown2["change"]["close_reason"], "empty", "{shown2}");
}

#[test]
fn spread_skips_already_at_main_workdirs_preserving_index_trust() {
    let lab = Lab::new("cs-preserve-trust");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.write(&w1, "shared.txt", "v1\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&w2, &["sync"]);

    lab.set_line(&w2, "f.txt", 2, "warm");
    lab.quiet(&w2, &["publish"]);
    lab.set_line(&w2, "f.txt", 3, "unpublished-edit");

    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&repo, &["queue", "run"]);

    let pub_r = lab.quiet(&w2, &["publish", "--path", "f.txt"]);
    assert_eq!(pub_r["snapshot"], "paths", "{pub_r}");
}

#[test]
fn standalone_advance_and_no_main_branch_trigger_spread() {
    let lab = Lab::new("cs-standalone-advance");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext-1"]);

    let req = json!({"op": "advance", "commit": m1}).to_string();
    let r = lab.run(&repo, &["request"], &[], Some(&req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.branch_main(), m1);
    lab.wait_until("w1 catches up", || head(&lab, &w1) == m1);
    lab.settle();

    let lab2 = Lab::new("cs-no-main-branch");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w2");
    lab2.git(&repo2, &["checkout", "-q", "--detach"]);
    lab2.git(&repo2, &["branch", "-D", "main"]);
    let b0 = lab2.main();
    let t0 = lab2.git(&repo2, &["rev-parse", &format!("{b0}^{{tree}}")]);
    let b1 = lab2.git(&repo2, &["commit-tree", &t0, "-p", &b0, "-m", "ext-nb-1"]);
    let req2 = json!({"op": "advance", "commit": b1}).to_string();
    assert_eq!(lab2.run(&repo2, &["request"], &[], Some(&req2)).code, 0);
    lab2.wait_until("w2 catches up after advance", || head(&lab2, &w2) == b1);
    lab2.settle();

    let b2 = lab2.git(&repo2, &["commit-tree", &t0, "-p", &b1, "-m", "ext-nb-2"]);
    lab2.git(&repo2, &["update-ref", MAIN, &b2, &b1]);
    assert_eq!(
        lab2.run(&repo2, &["request"], &[], Some(r#"{"op":"main"}"#))
            .code,
        0
    );
    lab2.wait_until("w2 catches up after op:main", || head(&lab2, &w2) == b2);
    lab2.settle();
}

#[test]
fn stream_advance_triggers_spread_before_eof() {
    let lab = Lab::new("cs-stream-advance");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m1 = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &m0, "-m", "ext-stream"],
    );

    let mut cmd = Command::new(AIGIT);
    cmd.current_dir(&repo)
        .args(["request", "--stream"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &lab.env {
        cmd.env(k, v);
    }
    cmd.env_remove("AIGIT_NO_RUNNER");
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    writeln!(stdin, "{}", json!({"op": "advance", "commit": m1})).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let ans: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["advanced"], true, "{ans}");

    lab.wait_until("w1 catches up before EOF", || head(&lab, &w1) == m1);
    drop(stdin);
    assert!(child.wait().unwrap().success());
    lab.settle();
}

#[test]
fn held_workdir_skips_immediately_without_spinning_spread() {
    let lab = Lab::new("cs-hold-no-spin");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    // Hold for 600s (well beyond WAIT_LIMIT=120s) so blocking on the hold trips the deadline.
    lab.quiet(&w2, &["hold", "--key", "build", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "fast");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let res = lab.run_timeout(
        &repo,
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
        WAIT_LIMIT,
    );
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    let run = res.json;
    assert_eq!(run["processed"], 1, "{run}");
    let main = lab.main();
    assert_eq!(head(&lab, &w1), main, "unheld w1 should catch up to main");
    assert_eq!(head(&lab, &w2), start, "held w2 must be skipped");
    let w2_status = lab.quiet(&w2, &["status"]);
    assert!(
        w2_status["catch_up_error"].is_null(),
        "skipping held w2 must not record catch_up_error: {w2_status}"
    );
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let seen: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='spread_seen'", [], |r| {
            r.get(0)
        })
        .ok();
    assert_eq!(
        seen.as_deref(),
        Some(main.as_str()),
        "spread must advance spread_seen instead of spinning for held workdir"
    );
    let again = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(again["processed"], 0, "{again}");
    assert_eq!(again["brought"], json!([]), "{again}");
    assert_eq!(head(&lab, &w2), start);
}

#[test]
fn external_non_ff_main_rewrite_does_not_auto_merge_idle_workdirs() {
    let lab = Lab::new("cs-non-ff-rewrite");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.ok(&w1, &["land"]);
    lab.settle();
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m1);

    let t0 = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m_div = lab.git(&repo, &["commit-tree", &t0, "-p", &m0, "-m", "diverged"]);
    lab.git(&repo, &["update-ref", MAIN, &m_div, &m1]);

    lab.ok(&repo, &["ls"]);
    lab.settle();
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let seen: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='spread_seen'", [], |r| {
            r.get(0)
        })
        .ok();
    assert_eq!(seen.as_deref(), Some(m_div.as_str()));
    assert_eq!(head(&lab, &w2), m1);
    assert_eq!(lab.branch_main(), m1);
}

#[test]
fn follow_command_failure_records_catch_up_error_without_stderr_leak() {
    for (name, script, expect_substr) in [
        (
            "cs-f130-exit1",
            "#!/bin/sh\necho boom >&2\nexit 1\n",
            "boom",
        ),
        (
            "cs-f130-noop",
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
            "不是主干的样子",
        ),
    ] {
        let lab = Lab::new(name);
        let repo = lab.repo();
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
        let fake = lab.root.join("fake-follow.sh");
        write_exec(&fake, script);
        lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        let line = format!("'{}'", fake.display());
        lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);

        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let r = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert!(r.err.trim().is_empty(), "{}", r.err);

        let st = lab.quiet(&w2, &["status"]);
        assert!(
            st["catch_up_error"]
                .as_str()
                .unwrap_or("")
                .contains(expect_substr),
            "{st}"
        );
        assert!(lab.text(&w2, &["status"]).contains("上次自动跟主干没成功"));

        let synced = lab.quiet(&w2, &["sync"]);
        assert_eq!(synced["behind"], false, "{synced}");
        assert!(synced["catch_up_error"].is_null(), "{synced}");
    }
}

#[test]
fn foreground_land_work_landed_pause_is_not_consumed_by_background_runner() {
    let lab = Lab::new("cs-f144-pause");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");

    let gate = lab.root.join("gate-work-landed");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());

    let res = std::thread::scope(|s| {
        let landing = s.spawn(|| {
            lab.run(
                &w1,
                &["land"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("foreground land reached work_landed", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(gate.join("reached").exists());
        assert_eq!(lab.main_line("f.txt", 2), "two");
        fs::write(gate.join("go"), "").unwrap();
        landing.join().unwrap()
    });
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["entry"]["state"], "landed", "{}", res.out);
    lab.settle();
}

#[test]
fn missing_worktree_during_settle_preserves_following_and_recovers_on_return() {
    let lab = Lab::new("cs-f147-missing-wt");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let stash_dir: PathBuf = lab.root.join("w2-unmounted-stash");

    let fake = lab.root.join("unmount-after-swap.sh");
    let script = format!(
        "#!/bin/sh\n\
        input=$(cat)\n\
        old=$(printf '%s' \"$input\" | sed -n 's/.*\"old_main\":\"\\([0-9a-f]*\\)\".*/\\1/p')\n\
        new=$(printf '%s' \"$input\" | sed -n 's/.*\"new_main\":\"\\([0-9a-f]*\\)\".*/\\1/p')\n\
        paths=$(printf '%s' \"$input\" | sed -n 's/.*\"paths\":\\[\\([^]]*\\)\\].*/\\1/p' | tr ',' ' ' | tr -d '\"')\n\
        git diff --binary \"$old\" \"$new\" -- $paths | git apply || exit 1\n\
        if [ ! -e '{}' ]; then\n\
            mkdir -p '{}'\n\
            mv .git '{}/.git'\n\
            for f in *; do [ -e \"$f\" ] && mv \"$f\" '{}/'; done\n\
            : > '{}'\n\
        fi\n\
        echo '{{\"ok\":true}}'\n",
        lab.root.join("unmounted-once").display(),
        stash_dir.display(),
        stash_dir.display(),
        stash_dir.display(),
        lab.root.join("unmounted-once").display(),
    );
    write_exec(&fake, &script);
    lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    let line = format!("'{}'", fake.display());
    lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);

    lab.set_line(&w1, "f.txt", 2, "round-1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let qr1 = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(qr1.code, 0, "{} {}", qr1.out, qr1.err);
    assert!(qr1.err.trim().is_empty(), "{}", qr1.err);
    let m1 = lab.main();

    let w2_gitdir = repo.join(".git/worktrees/w2");
    let st_raw: Value =
        serde_json::from_str(&fs::read_to_string(w2_gitdir.join("aigit-work.json")).unwrap())
            .unwrap();
    assert_eq!(st_raw["following"]["main"], m1.as_str(), "{st_raw}");
    assert!(
        st_raw["catch_up_error"]
            .as_str()
            .is_some_and(|s| s.contains("不在"))
    );

    lab.set_line(&w1, "f.txt", 3, "round-2");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let st_raw2: Value =
        serde_json::from_str(&fs::read_to_string(w2_gitdir.join("aigit-work.json")).unwrap())
            .unwrap();
    assert_eq!(st_raw2["following"]["main"], m1.as_str(), "{st_raw2}");

    fs::rename(stash_dir.join(".git"), w2.join(".git")).unwrap();
    for entry in fs::read_dir(&stash_dir).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), w2.join(entry.file_name())).unwrap();
    }
    assert_eq!(head(&lab, &w2), start);

    lab.set_line(&w1, "f.txt", 4, "round-3");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "round-1");
    assert_eq!(lab.line(&w2, "f.txt", 3), "round-2");
    assert_eq!(lab.line(&w2, "f.txt", 4), "round-3");
    assert!(work_json(&lab, &w2).get("following").is_none());
    assert!(lab.quiet(&w2, &["status"])["catch_up_error"].is_null());
}

// Section 2 (M1): after non-ff rewrite, a subsequent fast-forward still spreads.
#[test]
fn fast_forward_after_non_ff_rewrite_still_spreads() {
    let lab = Lab::new("cs-m1-ff-after-rewrite");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.ok(&w1, &["land"]);
    lab.settle();
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m1);

    let t0 = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m_div = lab.git(&repo, &["commit-tree", &t0, "-p", &m0, "-m", "diverged"]);
    lab.git(&repo, &["update-ref", MAIN, &m_div, &m1]);
    lab.ok(&repo, &["ls"]);
    lab.settle();

    // New workdir created on the rewritten main; then external fast-forward M_div -> M_div2.
    let w3 = lab.connect("w3");
    assert_eq!(head(&lab, &w3), m_div);
    let m_div2 = lab.git(&repo, &["commit-tree", &t0, "-p", &m_div, "-m", "ff-after"]);
    lab.git(&repo, &["update-ref", MAIN, &m_div2, &m_div]);

    lab.ok(&repo, &["ls"]);
    lab.wait_until("w3 catches up to M_div2 after rewrite", || {
        head(&lab, &w3) == m_div2
    });
    lab.settle();
    // Idle w2 (carrying dropped M1) must stay at M1 without a 2-parent merge commit.
    assert_eq!(head(&lab, &w2), m1);
    assert_eq!(
        lab.git(&w2, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        2,
        "w2 must remain single-parent at M1"
    );
    let st = lab.quiet(&w2, &["status"]);
    assert!(!st["carried"].as_array().unwrap().is_empty(), "{st}");
}

// Section 2 (M2): main advancing while `spread` is running is never lost.
#[test]
fn main_advancing_during_spread_is_not_lost() {
    let lab = Lab::new("cs-m2-advance-during-spread");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-m2");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread_before_seen={}", gate.display());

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
        lab.wait_until("runner paused before writing spread_seen", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());

        // w2 already received M1; now advance `refs/aigit/main` to M2 right before
        // `spread_seen` is updated, and also run a concurrent `ls`.
        let m1 = lab.main();
        assert_eq!(head(&lab, &w2), m1);
        let t1 = lab.git(&repo, &["rev-parse", &format!("{m1}^{{tree}}")]);
        let m2 = lab.git(&repo, &["commit-tree", &t1, "-p", &m1, "-m", "m2-during"]);
        lab.git(&repo, &["update-ref", MAIN, &m2, &m1]);
        lab.quiet(&repo, &["ls"]);

        fs::remove_file(gate.join("reached")).unwrap();
        fs::write(gate.join("go"), "").unwrap();
        // Second pass for M2 hits `spread_before_seen` again: verify and release it.
        lab.wait_until("runner reached second spread pass for M2", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists(), "second spread pass must run");
        fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });

    assert_eq!(
        head(&lab, &w2),
        lab.main(),
        "runner must catch up w2 to M2 after main moved during spread"
    );
}

// Section 2 (M3): plain git amend on main and empty queue run do not auto-merge idle workdir.
#[test]
fn rewrite_and_queue_run_do_not_create_two_parent_merge_in_idle_workdir() {
    let lab = Lab::new("cs-m3-no-two-parent");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.ok(&w1, &["land"]);
    lab.settle();
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m1);

    // Rewrite main non-ff and run empty queue run explicitly.
    let t0 = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m_div = lab.git(&repo, &["commit-tree", &t0, "-p", &m0, "-m", "m-div"]);
    lab.git(&repo, &["update-ref", MAIN, &m_div, &m1]);
    lab.quiet(&repo, &["queue", "run"]);

    assert_eq!(
        head(&lab, &w2),
        m1,
        "idle w2 must not auto-merge dropped M1"
    );
    assert_eq!(
        lab.git(&w2, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        2
    );
}

// Section 2 (L5): old center missing `spread_seen` spreads on first `status`, and `init` does not skip it.
#[test]
fn old_center_without_spread_seen_spreads_on_first_status() {
    let lab = Lab::new("cs-l5-missing-key");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m0);

    // Simulate an old center that has no `spread_seen` key; re-running `init` must not populate it.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM meta WHERE key='spread_seen'", [])
        .unwrap();
    drop(db);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&repo, &["init"]);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let seen_after_init: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='spread_seen'", [], |r| {
            r.get(0)
        })
        .ok();
    drop(db);
    assert_eq!(
        seen_after_init, None,
        "aigit init must not write spread_seen"
    );

    // First `status` (with runner enabled) must kick spread and bring w2 up to M1.
    lab.ok(&repo, &["status"]);
    lab.wait_until("w2 catches up on first status of old center", || {
        head(&lab, &w2) == m1
    });
    lab.settle();
}
