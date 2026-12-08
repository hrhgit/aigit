//! End-to-end tests for `aigit test run` exit codes:
//! 0 passed, 1 failed, 2 not tested (no command, `mode=off`, timeout).
//! Other subcommands keep exiting 0.

mod common;

use common::Lab;

/// Run `aigit test run` with and without `--json`; return (json code, json, text code).
fn run_both(lab: &Lab, all: bool) -> (i32, serde_json::Value, i32) {
    let mut args = vec!["run"];
    if all {
        args.push("--all");
    }
    let text = lab.test_cmd(&args);
    args.push("--json");
    let js = lab.test_cmd(&args);
    assert_eq!(js.json["ok"], true, "{} {}", js.out, js.err);
    (js.code, js.json, text.code)
}

#[test]
fn run_exits_0_on_pass_and_1_on_fail() {
    let lab = Lab::new("exit-pass-fail");
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "true"]);
    let (code, r, text) = run_both(&lab, false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!((code, text), (0, 0), "{r}");

    lab.git(
        &lab.repo(),
        &["config", "aigit-test.cmd", "echo broken; exit 3"],
    );
    let (code, r, text) = run_both(&lab, true);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["skipped"], false, "{r}");
    assert_eq!((code, text), (1, 1), "{r}");

    // Other subcommands are unaffected by a failing trunk.
    assert_eq!(lab.test_cmd(&["status"]).code, 0);
    assert_eq!(lab.test_cmd(&["status", "--json"]).code, 0);

    // Back to green -> 0 again.
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "true"]);
    let (code, r, text) = run_both(&lab, true);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!((code, text), (0, 0), "{r}");
}

#[test]
fn run_exits_2_when_not_tested() {
    let lab = Lab::new("exit-not-tested");

    // No test command configured.
    let (code, r, text) = run_both(&lab, false);
    assert_eq!(r["skipped"], true, "{r}");
    assert_eq!(r["notice"], "没有配测试命令", "{r}");
    assert_eq!((code, text), (2, 2), "{r}");

    // `mode=off` without `--all`.
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "true"]);
    lab.git(&lab.repo(), &["config", "aigit-test.mode", "off"]);
    let (code, r, text) = run_both(&lab, false);
    assert_eq!(r["skipped"], true, "{r}");
    assert_eq!((code, text), (2, 2), "{r}");
    lab.git(&lab.repo(), &["config", "--unset", "aigit-test.mode"]);

    // Timeout counts as not tested (run once so the test only waits 1s instead of 2s).
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "sleep 5"]);
    lab.git(&lab.repo(), &["config", "aigit-test.timeout", "1"]);
    let js = lab.test_cmd(&["run", "--all", "--json"]);
    assert_eq!(js.json["ok"], true, "{} {}", js.out, js.err);
    assert_eq!(js.json["passed"], false, "{}", js.json);
    assert_eq!(js.json["units"][0]["timed_out"], true, "{}", js.json);
    assert_eq!(js.code, 2, "{}", js.json);
}

#[test]
fn run_exits_1_when_a_real_failure_sits_beside_a_timeout() {
    let lab = Lab::new("exit-mixed");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.slow.cmd", "sleep 5"]);
    lab.git(&repo, &["config", "aigit-test.block.bad.cmd", "exit 1"]);
    lab.git(&repo, &["config", "aigit-test.timeout", "1"]);
    let js = lab.test_cmd(&["run", "--all", "--json"]);
    let (code, r) = (js.code, js.json);
    assert_eq!(r["passed"], false, "{r}");
    let units = r["units"].as_array().expect("units");
    assert!(units.iter().any(|u| u["timed_out"] == true), "{r}");
    assert!(
        units
            .iter()
            .any(|u| u["state"] != "pass" && u["timed_out"] == false),
        "{r}"
    );
    assert_eq!(code, 1, "{r}");
}
