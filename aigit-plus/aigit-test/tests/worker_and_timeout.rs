//! End-to-end tests for async `on-event`, background worker batching,
//! command timeout + child process-tree kill, dead-worker lock takeover,
//! and corrupt state DB recovery.

mod common;

use aigit_test::platform;
use common::Lab;
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn on_event_returns_immediately_and_runs_worker_in_background() {
    let lab = Lab::new("on-event-fast");
    let gate = lab.root.join("release");
    let started = lab.root.join("started");
    // Slow test script waits until `gate` appears (with safety cap so it never hangs forever).
    let script = format!(
        "touch '{s}'; n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done",
        s = started.display(),
        g = gate.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);

    let event_json = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"abc\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, elapsed) = lab.call_on_event(&event_json);
    assert_eq!(out.code, 0, "on-event failed: {} {}", out.out, out.err);
    assert!(
        elapsed < Duration::from_secs(3),
        "on-event must return immediately, took {elapsed:?}"
    );

    // Background worker starts and marks `running` in status.
    lab.wait_until("worker to start test command", || started.exists());
    let running_st = lab.test_status();
    assert!(running_st["running"].is_object(), "{running_st}");

    // Release test command -> worker finishes and clears `running`.
    fs::write(&gate, "go").unwrap();
    lab.wait_tested(&lab.main());
    let done_st = lab.test_status();
    assert_eq!(done_st["last_passed"], lab.main());
    assert!(done_st["running"].is_null());
}

#[test]
fn batching_landings_arriving_while_testing() {
    let lab = Lab::new("batching");
    let gate = lab.root.join("gate");
    let started = lab.root.join("started");
    let tested_log = lab.root.join("tested.log");
    let script = format!(
        "echo \"$AIGIT_TEST_COMMIT\" >> '{t}'; \
         if [ ! -f '{s}' ]; then \
           touch '{s}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi",
        t = tested_log.display(),
        s = started.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    // Landing 1 triggers on-event -> background worker begins testing c1 and blocks on gate.
    let c1 = lab.land_file(&w1, "a/file.txt", "v1\n");
    lab.wait_until("worker starts testing c1", || started.exists());

    // While c1 is being tested, land c2 and c3!
    let c2 = lab.land_file(&w2, "b/file.txt", "v2\n");
    let c3 = lab.land_file(&w3, "other.txt", "v3\n");

    // Status shows c1 running and [c2, c3] untested.
    let mid_st = lab.test_status();
    assert_eq!(mid_st["running"]["commit"], c1, "{mid_st}");
    assert_eq!(mid_st["untested"]["count"], 2, "{mid_st}");

    // Unblock worker -> finishes c1, then batches c2+c3 and tests c3 directly!
    fs::write(&gate, "go").unwrap();
    lab.wait_tested(&c3);

    let tested = fs::read_to_string(&tested_log).unwrap();
    let commits: Vec<&str> = tested.lines().collect();
    assert_eq!(
        commits,
        vec![c1.as_str(), c3.as_str()],
        "c2 should be batched with c3 (not tested separately); c2={c2}"
    );
}

#[test]
fn timeout_marks_failure_and_kills_child_process_tree() {
    let lab = Lab::new("timeout-kill");
    let pid_file = lab.root.join("child.pid");
    // Spawn a background grandchild `sleep 60`, record its PID, and wait forever.
    let script = format!(
        "echo 'about to hang'; sleep 60 & echo $! > '{}'; wait",
        pid_file.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    lab.git(&lab.repo(), &["config", "aigit-test.timeout", "1"]);

    let start = Instant::now();
    let r = lab.test_run(false);
    let elapsed = start.elapsed();

    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["timed_out"], true, "{r}");
    assert!(
        elapsed < Duration::from_secs(10),
        "timed-out test took too long: {elapsed:?}"
    );

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["timed_out"], true, "{st}");
    assert!(
        st["failures"][0]["output_tail"]
            .as_str()
            .unwrap_or("")
            .contains("超时"),
        "{st}"
    );

    // Verify grandchild `sleep 60` process was killed as part of the process tree!
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("child.pid written")
        .trim()
        .parse()
        .expect("numeric pid");
    lab.wait_until("grandchild process to exit after kill_tree", || {
        !platform::is_process_alive(pid)
    });
}

#[test]
fn dead_worker_lock_is_detected_and_taken_over() {
    let lab = Lab::new("dead-worker");
    let started = lab.root.join("started");
    let child_pid_file = lab.root.join("sleep.pid");
    // First run stalls so we can kill the worker mid-run.
    let script = format!(
        "if [ ! -f '{s}' ]; then sleep 60 & echo $! > '{p}'; touch '{s}'; wait; fi",
        s = started.display(),
        p = child_pid_file.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);

    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, _) = lab.call_on_event(&ev);
    assert_eq!(out.code, 0);

    lab.wait_until("worker starts and writes running pid", || {
        started.exists()
            && lab.test_status()["running"]["pid"]
                .as_u64()
                .is_some_and(|p| p > 0)
    });

    let worker_pid = lab.test_status()["running"]["pid"].as_u64().unwrap() as u32;
    assert!(platform::is_process_alive(worker_pid));

    // Kill the background worker abruptly (and clean up its sleep grandchild).
    platform::kill_pid(worker_pid);
    if let Ok(text) = fs::read_to_string(&child_pid_file)
        && let Ok(cpid) = text.trim().parse::<u32>()
    {
        platform::kill_pid(cpid);
    }

    // Lock is released by OS on death: status immediately recognizes worker is gone!
    lab.wait_until("status detects dead worker", || {
        lab.test_status()["running"].is_null()
    });

    // A new `on-event` immediately takes over the lock and finishes testing!
    let (out2, _) = lab.call_on_event(&ev);
    assert_eq!(out2.code, 0);
    lab.wait_tested(&lab.main());
    assert_eq!(lab.test_status()["last_passed"], lab.main());
}

#[test]
fn corrupted_state_db_recovers_and_recomputes() {
    let lab = Lab::new("corrupt-db");
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "exit 0"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Corrupt state.db on disk to simulate severe disk/power corruption.
    let db_path = lab.test_state_dir().join("state.db");
    fs::write(&db_path, b"not a valid sqlite database at all!!!").unwrap();

    // `status` detects corruption, quarantines it, and recovers cleanly.
    let st = lab.test_status();
    assert_eq!(st["ok"], true, "{st}");
    assert!(st["last_tested"].is_null(), "{st}");
    assert!(lab.test_state_dir().join("state.db.bad").is_file());

    // Subsequent `run` re-tests cleanly and passes.
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(lab.test_status()["last_passed"], lab.main());
}

#[test]
fn test_command_does_not_inherit_aigit_dir_or_aigit_exe() {
    let lab = Lab::new("strip-aigit-env");
    let script = "if [ -n \"${AIGIT_DIR+x}\" ] || [ -n \"${AIGIT_EXE+x}\" ]; then \
                  echo \"leaked AIGIT_DIR=${AIGIT_DIR:-} AIGIT_EXE=${AIGIT_EXE:-}\" >&2; exit 1; \
                  fi";
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", script]);

    // Trigger via `on-event` -> `_worker` explicitly sets `AIGIT_DIR` and `AIGIT_EXE`.
    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, _) = lab.call_on_event(&ev);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    lab.wait_tested(&lab.main());
    let st = lab.test_status();
    assert_eq!(
        st["last_passed"],
        lab.main(),
        "worker leaked AIGIT_DIR or AIGIT_EXE into test command: {st}"
    );
}

#[test]
fn foreground_run_wakes_worker_for_landing_arriving_while_locked() {
    let lab = Lab::new("fg-wakeup");
    let gate = lab.root.join("gate");
    let started = lab.root.join("started");
    let c1 = lab.main();
    let script = format!(
        "if [ ! -f '{s}' ]; then \
           touch '{s}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi",
        s = started.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);

    let w1 = lab.connect("w1");
    let c2 = std::thread::scope(|s| {
        let fg = s.spawn(|| lab.test_run(false));
        lab.wait_until("foreground run starts testing c1", || started.exists());

        // Land c2 while `run_foreground` holds `worker.lock`, and flush on-event
        // so its wakeup runs and skips spawning `_worker` while the lock is busy.
        let c2 = lab.land_file(&w1, "a/file.txt", "v2\n");
        lab.aigit_ok(&lab.repo(), &["plugin", "run"]);

        fs::write(&gate, "go").unwrap();
        let report = fg.join().expect("foreground run thread");
        assert_eq!(report["commit"], c1, "{report}");
        assert_eq!(report["passed"], true, "{report}");
        c2
    });

    // After releasing `worker.lock`, `run_foreground` must spawn `_worker` for c2.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if lab.test_status()["last_tested"] == c2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let st = lab.test_status();
    assert_eq!(
        st["last_tested"], c2,
        "landing c2 arrived during run_foreground and was never tested: {st}"
    );
    assert_eq!(st["last_passed"], c2, "{st}");
    assert_eq!(st["untested"]["count"], 0, "{st}");
}
