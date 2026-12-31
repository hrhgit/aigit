//! Integration tests for per-item failure reconciliation, failed `--clear`
//! retry, unified fast+full single todo lifecycle, 10-item per-round cap, and
//! multi-machine receiver per-item delivery.

use crate::common::Lab;
use serde_json::{Value, json};
use std::fs;

/// Observe the actual changes requests. Each round resolves all owners once
/// while recording evidence, then refreshes the directories once at delivery.
#[cfg(unix)]
fn check_batched_lookups(lab: &Lab, changes: usize) {
    use crate::common;
    let wrapper = lab.root.join("lookup-log");
    lab.write_exec(
        &wrapper,
        r#"#!/bin/sh
if test "$1" = request; then
    while IFS= read -r request || [ -n "$request" ]; do
        printf '%s\n' "$request" >> "$HOME/lookups.jsonl"
        printf '%s\n' "$request"
    done | exec "$LOOKUP_AIGIT" "$@"
    exit $?
fi
exec "$LOOKUP_AIGIT" "$@"
"#,
    );
    let result = lab.run_program(
        std::path::Path::new(common::test_bin()),
        &lab.repo(),
        &["run", "--json"],
        &[
            ("AIGIT_EXE", wrapper.to_str().unwrap()),
            ("LOOKUP_AIGIT", common::aigit_bin().to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(result.json["ok"], true, "{} {}", result.out, result.err);
    assert_eq!(result.json["passed"], false, "{}", result.out);
    assert_eq!(result.code, common::expected_run_code(&result.json));
    let captured = fs::read_to_string(lab.root.join("lookups.jsonl")).unwrap();
    let batches: Vec<Value> = captured
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|req| req["op"] == "changes" && req["ids"].is_array())
        .map(|req| req["ids"].clone())
        .collect();
    assert_eq!(batches.len(), 2, "{batches:?}");
    for batch in &batches {
        let ids = batch.as_array().unwrap();
        assert_eq!(ids.len(), changes, "{batches:?}");
        assert_eq!(
            ids.iter()
                .filter_map(Value::as_str)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            changes,
            "{batches:?}"
        );
    }
}

#[cfg(not(unix))]
fn check_batched_lookups(lab: &Lab, _changes: usize) {
    assert_eq!(lab.test_run(false)["passed"], false);
}

/// Scenario 1: Author A breaks test_a; while still broken, Author B breaks
/// test_b. Each test is attributed independently to its own landing and each
/// author receives only their own todo. When A fixes test_a, A's todo is
/// cleared while B's stays active.
#[test]
fn two_authors_break_two_tests_separate_attribution_and_partial_clear() {
    let lab = Lab::new("two-authors-two-tests");
    lab.install_mock_agent();

    let script = lab.root.join("suite_two.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
set -eu
fail=0
{
  echo '<testsuite tests="2">'
  if grep -q bad a/file.txt 2>/dev/null; then
    echo '  <testcase classname="pkg::all" name="mod_a::test_a" file="a/file.txt"><failure message="a broken"/></testcase>'
    fail=1
  else
    echo '  <testcase classname="pkg::all" name="mod_a::test_a" file="a/file.txt"/>'
  fi
  if grep -q bad b/file.txt 2>/dev/null; then
    echo '  <testcase classname="pkg::all" name="mod_b::test_b" file="b/file.txt"><failure message="b broken"/></testcase>'
    fail=1
  else
    echo '  <testcase classname="pkg::all" name="mod_b::test_b" file="b/file.txt"/>'
  fi
  echo '</testsuite>'
} > report.xml
exit "$fail"
"#,
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.cmd", script.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.report", "report.xml"]);

    let wa = lab.connect("author-a");
    let wb = lab.connect("author-b");
    let _c0 = lab.land_file(&wa, "a/file.txt", "clean-a\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    // A breaks test_a.
    let c1 = lab.land_file(&wa, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let st1 = lab.test_status();
    let items1 = st1["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items1.len(), 1, "{st1}");
    assert_eq!(items1[0]["name"], "pkg::all::mod_a::test_a");
    assert_eq!(items1[0]["culprit"], c1);
    assert_eq!(st1["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(st1["notifications"][0]["culprit_commit"], c1);

    // While test_a is still broken, B breaks test_b.
    let c2 = lab.land_file(&wb, "b/file.txt", "bad\n");
    check_batched_lookups(&lab, 2);
    let st2 = lab.test_status();
    let items2 = st2["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items2.len(), 2, "{st2}");
    let item_a = items2
        .iter()
        .find(|i| i["name"] == "pkg::all::mod_a::test_a")
        .unwrap();
    let item_b = items2
        .iter()
        .find(|i| i["name"] == "pkg::all::mod_b::test_b")
        .unwrap();
    assert_eq!(item_a["culprit"], c1, "{st2}");
    assert_eq!(item_b["culprit"], c2, "{st2}");
    // Single-value block culprit picks earliest (`c1`).
    assert_eq!(st2["failures"][0]["culprit"]["commit"], c1, "{st2}");

    // Both A and B have independent active notifications.
    let notifs2 = st2["notifications"].as_array().unwrap();
    assert_eq!(notifs2.len(), 2, "{st2}");
    assert!(notifs2.iter().any(|n| n["culprit_commit"] == c1));
    assert!(notifs2.iter().any(|n| n["culprit_commit"] == c2));

    // Text output groups items by culprit commit; commit note lists both culprits.
    let txt = lab.test_cmd(&["status"]);
    assert_eq!(txt.code, 0, "{}", txt.err);
    assert!(
        txt.out.contains(&c1[..8]) && txt.out.contains(&c2[..8]),
        "status text should list both culprits:\n{}",
        txt.out
    );
    let note2 = lab.git(&repo, &["notes", "--ref=aigit", "show", &c2]);
    assert!(
        note2.contains(&format!("culprit: {c1}")) && note2.contains(&format!("culprit: {c2}")),
        "commit note must list both culprits:\n{note2}"
    );

    // Clear log, then A fixes test_a while B's test_b stays broken.
    fs::write(lab.root.join("agent.log"), "").unwrap();
    let c3 = lab.land_file(&wa, "a/file.txt", "fixed\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let st3 = lab.test_status();
    let items3 = st3["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items3.len(), 1, "{st3}");
    assert_eq!(items3[0]["name"], "pkg::all::mod_b::test_b");
    assert_eq!(items3[0]["culprit"], c2);
    let notifs3 = st3["notifications"].as_array().unwrap();
    assert_eq!(notifs3.len(), 1, "only B's todo should remain: {st3}");
    assert_eq!(notifs3[0]["culprit_commit"], c2);
    assert_eq!(notifs3[0]["main"], c3);

    let log3 = lab.agent_log();
    assert!(
        log3.contains("--clear") && log3.contains(&format!("aigit-test:@all:{c1}")),
        "A's todo must be cleared:\n{log3}"
    );
    assert!(
        !log3.contains(&format!("--clear --key aigit-test:@all:{c2}")),
        "B's todo must NOT be cleared:\n{log3}"
    );
}

/// Scenario 8: External `aigit-agent tell --clear` fails once; the `tells`
/// record is preserved (never dropped) and retried cleanly on the next round.
#[test]
fn failed_clear_retains_record_and_retries_next_round() {
    let lab = Lab::new("failed-clear-retry");
    let clear_fail_once = lab.root.join("clear_failed_once");
    let log = lab.root.join("agent.log");

    // Custom mock aigit-agent: fails on the VERY FIRST `--clear`, succeeds after.
    let bin = lab.root.join("bin/aigit-agent");
    lab.write_exec(
        &bin,
        &format!(
            r#"#!/bin/sh
if [ "${{1:-}}" = "tell" ]; then
  body=$(cat)
  is_clear=0
  for arg in "$@"; do
    if [ "$arg" = "--clear" ]; then is_clear=1; fi
  done
  if [ "$is_clear" -eq 1 ] && [ ! -f '{marker}' ]; then
    touch '{marker}'
    printf 'FAIL_CLEAR cwd=%s args=%s\n' "$(pwd)" "$*" >> '{log}'
    echo '{{"ok":false,"error":"tell_failed","message":"simulated transient clear error"}}'
    exit 1
  fi
  printf 'OK cwd=%s args=%s stdin=%s\n' "$(pwd)" "$*" "$body" >> '{log}'
  echo '{{"ok":true,"delivered":true}}'
  exit 0
fi
echo '{{"ok":true}}'
"#,
            marker = clear_fail_once.display(),
            log = log.display(),
        ),
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.cmd", "! grep -q bad a/file.txt"],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let wa = lab.connect("author-a");
    let c1 = lab.land_file(&wa, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    // Fix the failure: `--clear` fails once!
    let _c2 = lab.land_file(&wa, "a/file.txt", "fixed\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    // Verify `tells` still retains the un-cleared row in `state.db`!
    let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    let remaining: i64 = conn
        .query_row("SELECT COUNT(*) FROM tells", [], |r| r.get(0))
        .unwrap();
    drop(conn);
    assert_eq!(
        remaining, 1,
        "failed --clear must retain the row in `tells` for retry"
    );

    // Trigger `_tick` (next round / periodic retry): retries `--clear` and removes the row!
    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    lab.wait_until("failed clear retried and removed from tells", || {
        let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM tells", [], |r| r.get(0))
            .unwrap();
        n == 0
    });

    let recorded = fs::read_to_string(&log).unwrap();
    assert!(
        recorded.contains("FAIL_CLEAR") && recorded.contains("OK ") && recorded.contains(&c1),
        "expected one failed clear followed by successful retry:\n{recorded}"
    );
}

/// Scenario 9 (full lifecycle): Compile failure skips full suite (0 executions)
/// and produces a single unified todo (no `aigit-test-fast:` duplicate). When
/// compile is fixed while a test still fails from the same landing, the full
/// suite runs and the existing todo is updated to the test failure.
#[test]
fn compile_failure_skips_full_single_todo_then_switches_to_test_on_fix() {
    let lab = Lab::new("compile-then-test-todo");
    lab.install_mock_agent();

    let fast_log = lab.root.join("fast_runs.log");
    let full_log = lab.root.join("full_runs.log");
    let fast_script = lab.root.join("fast.sh");
    let full_script = lab.root.join("full.sh");

    lab.write_exec(
        &fast_script,
        &format!(
            r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT" >> '{log}'
if grep -q 'bad' a/compile.txt 2>/dev/null; then
  echo '{{"reason":"compiler-message","target":{{"name":"app","kind":["bin"]}},"message":{{"level":"error","message":"expected semicolon","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"a/compile.txt","line_start":1,"column_start":1}}]}}}}'
  echo '{{"reason":"build-finished","success":false}}'
  exit 101
fi
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":false}}}}'
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":true}}}}'
echo '{{"reason":"build-finished","success":true}}'
exit 0
"#,
            log = fast_log.display(),
        ),
    );
    lab.write_exec(
        &full_script,
        &format!(
            r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT" >> '{log}'
if grep -q 'bad' a/compile.txt 2>/dev/null; then
  exit 101
fi
if grep -q 'bad' a/test.txt 2>/dev/null; then
  cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="suite::my_test" file="a/test.txt"><failure message="boom"/></testcase>
</testsuite>
EOF
  exit 1
fi
cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="suite::my_test" file="a/test.txt"/>
</testsuite>
EOF
exit 0
"#,
            log = full_log.display(),
        ),
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.fastCmd",
            &format!("{} --message-format=json", fast_script.display()),
        ],
    );
    lab.git(
        &repo,
        &["config", "aigit-test.cmd", full_script.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.report", "report.xml"]);

    let wa = lab.connect("author-a");
    lab.write(&wa, "a/compile.txt", "ok\n");
    let c0 = lab.land_file(&wa, "a/test.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let full_c0: Vec<String> = fs::read_to_string(&full_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(full_c0, vec![c0.clone()]);

    // Land c1 breaking BOTH compile and test. Run BOTH `_fast` and `test run`.
    lab.write(&wa, "a/compile.txt", "bad\n");
    let c1 = lab.land_file(&wa, "a/test.txt", "bad\n");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    let r1 = lab.test_run(false);
    assert_eq!(r1["passed"], false, "{r1}");
    assert_eq!(r1["units"][0]["culprit"], c1, "{r1}");

    // Full suite ran 0 times on c1 (still only c0).
    let full_c1: Vec<String> = fs::read_to_string(&full_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        full_c1,
        vec![c0],
        "full suite must run 0 times while compile fails: {full_c1:?}"
    );

    // Exactly ONE todo exists under the unified key `aigit-test:@all:<c1>` (no fast prefix!).
    let st1 = lab.test_status();
    let notifs1 = st1["notifications"].as_array().unwrap();
    assert_eq!(notifs1.len(), 1, "must have single unified todo: {st1}");
    assert_eq!(notifs1[0]["key"], format!("aigit-test:@all:{c1}"));
    let log1 = lab.agent_log();
    assert!(
        !log1.contains("aigit-test-fast:"),
        "old aigit-test-fast prefix must be gone:\n{log1}"
    );
    assert!(log1.contains("E0308"), "compile error expected:\n{log1}");

    // Fix compile in c2 while leaving the test broken from c1.
    fs::write(lab.root.join("agent.log"), "").unwrap();
    let _c2 = lab.land_file(&wa, "a/compile.txt", "ok\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["passed"], false, "{r2}");

    // Full suite ran on c2, attributed test failure back to c1, and updated the todo!
    let st2 = lab.test_status();
    let items2 = st2["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items2.len(), 1, "{st2}");
    assert_eq!(items2[0]["kind"], "test");
    assert_eq!(items2[0]["name"], "pkg::all::suite::my_test");
    assert_eq!(items2[0]["culprit"], c1);
    let notifs2 = st2["notifications"].as_array().unwrap();
    assert_eq!(notifs2.len(), 1, "{st2}");
    assert_eq!(notifs2[0]["key"], format!("aigit-test:@all:{c1}"));
    let log2 = lab.agent_log();
    assert!(
        log2.contains("pkg::all::suite::my_test") && !log2.contains("E0308"),
        "todo must switch from compile error to test failure:\n{log2}"
    );
}

/// Scenario 10: A single landing breaks 12 tests -> round 1 investigates 10
/// and marks 2 as `pending`, round 2 investigates the remaining 2.
#[test]
fn twelve_failures_in_one_landing_caps_at_ten_then_finishes_two() {
    let lab = Lab::new("twelve-items-cap");
    lab.install_mock_agent();

    let script = lab.root.join("twelve.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
set -eu
fail=0
{
  echo '<testsuite tests="12">'
  for i in 01 02 03 04 05 06 07 08 09 10 11 12; do
    if grep -q bad a/file.txt 2>/dev/null; then
      echo "  <testcase classname=\"pkg::all\" name=\"case_${i}\"><failure message=\"fail ${i}\"/></testcase>"
      fail=1
    else
      echo "  <testcase classname=\"pkg::all\" name=\"case_${i}\"/>"
    fi
  done
  echo '</testsuite>'
} > report.xml
exit "$fail"
"#,
    );

    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.cmd", script.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.report", "report.xml"]);

    let wa = lab.connect("author-a");
    let _c0 = lab.land_file(&wa, "a/file.txt", "clean\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    let c1 = lab.land_file(&wa, "a/file.txt", "bad\n");

    // Round 1: investigates 10 items, leaves 2 `pending`.
    check_batched_lookups(&lab, 1);
    let st1 = lab.test_status();
    let items1 = st1["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items1.len(), 12, "{st1}");
    let blamed1 = items1
        .iter()
        .filter(|i| i["state"] == "failing" && i["culprit"] == c1)
        .count();
    let pending1 = items1
        .iter()
        .filter(|i| i["state"] == "pending" && i["culprit"].is_null())
        .count();
    assert_eq!(blamed1, 10, "round 1 must attribute 10 items: {st1}");
    assert_eq!(pending1, 2, "round 1 must leave 2 items pending: {st1}");

    // Round 2 (same commit!): picks up the 2 pending items and finishes them!
    assert_eq!(lab.test_run(false)["passed"], false);
    let st2 = lab.test_status();
    let items2 = st2["failures"][0]["items"].as_array().unwrap();
    assert_eq!(items2.len(), 12, "{st2}");
    let blamed2 = items2
        .iter()
        .filter(|i| i["state"] == "failing" && i["culprit"] == c1)
        .count();
    let pending2 = items2.iter().filter(|i| i["state"] == "pending").count();
    assert_eq!(blamed2, 12, "round 2 must attribute all 12 items: {st2}");
    assert_eq!(pending2, 0, "no pending items should remain: {st2}");
}

/// Scenario 11: Multi-machine receiver imports a shared conclusion containing
/// per-item failures from two culprits, delivers separate todos to each local
/// author via the unified reconciler, and clears one when a new conclusion
/// marks that item fixed.
#[test]
fn multi_machine_receiver_reconciles_per_item_todos_and_clears() {
    let runner_id = "0123456789abcdef0123456789abcdef";
    let lab = Lab::new("multi-per-item");
    lab.install_mock_agent();

    let script = lab.root.join("suite.sh");
    lab.write_exec(
        &script,
        r#"#!/bin/sh
set -eu
fail=0
{
  echo '<testsuite tests="2">'
  if grep -q bad a/file.txt 2>/dev/null; then
    echo '  <testcase classname="pkg::all" name="mod_a::t1" file="a/file.txt"><failure message="a"/></testcase>'
    fail=1
  else
    echo '  <testcase classname="pkg::all" name="mod_a::t1" file="a/file.txt"/>'
  fi
  if grep -q bad b/file.txt 2>/dev/null; then
    echo '  <testcase classname="pkg::all" name="mod_b::t2" file="b/file.txt"><failure message="b"/></testcase>'
    fail=1
  else
    echo '  <testcase classname="pkg::all" name="mod_b::t2" file="b/file.txt"/>'
  fi
  echo '</testsuite>'
} > report.xml
exit "$fail"
"#,
    );

    // Two separate repos: `ci` runs tests (`runner = self`) and publishes real
    // v2 fact blobs; `rx` stays a receiver the entire time with local worktrees
    // `wa` and `wb`, receiving blobs for c2 (A+B fail) and c3 (A fixed, B fails).
    let ci = Lab::new("multi-ci");
    let rx_repo = lab.repo();
    let ci_repo = ci.repo();
    for (l, r, runner) in [(&ci, &ci_repo, "self"), (&lab, &rx_repo, runner_id)] {
        l.git(r, &["config", "aigit-test.cmd", script.to_str().unwrap()]);
        l.git(r, &["config", "aigit-test.report", "report.xml"]);
        l.git(r, &["config", "aigit-test.runner", runner]);
        l.git(r, &["config", "aigit-test.environment", "linux-ci"]);
    }
    let sync_main_to_ci = |commit: &str| {
        ci.git(
            &ci_repo,
            &[
                "fetch",
                "-f",
                rx_repo.to_str().unwrap(),
                &format!("{commit}:refs/aigit/main"),
            ],
        );
    };
    let fetch_fact_to_rx = || -> String {
        let oid = ci.git(&ci_repo, &["rev-parse", "refs/aigit/facts/test"]);
        lab.git(
            &rx_repo,
            &[
                "fetch",
                "-f",
                ci_repo.to_str().unwrap(),
                "refs/aigit/facts/test:refs/remotes/ci/fact",
            ],
        );
        oid
    };

    let wa = lab.connect("author-a");
    let wb = lab.connect("author-b");
    let c0 = lab.land_file(&wa, "a/file.txt", "clean\n");
    sync_main_to_ci(&c0);
    assert_eq!(ci.test_run(false)["passed"], true);

    let c1 = lab.land_file(&wa, "a/file.txt", "bad\n");
    sync_main_to_ci(&c1);
    assert_eq!(ci.test_run(false)["passed"], false);

    let c2 = lab.land_file(&wb, "b/file.txt", "bad\n");
    sync_main_to_ci(&c2);
    assert_eq!(ci.test_run(false)["passed"], false);
    let blob_both = fetch_fact_to_rx();

    // Verify published Problem includes both `items`!
    let fact_json: Value =
        serde_json::from_str(&lab.git(&rx_repo, &["cat-file", "blob", &blob_both])).unwrap();
    let pub_items = fact_json["problems"][0]["items"].as_array().unwrap();
    assert_eq!(pub_items.len(), 2, "{fact_json}");

    // Receiver imports blob_both on c2 -> delivers separate todos to wa and wb.
    let req1 = json!({
        "protocol": 1,
        "op": "receive",
        "main": c2,
        "sources": { runner_id: blob_both }
    });
    let rx1 = lab.aigit_raw(
        &rx_repo,
        &["test", "multi-facts", "--json"],
        &[],
        Some(&req1.to_string()),
    );
    assert_eq!(rx1.code, 0, "{} {}", rx1.out, rx1.err);
    assert_eq!(rx1.json["result"], "settled", "{}", rx1.out);

    let st1 = lab.test_status();
    let rx_items1 = st1["failures"][0]["items"].as_array().unwrap();
    assert_eq!(rx_items1.len(), 2, "{st1}");
    let notifs1 = st1["notifications"].as_array().unwrap();
    assert_eq!(notifs1.len(), 2, "receiver must notify both authors: {st1}");
    assert!(notifs1.iter().any(|n| n["culprit_commit"] == c1));
    assert!(notifs1.iter().any(|n| n["culprit_commit"] == c2));

    // A fixes test_a in c3 while B's test_b stays broken; ci publishes updated fact.
    fs::write(lab.root.join("agent.log"), "").unwrap();
    let c3 = lab.land_file(&wa, "a/file.txt", "fixed\n");
    sync_main_to_ci(&c3);
    assert_eq!(ci.test_run(false)["passed"], false);
    let blob_only_b = fetch_fact_to_rx();

    let req2 = json!({
        "protocol": 1,
        "op": "receive",
        "main": c3,
        "sources": { runner_id: blob_only_b }
    });
    let rx2 = lab.aigit_raw(
        &rx_repo,
        &["test", "multi-facts", "--json"],
        &[],
        Some(&req2.to_string()),
    );
    assert_eq!(rx2.code, 0, "{} {}", rx2.out, rx2.err);
    assert_eq!(rx2.json["result"], "settled", "{}", rx2.out);

    let st2 = lab.test_status();
    let rx_items2 = st2["failures"][0]["items"].as_array().unwrap();
    assert_eq!(rx_items2.len(), 1, "{st2}");
    assert_eq!(rx_items2[0]["culprit"], c2);
    let notifs2 = st2["notifications"].as_array().unwrap();
    assert_eq!(notifs2.len(), 1, "only B's todo should remain: {st2}");
    assert_eq!(notifs2[0]["culprit_commit"], c2);
    assert_eq!(notifs2[0]["main"], c3);
    let log2 = lab.agent_log();
    assert!(
        log2.contains("--clear") && log2.contains(&format!("aigit-test:@all:{c1}")),
        "receiver must clear A's todo:\n{log2}"
    );
}
