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
    lab.hook("cat > /dev/null; sleep 2; exit 0");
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
        assert!(
            lab.data().join("queue.log").exists(),
            "{point}: no runner was started"
        );

        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.busy_timeout(Duration::from_millis(100)).unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let state: String = db
                .query_row("SELECT state FROM queue WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .unwrap();
            if state == "landed" {
                break;
            }
            assert!(
                Instant::now() < until,
                "{point}: runner did not recover entry {id}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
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
