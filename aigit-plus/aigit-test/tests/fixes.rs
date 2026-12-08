//! End-to-end tests for review and architecture fixes in `aigit-test`:
//! - `mode=all` and rewritten history whole-tree cache scoping (#12)
//! - flaky blocks re-evaluating on later real failures and 1-retry pre-bisect check

mod common;

use common::Lab;
use std::fs;

#[test]
fn mode_all_with_named_blocks_reruns_when_uncovered_file_changes() {
    let lab = Lab::new("mode-all-uncovered");
    let log = lab.root.join("runs.log");
    let cmd_a = format!(
        "echo a >> '{}'; if grep -q bad other.txt; then echo broke >&2; exit 1; fi",
        log.display()
    );
    let cmd_b = format!("echo b >> '{}'", log.display());
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.mode", "all"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", &cmd_b]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);

    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&log, "").unwrap();

    // Changing `other.txt` (outside `a/**`, `b/**`, `global`) in `mode=all`
    // MUST NOT hit stale `part` cache and silently skip block `a`!
    let w = lab.connect("w1");
    let bad = lab.land_file(&w, "other.txt", "bad\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "mode=all must catch failure: {r}");
    let ran = fs::read_to_string(&log).unwrap_or_default();
    assert!(ran.lines().any(|l| l == "a"), "block a must run: {ran}");
    assert!(ran.lines().any(|l| l == "b"), "block b must run: {ran}");
    assert_eq!(lab.test_status()["failures"][0]["culprit"]["commit"], bad);
}

#[test]
fn rewritten_history_in_part_mode_reruns_when_uncovered_file_changes() {
    let lab = Lab::new("rewritten-uncovered");
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            "if grep -q bad other.txt; then exit 1; fi",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Rewrite `refs/aigit/main` to a diverged commit whose only change is uncovered `other.txt`.
    let base = lab.main();
    lab.write(&repo, "other.txt", "bad\n");
    lab.git(&repo, &["add", "other.txt"]);
    let tree = lab.git(&repo, &["write-tree"]);
    let rewritten = lab.git(&repo, &["commit-tree", &tree, "-m", "rewritten root"]);
    assert_ne!(rewritten, base);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &rewritten]);

    let r = lab.test_run(false);
    assert_eq!(
        r["passed"], false,
        "rewritten history must not skip via stale part cache: {r}"
    );
    assert_eq!(r["units"][0]["cached"], false, "{r}");
}

#[test]
fn flaky_block_later_real_failure_bisects_and_blames_culprit() {
    let lab = Lab::new("flaky-then-real");
    lab.install_mock_agent();
    let marker = lab.root.join("flake-once");
    // Fails once transiently when `a/file.txt` has "flake"; fails deterministically on "realbad".
    let script = format!(
        "if grep -q realbad a/file.txt; then echo 'real failure' >&2; exit 1; fi; \
         if grep -q flake a/file.txt && [ ! -f '{m}' ]; then touch '{m}'; echo 'transient' >&2; exit 1; fi",
        m = marker.display()
    );
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // c1 triggers one transient flake -> block enters `flaky`.
    let w1 = lab.connect("w1");
    lab.land_keep_change(&w1, "a/file.txt", "flake\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(lab.test_status()["failures"][0]["state"], "flaky");
    assert!(lab.agent_log().trim().is_empty());

    // c2 introduces a REAL deterministic failure while block is `flaky`:
    // must bisect, promote `flaky -> failing`, pinpoint c2, and tell w2!
    let w2 = lab.connect("w2");
    let c2 = lab.land_keep_change(&w2, "a/file.txt", "realbad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["state"], "failing", "{st}");
    assert_eq!(st["failures"][0]["culprit"]["commit"], c2, "{st}");
    let log = lab.agent_log().replace('\\', "/");
    let w2_s = w2.to_string_lossy().replace('\\', "/");
    assert!(
        log.contains(&format!("cwd={w2_s}")) && log.contains("--todo"),
        "real failure after flaky must notify culprit author: {log}"
    );
}

#[test]
fn transient_flake_after_batch_stops_in_one_retry_without_bisect_probes() {
    let lab = Lab::new("flaky-batch-fast");
    let marker = lab.root.join("flake-once");
    let exec_log = lab.root.join("exec.log");
    // Fails ONLY on the first run of the tip commit (`tip6`), passes on every other run.
    let script = format!(
        "echo \"$AIGIT_TEST_COMMIT\" >> '{log}'; \
         if grep -q tip6 a/file.txt && [ ! -f '{m}' ]; then touch '{m}'; exit 1; fi",
        log = exec_log.display(),
        m = marker.display()
    );
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&exec_log, "").unwrap();

    // Batch 6 commits without running tests in between.
    let w = lab.connect("w1");
    for i in 1..=5 {
        lab.land_file(&w, "a/file.txt", &format!("v{i}\n"));
    }
    let tip = lab.land_file(&w, "a/file.txt", "tip6\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(lab.test_status()["failures"][0]["state"], "flaky");

    // Only 2 executions total: initial run on `tip` + 1 fresh pre-bisect retry on `tip`!
    // Zero wasted bisect probes on c1..c5!
    let runs: Vec<String> = fs::read_to_string(&exec_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        runs,
        vec![tip.clone(), tip],
        "transient flake must stop after 1 retry on tip without bisecting c1..c5"
    );
}
