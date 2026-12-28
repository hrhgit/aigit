//! Integration tests for per-item failure attribution, `not_run`, `rerun`,
//! fast-compile-first, tell reconciliation, and multi-machine item delivery.

use crate::common::Lab;
use std::fs;

/// Scenario 6: Missing command (exit 127) is not counted as a failure, preserves
/// prior records untouched, emits a clear `not_run` alarm explaining `aigit-test.env`
/// and `PATH`, writes a "没跑起来" note instead of `tests: fail`, does not cache,
/// and recovers cleanly once the tool is supplied via `aigit-test.env`.
#[test]
fn missing_command_not_run_preserves_record_alarms_and_recovers() {
    let lab = Lab::new("not-run-missing-cmd");
    lab.install_mock_agent();

    // Create a fake tool binary in a custom directory NOT initially on PATH.
    let tool_dir = lab.root.join("extra-tools");
    fs::create_dir_all(&tool_dir).unwrap();
    let tool_bin = tool_dir.join("my-custom-checker");
    lab.write_exec(&tool_bin, "#!/bin/sh\n! grep -q bad a/file.txt\n");

    let repo = lab.repo();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let with_tool = format!("{}:{orig_path}", tool_dir.display());
    lab.git(&repo, &["config", "aigit-test.cmd", "my-custom-checker"]);
    lab.git(
        &repo,
        &["config", "aigit-test.env", &format!("PATH={with_tool}")],
    );

    // 1. Baseline passes with tool available.
    let c0 = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["last_passed"], c0);

    // 2. Remove `aigit-test.env` so `my-custom-checker` is missing (exit 127) and land c1.
    lab.git(&repo, &["config", "--unset", "aigit-test.env"]);
    let w1 = lab.connect("w1");
    let c1 = lab.land_keep_change(&w1, "a/file.txt", "ok-v2\n");

    let r = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r.code, 2, "not_run must exit 2: {} {}", r.out, r.err);
    assert_eq!(r.json["passed"], false, "{}", r.out);
    assert_eq!(r.json["units"][0]["state"], "not_run", "{}", r.out);
    assert_eq!(r.json["units"][0]["not_run"], true, "{}", r.out);

    // Must not count as failure, must preserve last_passed = c0, must not notify agent.
    let st = lab.test_status();
    assert!(
        st["failures"].as_array().unwrap().is_empty(),
        "not_run must not become a failure: {st}"
    );
    assert_eq!(st["last_passed"], c0, "last_passed preserved: {st}");
    assert!(lab.agent_log().trim().is_empty(), "must not tell agent");

    // Alarm kind is `not_run`, naming the command and explaining `aigit-test.env` + `PATH`.
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "not_run", "{st}");
    let text = alarms[0]["text"].as_str().unwrap();
    assert!(
        text.contains("my-custom-checker")
            && text.contains("aigit-test.env")
            && text.contains("PATH"),
        "not_run alarm must explain command and aigit-test.env PATH: {text}"
    );

    // Commit note says "没跑起来", NOT `tests: fail`.
    let note = lab.git(&repo, &["notes", "--ref=aigit", "show", &c1]);
    assert!(
        note.contains("没跑起来") && !note.contains("tests: fail"),
        "note should say 没跑起来 without tests: fail:\n{note}"
    );

    // 3. Restore PATH via `aigit-test.env`: `_tick` automatically retries on the same commit!
    lab.git(
        &repo,
        &["config", "aigit-test.env", &format!("PATH={with_tool}")],
    );
    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    lab.wait_until_ok("auto retry recovers after PATH restored", || {
        let st = lab.test_status();
        if st["last_passed"] == c1 && st["alarms"].as_array().unwrap().is_empty() {
            Ok(())
        } else {
            Err(st)
        }
    });

    // 4. Also verify preserving an EXISTING failure record untouched when `not_run` strikes!
    let c2 = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let st_fail = lab.test_status();
    assert_eq!(st_fail["failures"][0]["culprit"]["commit"], c2, "{st_fail}");

    lab.git(&repo, &["config", "--unset", "aigit-test.env"]);
    let _c3 = lab.land_file(&w1, "b/file.txt", "touch\n");
    let r3 = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r3.code, 2, "not_run on failing block exits 2: {}", r3.out);
    let st_kept = lab.test_status();
    assert_eq!(
        st_kept["failures"][0]["culprit"]["commit"], c2,
        "original failure record preserved: {st_kept}"
    );
    assert_eq!(
        st_kept["failures"][0]["subsequent_failures"], 0,
        "not_run must not increment subsequent_failures: {st_kept}"
    );
    assert!(
        st_kept["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "not_run"),
        "{st_kept}"
    );
}
