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

/// Scenario 2: An unrelated flaky failure on the good side must not mask a
/// deterministic failure item or turn it into `flaky`.
#[test]
fn good_side_unrelated_flake_does_not_hide_deterministic_culprit() {
    let lab = Lab::new("good-side-flake");
    lab.install_mock_agent();

    let script = lab.root.join("run_suite.sh");
    // `test_det` fails deterministically iff `a/file.txt` contains `broken`.
    // `test_other` fails whenever `a/file.txt` does NOT contain `broken` on the
    // 2nd+ invocation (simulating an unrelated flaky failure on the good side
    // during boundary confirmation!).
    let marker = lab.root.join("good_hits");
    lab.write_exec(
        &script,
        &format!(
            r#"#!/bin/sh
set -eu
det_fail=0
other_fail=0
if grep -q broken a/file.txt 2>/dev/null; then
  det_fail=1
else
  n=0
  if [ -f '{m}' ]; then n=$(cat '{m}'); fi
  n=$((n + 1))
  echo "$n" > '{m}'
  if [ "$n" -ge 2 ]; then
    other_fail=1
  fi
fi
{{
  echo '<testsuite tests="2">'
  if [ "$det_fail" -eq 1 ]; then
    echo '  <testcase classname="pkg::all" name="det::breaks"><failure message="boom"/></testcase>'
  else
    echo '  <testcase classname="pkg::all" name="det::breaks"/>'
  fi
  if [ "$other_fail" -eq 1 ]; then
    echo '  <testcase classname="pkg::all" name="other::flaky"><failure message="flake"/></testcase>'
  else
    echo '  <testcase classname="pkg::all" name="other::flaky"/>'
  fi
  echo '</testsuite>'
}} > report.xml
if [ "$det_fail" -eq 1 ] || [ "$other_fail" -eq 1 ]; then exit 1; fi
"#,
            m = marker.display()
        ),
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.cmd", script.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.report", "report.xml"]);

    let c0 = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["last_passed"], c0);

    let wa = lab.connect("author-a");
    let c1 = lab.land_file(&wa, "a/file.txt", "broken\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["state"], "failing", "{r}");
    assert_eq!(r["units"][0]["culprit"], c1, "{r}");

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["culprit"]["commit"], c1, "{st}");
    let log = lab.agent_log();
    assert!(
        log.contains(wa.to_str().unwrap()),
        "author A must be notified despite unrelated good-side flake:\n{log}"
    );
}

/// Scenario 3: A's compile error blocks B's compile error (`app` not built);
/// when A fixes A's error and exposes B's error, bisect merges A's fix onto
/// intermediate commits and blames B, not A's fix.
#[test]
fn blocked_compile_error_attributes_to_introducing_commit_after_fix() {
    let lab = Lab::new("blocked-compile");
    lab.install_mock_agent();

    let script = lab.root.join("mock_cargo.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
if grep -q broken a/core.txt 2>/dev/null; then
  echo '{"reason":"compiler-message","target":{"name":"core","kind":["lib"]},"message":{"level":"error","message":"cannot find value `x`","code":{"code":"E0425"},"spans":[{"is_primary":true,"file_name":"a/core.txt","line_start":1,"column_start":1}]}}'
  echo '{"reason":"build-finished","success":false}'
  exit 101
fi
echo '{"reason":"compiler-artifact","target":{"name":"core","kind":["lib"]},"profile":{"test":false}}'
echo '{"reason":"compiler-artifact","target":{"name":"core","kind":["lib"]},"profile":{"test":true}}'
if grep -q broken b/app.txt 2>/dev/null; then
  echo '{"reason":"compiler-message","target":{"name":"app","kind":["bin"]},"message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"is_primary":true,"file_name":"b/app.txt","line_start":1,"column_start":1}]}}'
  echo '{"reason":"build-finished","success":false}'
  exit 101
fi
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":false}}'
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":true}}'
echo '{"reason":"build-finished","success":true}'
exit 0
"#,
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.cmd",
            &format!("{} --message-format=json", script.display()),
        ],
    );

    let wa = lab.connect("author-a");
    let wb = lab.connect("author-b");
    lab.write(&wa, "a/core.txt", "ok\n");
    let c0 = lab.land_file(&wa, "b/app.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["last_passed"], c0);

    // A breaks core -> B breaks app (hidden behind core's compile error) -> A fixes core.
    let _c1_a_breaks = lab.land_file(&wa, "a/core.txt", "broken\n");
    let c2_b_breaks = lab.land_file(&wb, "b/app.txt", "broken\n");
    let _c3_a_fixes = lab.land_file(&wa, "a/core.txt", "fixed\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(
        r["units"][0]["culprit"], c2_b_breaks,
        "must blame B's commit {c2_b_breaks}, not A's fix: {r}"
    );
    let log = lab.agent_log();
    assert!(
        log.contains(wb.to_str().unwrap()) && !log.contains(wa.to_str().unwrap()),
        "only author B should receive the todo:\n{log}"
    );
}

/// Scenario 4: Same hidden compile error, but merging A's fix onto intermediate
/// commits hits a merge conflict -> unresolved candidates, no agent todo sent.
#[test]
fn blocked_compile_error_with_merge_conflict_lists_candidates_without_todo() {
    let lab = Lab::new("blocked-conflict");
    lab.install_mock_agent();

    let script = lab.root.join("mock_cargo_conflict.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
if grep -q 'core=broken' a/shared.txt 2>/dev/null; then
  echo '{"reason":"compiler-message","target":{"name":"core","kind":["lib"]},"message":{"level":"error","message":"core syntax error","code":{"code":"E0425"},"spans":[{"is_primary":true,"file_name":"a/shared.txt","line_start":1,"column_start":1}]}}'
  echo '{"reason":"build-finished","success":false}'
  exit 101
fi
echo '{"reason":"compiler-artifact","target":{"name":"core","kind":["lib"]},"profile":{"test":false}}'
echo '{"reason":"compiler-artifact","target":{"name":"core","kind":["lib"]},"profile":{"test":true}}'
if grep -q 'app=broken' a/shared.txt 2>/dev/null; then
  echo '{"reason":"compiler-message","target":{"name":"app","kind":["bin"]},"message":{"level":"error","message":"app type mismatch","code":{"code":"E0308"},"spans":[{"is_primary":true,"file_name":"a/shared.txt","line_start":2,"column_start":1}]}}'
  echo '{"reason":"build-finished","success":false}'
  exit 101
fi
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":false}}'
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":true}}'
echo '{"reason":"build-finished","success":true}'
exit 0
"#,
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.cmd",
            &format!("{} --message-format=json", script.display()),
        ],
    );

    let wa = lab.connect("author-a");
    let wb = lab.connect("author-b");
    let _c0 = lab.land_file(&wa, "a/shared.txt", "core=ok\napp=ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    // c1 (A): breaks core on line 1.
    let _c1 = lab.land_file(&wa, "a/shared.txt", "core=broken_v1\napp=ok\n");
    // c2 (B): also rewrites line 1 AND breaks app on line 2 (conflicts with A's fix on line 1!).
    let _c2 = lab.land_file(&wb, "a/shared.txt", "core=broken_v2\napp=broken\n");
    // c3 (A): fixes line 1, exposing app's error on line 2.
    let _c3 = lab.land_file(&wa, "a/shared.txt", "core=fixed\napp=broken\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["state"], "failing", "{r}");
    assert!(
        r["units"][0]["culprit"].is_null(),
        "conflict must not guess a single culprit: {r}"
    );
    let st = lab.test_status();
    let item = &st["failures"][0]["items"][0];
    assert_eq!(item["state"], "unresolved", "{st}");
    let cands = item["candidates"].as_array().unwrap();
    assert!(
        cands.len() >= 2,
        "conflict must list multiple candidates: {st}"
    );
    assert!(
        lab.agent_log().trim().is_empty(),
        "candidates must not send a todo:\n{}",
        lab.agent_log()
    );
}

/// Scenario 5: Shifting a compile error's line number by editing earlier lines
/// does not turn it into a new error or re-attribute it to the mover.
#[test]
fn compile_error_moving_lines_stays_same_item() {
    let lab = Lab::new("compile-line-move");
    lab.install_mock_agent();

    let script = lab.root.join("mock_line_cargo.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
line=$(grep -n 'broken' a/file.txt 2>/dev/null | head -n 1 | cut -d: -f1 || true)
if [ -n "$line" ]; then
  echo "{\"reason\":\"compiler-message\",\"target\":{\"name\":\"app\",\"kind\":[\"bin\"]},\"message\":{\"level\":\"error\",\"message\":\"mismatched types\",\"code\":{\"code\":\"E0308\"},\"spans\":[{\"is_primary\":true,\"file_name\":\"a/file.txt\",\"line_start\":${line},\"column_start\":1}]}}"
  echo '{"reason":"build-finished","success":false}'
  exit 101
fi
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":false}}'
echo '{"reason":"compiler-artifact","target":{"name":"app","kind":["bin"]},"profile":{"test":true}}'
echo '{"reason":"build-finished","success":true}'
exit 0
"#,
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.fastCmd",
            &format!("{} --message-format=json", script.display()),
        ],
    );

    let wa = lab.connect("author-a");
    let wb = lab.connect("author-b");
    let _c0 = lab.land_file(&wa, "a/file.txt", "clean-base\n");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);

    // A breaks line 1.
    let c1 = lab.land_file(&wa, "a/file.txt", "broken\n");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    let st1 = lab.test_status();
    assert_eq!(st1["fast"]["checks"][0]["culprit"], c1, "{st1}");

    // B syncs and inserts blank lines above so the same error moves to line 4.
    lab.aigit_ok(&wb, &["sync"]);
    let _c2 = lab.land_file(&wb, "a/file.txt", "\n\n\nbroken\n");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    let st2 = lab.test_status();
    assert_eq!(
        st2["fast"]["checks"][0]["culprit"], c1,
        "moving lines must keep original culprit {c1}: {st2}"
    );
    let log = lab.agent_log();
    assert!(
        !log.contains(wb.to_str().unwrap()),
        "author B who only moved lines must not be notified:\n{log}"
    );
}

/// Rerun config validation (requires `report`) and Nextest-style single-test
/// rerun command with placeholders inside single quotes.
#[test]
fn rerun_requires_report_and_nextest_filter_bisects_single_test() {
    let lab = Lab::new("rerun-nextest");
    lab.install_mock_agent();

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.cmd", "true"]);
    lab.git(
        &repo,
        &["config", "aigit-test.rerun", "echo {class} {name}"],
    );
    let bad = lab.test_cmd(&["status", "--json"]);
    assert_ne!(bad.code, 0, "rerun without report must fail: {}", bad.out);
    assert_eq!(bad.json["error"], "config", "{}", bad.out);

    let log_file = lab.root.join("invocations.log");
    let full_script = lab.root.join("full.sh");
    let rerun_script = lab.root.join("rerun.sh");
    lab.write_exec(
        &full_script,
        &format!(
            r#"#!/bin/sh
echo "FULL $AIGIT_TEST_COMMIT" >> '{log}'
if grep -q 'new_test=fail' a/file.txt 2>/dev/null; then
  cat > report.xml <<'EOF'
<testsuite tests="2">
  <testcase classname="pkg::all" name="mod_x::old_ok"/>
  <testcase classname="pkg::all" name="mod_x::new_test"><failure message="bad"/></testcase>
</testsuite>
EOF
  exit 1
else
  cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="mod_x::old_ok"/>
</testsuite>
EOF
  exit 0
fi
"#,
            log = log_file.display()
        ),
    );
    lab.write_exec(
        &rerun_script,
        &format!(
            r#"#!/bin/sh
echo "RERUN $AIGIT_TEST_COMMIT $*" >> '{log}'
# Only run when the test exists in this commit; otherwise exit 0 with no report
# (matching `cargo nextest run --no-tests=pass`).
if grep -q 'new_test=fail' a/file.txt 2>/dev/null; then
  cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="mod_x::new_test"><failure message="bad"/></testcase>
</testsuite>
EOF
  exit 1
fi
exit 0
"#,
            log = log_file.display()
        ),
    );

    lab.git(
        &repo,
        &["config", "aigit-test.cmd", full_script.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.report", "report.xml"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.rerun",
            &format!(
                "{} -E 'binary_id(={{class}}) & test(={{name}})'",
                rerun_script.display()
            ),
        ],
    );

    let wa = lab.connect("author-a");
    let _c0 = lab.land_file(&wa, "a/file.txt", "base\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    let c1 = lab.land_file(&wa, "a/file.txt", "new_test=fail\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["culprit"], c1, "{r}");

    let invocations = fs::read_to_string(&log_file).unwrap();
    assert!(
        invocations.contains("RERUN")
            && invocations.contains("binary_id(=pkg::all) & test(=mod_x::new_test)"),
        "expected Nextest-style single-quoted filter expansion:\n{invocations}"
    );
    let full_runs = invocations
        .lines()
        .filter(|l| l.starts_with("FULL "))
        .count();
    assert_eq!(
        full_runs, 2,
        "full command should only run on c0 and c1, not during bisect:\n{invocations}"
    );
}
