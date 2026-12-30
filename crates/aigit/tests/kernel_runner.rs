//! Kernel queue runner recovery, single-runner exclusion, and automatic restart
//! guards (docs/core/acceptance/README.md #1, #12, #110; docs/core/merge.md).

use crate::common::{self, Lab, queued};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::{Duration, Instant};

// 1. 落地过程在任何一步被打断，恢复后主干和库一致，不重复落地。
// 12. 处理程序死了，下一个接着做。
#[test]
fn interrupted_landing_recovers() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(point);
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let before = lab.main();

        let crashed = lab.run(
            &w,
            &["land", "--no-wait"],
            &[("AIGIT_FAILPOINT", point), ("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(
            crashed.code, 86,
            "{point}: the landing should die at the fail point"
        );
        // Check `main` before any `status`/`queue` call (`op: "queue"` now runs `pass`).
        if point == "after_land" {
            assert_ne!(lab.main(), before, "main moved before crashing");
        } else {
            assert_eq!(lab.main(), before);
        }
        let open = lab.request(json!({"op": "changes", "open": true})).json;
        let change = open["changes"][0]["id"].as_str().unwrap().to_string();

        let again = lab.ok(&lab.repo(), &["queue", "run"]);
        assert_eq!(again["running"], false);
        assert_eq!(lab.commits_on_main(), 2, "{point}: landed exactly once");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.entry(1)["state"], "landed");
        let shown = lab.ok(&lab.repo(), &["show", &change]);
        assert_eq!(shown["landed"].as_array().unwrap().len(), 1);
        assert_eq!(shown["landed"][0]["main"], lab.main());
        assert_eq!(lab.count("landed", Some(&change)), 1);

        // Nothing more happens on another run. The directory that has the
        // branch main checked out has been brought forward, whichever run
        // got as far as that.
        assert_eq!(lab.ok(&lab.repo(), &["queue", "run"])["processed"], 0);
        assert_eq!(lab.commits_on_main(), 2);
        assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
        assert_eq!(lab.branch_main(), lab.main());
        assert_eq!(lab.status(&lab.repo()), "");
        assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "two");
    }
}

// 12. 处理程序同一时刻只有一个。
#[test]
fn only_one_runner_works() {
    let lab = Lab::new("runner");
    let started = lab.root.join("started");
    let go = lab.root.join("go");
    lab.hook(&format!(
        "cat > /dev/null; : > '{}'; while [ ! -e '{}' ]; do sleep 0.02; done; exit 0",
        started.display(),
        go.display()
    ));
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();

    let first = std::process::Command::new(common::aigit_bin())
        .current_dir(lab.repo())
        .args(["--json", "queue", "run"])
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    lab.wait_until("the first runner to ask the hook", || started.exists());
    let second = lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(second["running"], true);
    assert_eq!(second["processed"], 0);

    std::fs::write(&go, "").unwrap();
    let out = first.wait_with_output().unwrap();
    let done: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(done["processed"], 1);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.commits_on_main(), 2);
}

#[test]
fn status_restarts_runner_after_interrupted_enqueue() {
    for point in ["after_candidate", "before_land"] {
        let lab = Lab::new(&format!("status-restart-{point}"));
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let died = lab.run(
            &w,
            &["land", "--no-wait"],
            &[("AIGIT_FAILPOINT", point), ("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(died.code, 86, "{point}: {} {}", died.out, died.err);
        let id = 1i64;
        // Inspect via `op: "changes"` (`op: "queue"` now runs `pass` and would land it before `status`).
        let open = lab
            .request(json!({"op": "changes", "open": true, "with": ["queue"]}))
            .json;
        assert_eq!(open["changes"][0]["queue"]["state"], "queued", "{open}");

        let status = lab.run(&lab.repo(), &["status"], &[], None);
        assert_eq!(status.code, 0, "{} {}", status.out, status.err);
        lab.wait_until(&format!("{point}: runner to recover entry {id}"), || {
            let all = lab.quiet(&lab.repo(), &["queue", "ls", "--all"]);
            all["entries"]
                .as_array()
                .and_then(|entries| entries.iter().find(|e| e["entry"] == id))
                .is_some_and(|e| e["state"] == "landed")
        });
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.commits_on_main(), 2);
    }
}

#[test]
fn status_leaves_an_empty_queue_or_a_held_runner_alone() {
    let lab = Lab::new("queue-kick-guards");
    let log = lab.data().join("queue.log");
    lab.ok(&lab.repo(), &["status"]);
    assert!(!log.exists(), "an empty queue started a runner");
    lab.hook("cat > /dev/null; exit 0");
    queued(&lab, "w1", 2, "two");
    lab.quiet(&lab.repo(), &["status"]);
    assert!(!log.exists(), "AIGIT_NO_RUNNER was ignored");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("runner.lock"))
        .unwrap();
    lock.lock().unwrap();
    lab.ok(&lab.repo(), &["status"]);
    assert!(
        !log.exists(),
        "a runner was started while runner.lock was held"
    );
}

#[test]
fn queue_run_does_not_restart_itself_at_command_exit() {
    let lab = Lab::new("queue-no-self-kick");
    let repo = lab.repo();
    lab.hook("cat > /dev/null; exit 0");
    // Connect w2 before queuing w1 so connect's own finish() has nothing to land;
    // holding w2's lock keeps `needs_spread` true at exit so we verify `queue run`
    // never self-kicks `queue.log`.
    let w2 = lab.connect("w2");
    let (w, _, _) = queued(&lab, "w1", 2, "two");
    let w2_gitdir = std::path::PathBuf::from(
        lab.git(&w2, &["rev-parse", "--path-format=absolute", "--git-dir"]),
    );
    let w2_lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(w2_gitdir.join("aigit-work.lock"))
        .unwrap();
    w2_lock.lock().unwrap();
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    std::thread::scope(|scope| {
        let runner = scope.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !gate.join("reached").exists() {
            assert!(
                !runner.is_finished() && Instant::now() < until,
                "runner did not reach spread"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        lab.write(&w, "new.txt", "new\n");
        lab.quiet(&w, &["land", "--no-wait"]);
        let _ = std::fs::remove_file(gate.join("reached"));
        std::fs::write(gate.join("go"), "").unwrap();
        while !runner.is_finished() {
            assert!(Instant::now() < until, "runner did not finish");
            if gate.join("reached").exists() {
                let _ = std::fs::remove_file(gate.join("reached"));
                std::fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = runner.join().unwrap();
        assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    });
    drop(w2_lock);
    assert!(
        !lab.data().join("queue.log").exists(),
        "queue run started itself again"
    );
}

// 恢复必须先核对主干：已推进主干后崩溃的条目在取消前先核对主干并记成已落地，不可取消；
// 未推进主干而主干在外部前进时，下一次看一遍会基于新主干重做候选并落地。
#[test]
fn recovery_reconciles_before_cancel_and_rebuilds_stale_candidate() {
    // 1) Crash after_land: cancel reconciles main first, so it cannot cancel an already-landed entry.
    let lab = Lab::new("h1-recover-order");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let died = lab.run(
        &w,
        &["land", "--no-wait"],
        &[("AIGIT_FAILPOINT", "after_land"), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(died.code, 86);
    let change = lab.change(&w);
    let id = 1i64;
    let cancel = lab.run(
        &lab.repo(),
        &["queue", "cancel", "1"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        cancel.code, 1,
        "must not cancel an already-landed entry: {}",
        cancel.out
    );
    assert_eq!(cancel.json["data"]["state"], "landed", "{}", cancel.out);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.count("canceled", Some(&change)), 0);
    assert_eq!(lab.commits_on_main(), 2);

    // 2) Crash before_land: main advances externally -> next pass rebuilds candidate on new main.
    let lab2 = Lab::new("h1-recover-rebuild");
    let w2 = lab2.connect("w1");
    lab2.set_line(&w2, "f.txt", 2, "two");
    let died = lab2.run(
        &w2,
        &["land", "--no-wait"],
        &[("AIGIT_FAILPOINT", "before_land"), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(died.code, 86);
    // Inspect via `op: "changes"` (`op: "queue"` now runs `pass` and would land before main moves).
    let open = lab2
        .request(json!({"op": "changes", "open": true, "with": ["queue"]}))
        .json;
    let stuck = &open["changes"][0]["queue"];
    assert_eq!(stuck["state"], "queued", "{open}");
    let old_cand = stuck["candidate"].as_str().unwrap().to_string();
    let old_main = lab2.main();

    // Advance main externally with an unrelated git commit so `pass` must rebuild
    // entry #1's candidate on the new main instead of landing the stale candidate.
    let repo2 = lab2.repo();
    let tree = lab2.git(&repo2, &["rev-parse", &format!("{old_main}^{{tree}}")]);
    let ext = lab2.git(
        &repo2,
        &["commit-tree", &tree, "-p", &old_main, "-m", "ext"],
    );
    lab2.git(&repo2, &["update-ref", common::MAIN, &ext, &old_main]);
    lab2.ok(&repo2, &["queue", "run"]);

    let done = lab2.entry(1);
    assert_eq!(done["state"], "landed", "{done}");
    assert_ne!(done["candidate"].as_str(), Some(old_cand.as_str()));
    assert_eq!(done["main_at"].as_str(), Some(ext.as_str()));
    assert_eq!(done["attempts"], 2, "{done}");
    assert_eq!(lab2.main_line("f.txt", 2), "two");
}

// waiting 条目被新版本原地替换时，立刻重做新候选、清掉旧候选的结论与 waiting 说明，
// attempts 随新候选加一、enqueued 保持不变（见 kernel_overdue.rs 的 159）。
#[test]
fn enqueue_in_place_replacement_clears_previous_verdicts_and_rebuilds_candidate() {
    let lab = Lab::new("h1-enqueue-clear");
    lab.hook(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'; exit 0"#);
    let (w, _change, first) = queued(&lab, "w1", 2, "v1");
    let id = first["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);

    let waiting = lab.entry(id);
    assert_eq!(waiting["state"], "waiting");
    let old_cand = waiting["candidate"].as_str().unwrap().to_string();
    assert!(waiting["main_at"].is_string());
    assert_eq!(waiting["detail"]["message"], "wait");
    assert_eq!(waiting["attempts"], 1);

    lab.set_line(&w, "f.txt", 3, "v2");
    let pub2 = lab.ok(&w, &["publish"]);
    let v2 = pub2["published"].as_str().unwrap().to_string();
    let replaced = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(replaced["entry"], id);
    assert_eq!(replaced["version"], v2);
    assert_eq!(replaced["state"], "queued");
    assert!(replaced["candidate"].is_string(), "{replaced}");
    assert_ne!(replaced["candidate"].as_str(), Some(old_cand.as_str()));
    assert!(replaced["main_at"].is_string(), "{replaced}");
    assert!(replaced["detail"].is_null(), "{replaced}");
    assert_eq!(replaced["attempts"], 2, "{replaced}");
}

// 外部撤回提交把某次落地撤出主干时，活跃的同一撤回条目记成 landed；
// 若是被另一次退回（rollback）先撤回了，独立排着的撤回条目在下一次看一遍时记成 noop。
#[test]
fn taken_back_settles_revert_entry_as_landed_and_rollback_settles_separate_revert_as_noop() {
    let lab = Lab::new("h1-taken-back-revert");
    let repo = lab.repo();
    let before = lab.main();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let landed = lab.ok(&w, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed");
    lab.settle();
    let landing = lab.main();
    assert_ne!(landing, before);

    lab.hook("cat > /dev/null; exit 0");
    let rev = lab.request(json!({"op": "enqueue", "revert": landing}));
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    let rev_id = rev.json["entry"].as_i64().unwrap();
    assert_eq!(lab.entry(rev_id)["state"], "queued");

    // Another single-revert commit with a different SHA settles the active revert entry as landed.
    let before_tree = lab.git(&repo, &["rev-parse", &format!("{before}^{{tree}}")]);
    let msg = format!("external revert\n\nAigit-Revert: {landing}\n");
    let ext_revert = lab.git(
        &repo,
        &["commit-tree", &before_tree, "-p", &landing, "-m", &msg],
    );
    lab.git(&repo, &["update-ref", common::MAIN, &ext_revert, &landing]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.entry(rev_id)["state"], "landed");

    // Separate case: a rollback takes back `landing2` while a standalone `revert` entry waits -> noop.
    let lab2 = Lab::new("h1-rollback-reverts-noop");
    let start2 = lab2.main();
    let w2 = lab2.connect("w1");
    lab2.set_line(&w2, "f.txt", 2, "two");
    assert_eq!(lab2.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab2.settle();
    let landing2 = lab2.main();
    lab2.hook("cat > /dev/null; exit 0");
    let rev2 = lab2.request(json!({"op": "enqueue", "revert": landing2}));
    let rev2_id = rev2.json["entry"].as_i64().unwrap();
    let rb = lab2.request(json!({
        "op": "enqueue",
        "to": start2,
        "expect": {"main": landing2},
    }));
    let rb_id = rb.json["entry"].as_i64().unwrap();
    let rb_cand = lab2.entry(rb_id)["candidate"].as_str().unwrap().to_string();
    // Approve the rollback entry first so it lands ahead of rev2.
    let v = lab2.request(json!({
        "op": "verdict",
        "by": "pre-land",
        "commit": rb_cand,
        "decision": "pass",
    }));
    assert_eq!(v.code, 0, "{}", v.out);
    assert_eq!(lab2.entry(rb_id)["state"], "landed");
    let e2 = lab2.entry(rev2_id);
    assert_eq!(e2["state"], "noop", "{e2}");
    assert_eq!(e2["reason"], "empty", "{e2}");
}

// 恢复只走核对主干一条路：主干已经推进、核对却出了错时，处理程序不把这个请求标成
// 退回，留着给下一次核对；核对得了以后记成已落地，没有 rejected 事件。
#[test]
fn a_landing_whose_main_cannot_be_read_is_left_for_the_next_check() {
    let lab = Lab::new("landed-unread");
    lab.hook("cat > /dev/null; exit 0");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    let gate = lab.root.join("gate-landed");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("runner_landed={}", gate.display());
    let r = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("runner to land", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point landed was never reached"
        );
        // Main has moved to the candidate. Take its commit away for a moment:
        // reading main fails from here on.
        let main = lab.main();
        let objects = lab.data().parent().unwrap().join("objects");
        let loose = objects.join(&main[..2]).join(&main[2..]);
        let moved = loose.with_extension("away");
        std::fs::rename(&loose, &moved).unwrap();
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        std::fs::rename(&moved, &loose).unwrap();
        r
    });
    assert_ne!(
        r.code, 0,
        "the runner says it could not read main: {}",
        r.out
    );
    assert_eq!(lab.count("rejected", Some(&change)), 0);

    // Once the object is back, reconciling main settles the entry as landed.
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.count("rejected", Some(&change)), 0);
    assert_eq!(lab.count("landed", Some(&change)), 1);
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

#[test]
fn queue_run_runs_git_maintenance_auto_once_per_batch() {
    let lab = Lab::new("queue-maintenance-batch");
    let repo = lab.repo();
    lab.hook("cat > /dev/null; exit 0");
    queued(&lab, "w1", 2, "two");
    queued(&lab, "w2", 9, "nine");

    let count_maint = |trace_name: &str| -> usize {
        let trace = lab.root.join(trace_name);
        let _ = std::fs::remove_file(&trace);
        let r = lab.run(
            &repo,
            &["queue", "run"],
            &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
            None,
        );
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .lines()
            .filter(|l| {
                l.contains("\"event\":\"start\"")
                    && l.contains("\"maintenance\"")
                    && l.contains("\"--auto\"")
            })
            .count()
    };

    assert_eq!(
        count_maint("trace-batch.jsonl"),
        1,
        "one batch of landings must invoke `git maintenance run --auto` once"
    );
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(
        count_maint("trace-idle.jsonl"),
        0,
        "empty queue run must not invoke `git maintenance run --auto`"
    );
}

#[cfg(unix)]
#[test]
fn queue_run_logs_maintenance_race_to_queue_log_without_failing() {
    let lab = Lab::new("queue-maintenance-log");
    let repo = lab.repo();
    lab.hook("cat > /dev/null; exit 0");
    queued(&lab, "w1", 2, "two");

    let fakebin = lab.root.join("fakebin");
    std::fs::create_dir_all(&fakebin).unwrap();
    let real_git = std::process::Command::new("which")
        .arg("git")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap();
    let calls = lab.root.join("maint-calls.log");
    common::write_exec(
        &fakebin.join("git"),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"maintenance\" ]; then\n    echo \"$*\" >> '{}'\n    echo \"error: cannot lock ref 'refs/aigit/main': is at aaa but expected bbb\" >&2\n    exit 1\n  fi\ndone\nexec \"{real_git}\" \"$@\"\n",
            calls.display()
        ),
    );
    let path_env = format!(
        "{}:{}",
        fakebin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let r = lab.run(
        &repo,
        &["queue", "run"],
        &[("PATH", path_env.as_str())],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(
        !r.err.contains("cannot lock ref"),
        "maintenance stderr must not leak to terminal: {}",
        r.err
    );
    let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(recorded.lines().count(), 1, "calls={recorded}");
    assert!(recorded.contains("maintenance run --auto"), "{recorded}");
    let qlog = std::fs::read_to_string(lab.data().join("queue.log")).unwrap_or_default();
    assert!(
        qlog.contains("cannot lock ref"),
        "maintenance output must go to queue.log: {qlog}"
    );
}
