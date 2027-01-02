//! Periodic recovery of an unfinished result and of held agent delivery.

use crate::common::Lab;
use aigit_test::state::is_worker_locked;
use std::{fs, time::Duration};

#[test]
fn repeated_refresh_runs_a_persistently_timed_out_command_only_twice() {
    let lab = Lab::new("resume-timeout-budget");
    let runs = lab.root.join("runs");
    lab.config("aigit-test.timeout", "1");
    lab.config(
        "aigit-test.cmd",
        &format!("echo ran >> '{}'; sleep 10", runs.display()),
    );
    assert_eq!(lab.test_cmd(&["install"]).code, 0);

    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    lab.wait_tested(&lab.main());
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);

    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    let count = || fs::read_to_string(&runs).unwrap().lines().count();
    lab.wait_until("the automatic retry starts", || count() >= 2);
    lab.wait_until("the automatic retry finishes", || {
        !is_worker_locked(&lab.test_state_dir()).unwrap()
    });

    for _ in 0..4 {
        assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(count(), 2);
    }

    let manual = lab.test_cmd(&["run", "--fresh", "--json"]);
    assert_eq!(manual.json["units"][0]["timed_out"], true, "{manual:?}");
    assert_eq!(count(), 3);
}

#[test]
fn refresh_retries_delivery_while_the_author_is_absent_without_retesting() {
    let lab = Lab::new("resume-held");
    let runs = lab.root.join("runs");
    lab.config(
        "aigit-test.cmd",
        &format!("echo ran >> '{}'; ! grep -q bad a/file.txt", runs.display()),
    );
    assert_eq!(lab.test_run(false)["passed"], true);
    let work = lab.connect("author");
    let main = lab.land_keep_change(&work, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(lab.test_status()["held"][0]["reason"], "no_agent");
    let count = || fs::read_to_string(&runs).unwrap().lines().count();
    let initial_count = count();
    let db = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    let run_records = || {
        db.query_row("SELECT COUNT(*) FROM run_history", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let initial_records = run_records();

    for _ in 0..3 {
        lab.aigit_ok(&lab.repo(), &["fix", "_tick"]);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(count(), initial_count);
        assert_eq!(run_records(), initial_records);
    }
    assert_eq!(lab.test_status()["held"][0]["reason"], "no_agent");

    lab.install_mock_agent();
    lab.aigit_ok(&lab.repo(), &["fix", "_tick"]);
    lab.wait_until("the stored failure is delivered", || {
        lab.test_status()["notifications"][0]["main"] == main
    });
    assert!(lab.agent_log().contains(" --need act "));
    assert_eq!(count(), initial_count);
    assert_eq!(run_records(), initial_records);
}

#[test]
fn background_rounds_rest_and_then_test_what_came_in_together() {
    let lab = Lab::new("rest-hours");
    let runs = lab.root.join("runs");
    lab.config(
        "aigit-test.cmd",
        &format!("echo ran >> '{}'", runs.display()),
    );
    lab.config("aigit-test.restHours", "6");
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    let count = || fs::read_to_string(&runs).unwrap().lines().count();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(count(), 1);

    let work = lab.connect("author");
    lab.land_file(&work, "a/file.txt", "one\n");
    let latest = lab.land_file(&work, "a/file.txt", "two\n");
    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(), 1);
    let status = lab.test_status();
    assert_eq!(status["untested"]["count"], 2, "{status}");
    assert!(status["rest_until"].is_number(), "{status}");

    let db = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    db.execute(
        "UPDATE meta SET value = CAST(value - 6 * 3600 AS TEXT) WHERE key = 'tested_at'",
        [],
    )
    .unwrap();
    drop(db);
    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    lab.wait_tested(&latest);
    assert_eq!(count(), 2);

    // Asking for a run by hand never waits.
    lab.land_file(&work, "a/file.txt", "three\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(count(), 3);
}
