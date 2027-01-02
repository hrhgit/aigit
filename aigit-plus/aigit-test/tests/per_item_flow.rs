//! Integration tests for fast-compile-first, trunk advances during fast check,
//! multi-culprit reconciliation, tell retry, item cap, and multi-machine facts.

use crate::common::Lab;
use std::collections::BTreeMap;
use std::fs;

/// Scenario 7: Trunk advances three times while fast compile is running and
/// bisecting. The culprit is preserved (never dropped), the notification is
/// delivered on the latest main, and bisect runs only once.
#[test]
fn fast_compile_survives_three_trunk_advances_and_bisects_once() {
    let lab = Lab::new("fast-three-advances");
    lab.install_mock_agent();

    let runs_log = lab.root.join("fast_runs.log");
    let gates_dir = lab.root.join("gates");
    fs::create_dir_all(&gates_dir).unwrap();

    let script = lab.root.join("mock_fast_advance.sh");
    lab.write_exec(
        &script,
        &format!(
            r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT" >> '{log}'
if [ -f '{gates}/wait_'"$AIGIT_TEST_COMMIT" ]; then
  touch '{gates}/started_'"$AIGIT_TEST_COMMIT"
  n=0
  while [ ! -f '{gates}/go_'"$AIGIT_TEST_COMMIT" ] && [ $n -lt 600 ]; do
    sleep 0.02
    n=$((n + 1))
  done
fi
if grep -q broken a/file.txt 2>/dev/null; then
  echo '{{"reason":"compiler-message","target":{{"name":"app","kind":["bin"]}},"message":{{"level":"error","message":"mismatched types","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"a/file.txt","line_start":1,"column_start":1}}]}}}}'
  echo '{{"reason":"build-finished","success":false}}'
  exit 101
fi
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":false}}}}'
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":true}}}}'
echo '{{"reason":"build-finished","success":true}}'
exit 0
"#,
            log = runs_log.display(),
            gates = gates_dir.display(),
        ),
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

    // Baseline c0 passes.
    let c0 = lab.land_file(&wa, "a/file.txt", "clean-0\n");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    assert_eq!(lab.test_status()["fast"]["main"], c0);

    // Land a batch: c1 (clean), c2 (A breaks compile), c3 (B edits unrelated file).
    let c1 = lab.land_file(&wb, "b/file.txt", "clean-1\n");
    let c2 = lab.land_file(&wa, "a/file.txt", "broken\n");
    let c3 = lab.land_file(&wb, "b/file.txt", "clean-3\n");

    // Pause fast compile when it reaches c3 so trunk can advance 3 times (c4, c5, c6).
    fs::write(gates_dir.join(format!("wait_{c3}")), "1").unwrap();

    let (c4, c5, c6) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| lab.test_cmd(&["_fast"]));

        // Advance #1: while c3 is compiling, land c4 and arm gate for c4.
        lab.wait_until("fast starts compiling c3", || {
            gates_dir.join(format!("started_{c3}")).exists()
        });
        let c4 = lab.land_file(&wb, "b/file.txt", "advance-4\n");
        fs::write(gates_dir.join(format!("wait_{c4}")), "1").unwrap();
        fs::write(gates_dir.join(format!("go_{c3}")), "1").unwrap();

        // Advance #2: while c4 is compiling, land c5 and arm gate for c5.
        lab.wait_until("fast starts compiling c4", || {
            gates_dir.join(format!("started_{c4}")).exists()
        });
        let c5 = lab.land_file(&wb, "b/file.txt", "advance-5\n");
        fs::write(gates_dir.join(format!("wait_{c5}")), "1").unwrap();
        fs::write(gates_dir.join(format!("go_{c4}")), "1").unwrap();

        // Advance #3: while c5 is compiling, land c6 and release c5.
        lab.wait_until("fast starts compiling c5", || {
            gates_dir.join(format!("started_{c5}")).exists()
        });
        let c6 = lab.land_file(&wb, "b/file.txt", "advance-6\n");
        fs::write(gates_dir.join(format!("go_{c5}")), "1").unwrap();

        let out = worker.join().unwrap();
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        (c4, c5, c6)
    });

    let st = lab.test_status();
    assert_eq!(st["fast"]["main"], c6, "must settle on latest main: {st}");
    assert_eq!(
        st["fast"]["checks"][0]["culprit"], c2,
        "culprit must not be dropped across trunk advances: {st}"
    );
    let log = lab.agent_log();
    assert!(
        log.contains(wa.to_str().unwrap())
            && log.contains(&c2)
            && st["notifications"][0]["main"] == c6,
        "author A must be notified and confirmed on latest main {c6}: {st}\n{log}"
    );

    // Count executions per commit: every commit compiles at most once, proving
    // bisect ran only once and subsequent trunk advances reused the culprit.
    let runs: Vec<String> = fs::read_to_string(&runs_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for commit in &runs {
        *counts.entry(commit.clone()).or_default() += 1;
    }
    for (commit, count) in &counts {
        assert_eq!(
            *count, 1,
            "commit {commit} compiled {count} times (expected 1); full sequence={runs:?}"
        );
    }
    assert_eq!(
        counts.get(&c1).copied().unwrap_or(0),
        1,
        "c1 probed once in single bisect: {counts:?}"
    );
    assert_eq!(
        counts.get(&c2).copied().unwrap_or(0),
        1,
        "c2 probed once in single bisect: {counts:?}"
    );
    assert_eq!(
        runs.len(),
        7,
        "expected 7 total compiles (c0 + c3 + c4 + c1 + c2 + c5 + c6), got {runs:?}"
    );
    let _ = (c4, c5);
}

/// Scenario 9 (fast-compile-first part): When `fastCmd` fails to compile, the
/// full suite command executes 0 times (both on main and during bisect). Once
/// compilation is fixed while a test still fails, the full suite runs and
/// attributes the test failure.
#[test]
fn fast_compile_failure_skips_full_suite_until_compile_passes() {
    let lab = Lab::new("fast-before-full");
    lab.install_mock_agent();

    let fast_log = lab.root.join("fast_runs.log");
    let full_log = lab.root.join("full_runs.log");
    let fast_script = lab.root.join("fast_cmd.sh");
    let full_script = lab.root.join("full_cmd.sh");

    lab.write_exec(
        &fast_script,
        &format!(
            r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT" >> '{log}'
if grep -q 'compile=bad' a/file.txt 2>/dev/null; then
  echo '{{"reason":"compiler-message","target":{{"name":"app","kind":["bin"]}},"message":{{"level":"error","message":"expected `;`","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"a/file.txt","line_start":1,"column_start":1}}]}}}}'
  echo '{{"reason":"build-finished","success":false}}'
  exit 101
fi
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":false}}}}'
echo '{{"reason":"compiler-artifact","target":{{"name":"app","kind":["bin"]}},"profile":{{"test":true}}}}'
echo '{{"reason":"build-finished","success":true}}'
exit 0
"#,
            log = fast_log.display()
        ),
    );
    lab.write_exec(
        &full_script,
        &format!(
            r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT" >> '{log}'
if grep -q 'test=bad' a/file.txt 2>/dev/null; then
  cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="suite::check"><failure message="assert failed"/></testcase>
</testsuite>
EOF
  exit 1
fi
cat > report.xml <<'EOF'
<testsuite tests="1">
  <testcase classname="pkg::all" name="suite::check"/>
</testsuite>
EOF
exit 0
"#,
            log = full_log.display()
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
    let c0 = lab.land_file(&wa, "a/file.txt", "compile=ok\ntest=ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let full_after_c0: Vec<String> = fs::read_to_string(&full_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(full_after_c0, vec![c0.clone()]);

    // Land a compile error (+ broken test). Running `test run` must NOT run `full_cmd` at all!
    let c1 = lab.land_file(&wa, "a/file.txt", "compile=bad\ntest=bad\n");
    let r1 = lab.test_run(false);
    assert_eq!(r1["passed"], false, "{r1}");
    assert_eq!(r1["units"][0]["culprit"], c1, "{r1}");
    let full_after_c1: Vec<String> = fs::read_to_string(&full_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        full_after_c1,
        vec![c0.clone()],
        "full suite must execute 0 times when fast compile fails: {full_after_c1:?}"
    );

    // Fix compile while leaving test broken -> now full suite runs and catches the test failure!
    let c2 = lab.land_file(&wa, "a/file.txt", "compile=ok\ntest=bad\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["passed"], false, "{r2}");
    let full_after_c2: Vec<String> = fs::read_to_string(&full_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert!(
        full_after_c2.contains(&c2),
        "full suite must run once compile passes: {full_after_c2:?}"
    );
}
