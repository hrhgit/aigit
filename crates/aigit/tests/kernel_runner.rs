//! Kernel queue runner recovery, single-runner exclusion, and automatic restart
//! guards (docs/core/acceptance.md #1, #12, #110; docs/core/merge.md).
mod common;

use common::{Lab, queued};
use serde_json::Value;
use std::process::Stdio;
use std::time::{Duration, Instant};

// 1. 落地过程在任何一步被打断，恢复后主干和库一致，不重复落地。
// 12. 处理程序死了，下一个接着做。
#[test]
fn interrupted_landing_recovers() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(point);
        let (_w, change, entry) = queued(&lab, "w1", 2, "two");
        let before = lab.main();

        let crashed = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(
            crashed.code, 86,
            "{point}: the runner should die at the fail point"
        );
        if point == "after_land" {
            assert_ne!(lab.main(), before, "main moved before the runner died");
        } else {
            assert_eq!(lab.main(), before);
        }

        let again = lab.ok(&lab.repo(), &["queue", "run"]);
        assert_eq!(again["running"], false);
        assert_eq!(lab.commits_on_main(), 2, "{point}: landed exactly once");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(
            lab.entry(entry["entry"].as_i64().unwrap())["state"],
            "landed"
        );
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
    let go = lab.root.join("go");
    lab.hook(&format!(
        "cat > /dev/null; while [ ! -e '{}' ]; do sleep 0.02; done; exit 0",
        go.display()
    ));
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();

    let first = std::process::Command::new(common::AIGIT)
        .current_dir(lab.repo())
        .args(["--json", "queue", "run"])
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Looked at without starting a runner of its own: that one could take
    // the queue before the first.
    let state = || {
        let all = lab.quiet(&lab.repo(), &["queue", "ls", "--all"]);
        let found = all["entries"]
            .as_array()
            .and_then(|all| all.iter().find(|e| e["entry"] == id).cloned());
        found.unwrap_or(Value::Null)["state"].clone()
    };
    lab.wait_until("the first runner to ask the hook", || state() == "asking");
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
fn status_restarts_runners_left_asking_or_landing() {
    for point in ["after_candidate", "before_land"] {
        let lab = Lab::new(&format!("status-restart-{point}"));
        let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
        let id = entry["entry"].as_i64().unwrap();
        let died = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(died.code, 86, "{point}: {} {}", died.out, died.err);
        let state = lab.quiet(&lab.repo(), &["queue", "ls"]);
        let expected = if point == "after_candidate" {
            "asking"
        } else {
            "landing"
        };
        assert_eq!(state["entries"][0]["state"], expected);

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
    queued(&lab, "w1", 2, "two");
    lab.quiet(&lab.repo(), &["status"]);
    assert!(!log.exists(), "AIGIT_NO_RUNNER was ignored");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("queue.lock"))
        .unwrap();
    lock.lock().unwrap();
    lab.ok(&lab.repo(), &["status"]);
    assert!(
        !log.exists(),
        "a runner was started while the queue lock was held"
    );
}

#[test]
fn queue_run_does_not_restart_itself_at_command_exit() {
    let lab = Lab::new("queue-no-self-kick");
    let repo = lab.repo();
    let (w, _, _) = queued(&lab, "w1", 2, "two");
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
        std::fs::write(gate.join("go"), "").unwrap();
        let result = runner.join().unwrap();
        assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    });
    assert!(
        !lab.data().join("queue.log").exists(),
        "queue run started itself again"
    );
}

// 恢复必须先核对主干再重置残留的 asking/landing：已推进主干后崩溃的条目在核对完成前
// 保持 landing 不可取消；未推进主干而重置回 queued 时应清空 candidate 与 main_at。
#[test]
fn recovery_reconciles_before_resetting_landing_and_clears_stale_candidate() {
    // 1) Crash after_land: reconcile runs before reset, so cancel cannot cancel an already-landed entry.
    let lab = Lab::new("h1-recover-order");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    let id_str = id.to_string();
    let died = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_land")],
        None,
    );
    assert_eq!(died.code, 86);

    let gate = lab.root.join("gate-main");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("main_read={}", gate.display());
    let (reached, cancel) = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("recovery reconcile to pause at main_read", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        let reached = gate.join("reached").exists();
        let cancel = lab.run(
            &lab.repo(),
            &["queue", "cancel", &id_str],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        while !runner.is_finished() {
            let _ = std::fs::write(gate.join("go"), "");
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        (reached, cancel)
    });
    assert!(reached, "pause point main_read was never reached");
    assert_eq!(
        cancel.code, 1,
        "must not cancel during recovery reconcile: {}",
        cancel.out
    );
    assert_eq!(cancel.json["data"]["state"], "landing", "{}", cancel.out);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.count("canceled", Some(&change)), 0);
    assert_eq!(lab.commits_on_main(), 2);

    // 2) Crash before_land: leftover landing reset back to queued clears candidate and main_at.
    let lab2 = Lab::new("h1-recover-clear");
    let (_w, _change, entry2) = queued(&lab2, "w1", 2, "two");
    let id2 = entry2["entry"].as_i64().unwrap();
    let died = lab2.run(
        &lab2.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "before_land")],
        None,
    );
    assert_eq!(died.code, 86);
    let stuck = lab2.quiet(&lab2.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == id2)
        .unwrap()
        .clone();
    assert!(stuck["candidate"].is_string());
    assert!(stuck["main_at"].is_string());

    let gate2 = lab2.root.join("gate-claim");
    std::fs::create_dir_all(&gate2).unwrap();
    let pause2 = format!("claim={}", gate2.display());
    let (reached2, row) = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab2.run(
                &lab2.repo(),
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause2.as_str())],
                None,
            )
        });
        lab2.wait_until("recovery step to pause at claim", || {
            gate2.join("reached").exists() || runner.is_finished()
        });
        let reached2 = gate2.join("reached").exists();
        let mid = lab2.quiet(&lab2.repo(), &["queue", "ls", "--all"]);
        let row = mid["entries"]
            .as_array()
            .and_then(|entries| entries.iter().find(|e| e["entry"] == id2).cloned())
            .unwrap_or(Value::Null);
        std::fs::write(gate2.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        (reached2, row)
    });
    assert!(reached2, "pause point claim was never reached");
    assert_eq!(row["state"], "queued");
    assert!(
        row["candidate"].is_null(),
        "stale candidate remained: {row}"
    );
    assert!(row["main_at"].is_null(), "stale main_at remained: {row}");
    assert_eq!(lab2.entry(id2)["state"], "landed");
}

// waiting 条目被新版本原地替换时，清空旧候选相关的 candidate、main_at 与 detail；
// attempts 不清零（同一个请求，见 kernel_overdue.rs 的 159）。
#[test]
fn enqueue_in_place_replacement_clears_previous_attempt_fields() {
    let lab = Lab::new("h1-enqueue-clear");
    lab.hook(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'; exit 0"#);
    let (w, _change, first) = queued(&lab, "w1", 2, "v1");
    let id = first["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);

    let waiting = lab.entry(id);
    assert_eq!(waiting["state"], "waiting");
    assert!(waiting["candidate"].is_string());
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
    assert!(replaced["candidate"].is_null(), "{replaced}");
    assert!(replaced["main_at"].is_null(), "{replaced}");
    assert!(replaced["detail"].is_null(), "{replaced}");
    assert_eq!(replaced["attempts"], 1, "{replaced}");
}

// 外部或另一条撤回提交已把某次落地撤出主干时，处于 landing 状态的撤回排队条目也会被标成 landed。
#[test]
fn taken_back_marks_landing_revert_entry_as_landed() {
    let lab = Lab::new("h1-taken-back-landing");
    let repo = lab.repo();
    let before = lab.main();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let landed = lab.ok(&w, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed");
    lab.settle();
    let landing = lab.main();
    assert_ne!(landing, before);

    let rev = lab.request(serde_json::json!({"op": "revert", "landing": landing}));
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    let rev_id = rev.json["entry"].as_i64().unwrap();

    // Crash the revert runner in 'landing' before main moves.
    let died = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "before_land")],
        None,
    );
    assert_eq!(died.code, 86);
    let state_of = |id: i64| {
        lab.quiet(&repo, &["queue", "ls", "--all"])["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entry"] == id)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state_of(rev_id), "landing");

    // Another revert commit lands on refs/aigit/main with a different SHA.
    let before_tree = lab.git(&repo, &["rev-parse", &format!("{before}^{{tree}}")]);
    let msg = format!("external revert\n\nAigit-Revert: {landing}\n");
    let ext_revert = lab.git(
        &repo,
        &["commit-tree", &before_tree, "-p", &landing, "-m", &msg],
    );
    lab.git(&repo, &["update-ref", common::MAIN, &ext_revert, &landing]);

    // Reconcile without running the queue: taken_back must mark the 'landing' revert entry landed.
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        state_of(rev_id),
        "landed",
        "taken_back must mark landing revert entries as landed"
    );
}

// 恢复只走核对主干一条路：主干已经推进、核对却出了错时，处理程序不把这个请求标成
// 退回，留着“正在落地”给下一次核对；核对得了以后记成已落地，没有 rejected 事件。
#[test]
fn a_landing_whose_main_cannot_be_read_is_left_for_the_next_check() {
    let lab = Lab::new("landed-unread");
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
    let now = lab.entry(id);
    assert_eq!(now["state"], "landing", "{now} {} {}", r.out, r.err);
    assert_ne!(
        r.code, 0,
        "the runner says it could not read main: {}",
        r.out
    );
    assert_eq!(lab.count("rejected", Some(&change)), 0);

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
