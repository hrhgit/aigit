//! Fast compilation must not wait on, or publish results for, the test suite.
mod common;
use common::Lab;
use serde_json::{Value, json};
use std::fs;

fn fast(lab: &Lab) -> Value {
    let out = lab.test_cmd(&["_fast"]);
    assert_eq!(out.code, 0, "{} {}", out.err, out.out);
    serde_json::from_slice(&fs::read(lab.test_state_dir().join("fast/results.json")).unwrap())
        .unwrap()
}

#[test]
fn compile_failure_is_confirmed_attributed_and_cleared_independently() {
    let lab = Lab::new("fast-compile");
    lab.install_mock_agent();
    let compiler = json!({"reason":"compiler-message", "target":{"name":"pkg"},
        "message":{"level":"error","code":{"code":"E0061"},
        "spans":[{"is_primary":true,"file_name":"a/file.txt","line_start":1,"column_start":2}]}});
    let end = json!({"reason":"build-finished","success":false});
    let check =
        format!("if grep -q broken a/file.txt; then echo '{compiler}'; echo '{end}'; exit 1; fi");
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", &check]);
    fs::create_dir_all(lab.test_state_dir()).unwrap();
    let slow = aigit_test::state::WorkerLock::acquire_blocking(&lab.test_state_dir()).unwrap();
    assert_eq!(fast(&lab)["main"], lab.main());
    drop(slow);
    let w = lab.connect("author");
    let commit = lab.land_file(&w, "a/file.txt", "broken\n");
    let result = fast(&lab);
    assert_eq!(lab.test_status()["fast"], result);
    let issue = &result["checks"][0];
    assert_eq!(issue["culprit"], commit, "{result}");
    assert_eq!(issue["dir"], w.to_str().unwrap());
    assert_eq!(issue["diagnostics"][0]["code"], "E0061");
    assert!(lab.agent_log().contains("aigit-test-fast:"));
    assert!(!lab.test_state_dir().join("state.db").exists());
    assert!(lab.aigit_ok(&w, &["status"])["main_note"].is_null());
    lab.land_file(&w, "a/file.txt", "fixed\n");
    assert_eq!(fast(&lab)["checks"][0]["passed"], true);
    assert!(lab.agent_log().contains("--clear"));
}

#[test]
fn event_schedules_fast_check_even_without_slow_tests() {
    let lab = Lab::new("fast-event");
    let event = "{\"kind\":\"main_advanced\"}\n";
    assert_eq!(lab.call_on_event(event).0.code, 0);
    let file = lab.test_state_dir().join("fast/results.json");
    assert!(!file.exists());
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", "true"]);
    assert_eq!(lab.call_on_event(event).0.code, 0);
    lab.wait_until("fast result", || file.exists());
    assert_eq!(fast(&lab)["checks"][0]["passed"], true);
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", "false"]);
    let result = fast(&lab);
    assert_eq!(result["checks"][0]["passed"], false);
    assert!(result["checks"][0]["culprit"].is_null());
}

#[test]
fn first_event_checks_parent_and_disabling_removes_the_diagnosis() {
    let lab = Lab::new("first-fast");
    lab.install_mock_agent();
    lab.git(&lab.repo(), &["config", "aigit-test.block.api.cmd", "true"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.api.paths", "a/**"],
    );
    let key = "aigit-test.block.api.fastCmd";
    lab.git(&lab.repo(), &["config", key, "! grep -q broken a/file.txt"]);
    let w = lab.connect("author");
    lab.write(&w, "b/file.txt", "unrelated work\n");
    let commit = lab.land_file(&w, "a/file.txt", "broken\n");
    let report = fast(&lab);
    assert_eq!(report["checks"][0]["block"], "block:api");
    assert_eq!(report["checks"][0]["culprit"], commit);
    let log = lab.agent_log();
    assert!(log.contains("a/file.txt"), "{log}");
    assert!(!log.contains("b/file.txt"), "{log}");
    lab.git(&lab.repo(), &["config", "--unset", key]);
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    assert!(lab.test_status()["fast"].is_null());
    assert!(lab.agent_log().contains("--clear"));
}

#[test]
fn regular_suite_exports_only_confirmed_cargo_failures() {
    let lab = Lab::new("cargo-diagnostics");
    lab.install_mock_agent();
    let w = lab.connect("author");
    lab.write(
        &w,
        "Cargo.toml",
        "[package]\nname='diagnostic'\nversion='0.1.0'\nedition='2021'\n\n[workspace]\n",
    );
    lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let command = "cargo check --offline --message-format=json";
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", command]);
    assert_eq!(lab.test_run(false)["passed"], true);
    let commit = lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { false }\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let results = || -> Value {
        serde_json::from_slice(&fs::read(lab.test_state_dir().join("results.json")).unwrap())
            .unwrap()
    };
    let report = results();
    assert_eq!(report["main"], commit);
    assert_eq!(report["checks"][0]["culprit"], commit, "{report}");
    assert_eq!(report["checks"][0]["diagnostics"][0]["code"], "E0308");
    lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { 2 }\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(results()["checks"], json!([]));
}
