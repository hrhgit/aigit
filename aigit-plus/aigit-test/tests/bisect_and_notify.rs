//! End-to-end tests for bisect, flaky detection, `aigit agent say` & `recall`,
//! 3-subsequent-failure alerting, missing agent / gone dir fallback, and external commits.

use crate::common::Lab;
use std::fs;
use std::path::Path;

fn norm(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn norm_str(s: &str) -> String {
    s.replace('\\', "/")
}

#[test]
fn bisect_finds_middle_culprit_and_only_runs_broken_block() {
    let lab = Lab::new("bisect-middle");
    let log = lab.root.join("bisect.log");
    let log_s = log.display().to_string();

    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!(
                "echo \"a:$AIGIT_TEST_COMMIT\" >> '{log_s}'; if grep -q bad a/file.txt; then echo 'block a failed' >&2; exit 1; fi"
            ),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            &format!("echo \"b:$AIGIT_TEST_COMMIT\" >> '{log_s}'"),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    // Baseline passes.
    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&log, "").unwrap();

    // Land 4 commits WITHOUT running tests in between:
    // c1 (good), c2 (good), c3 (BAD in a/), c4 (good extra change in a/ keeping bad).
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    let w4 = lab.connect("w4");

    let _c1 = lab.land_file(&w1, "b/file.txt", "b1\n");
    let _c2 = lab.land_file(&w2, "a/helper.txt", "ok-2\n");
    let c3 = lab.land_keep_change(&w3, "a/file.txt", "bad-3\n");
    let _c4 = lab.land_file(&w4, "a/extra.txt", "extra-4\n");

    lab.install_mock_agent();

    // Run tests on c4 -> block a fails, bisects [c0..c4], finds middle culprit c3!
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");

    let st = lab.test_status();
    assert_eq!(st["failures"].as_array().unwrap().len(), 1, "{st}");
    let f = &st["failures"][0];
    assert_eq!(f["block"], "a");
    assert_eq!(f["state"], "failing");
    assert_eq!(f["culprit"]["commit"], c3, "bisect must pinpoint c3: {st}");
    assert_eq!(
        norm_str(f["culprit"]["dir"].as_str().unwrap_or("")),
        norm(&w3),
        "{st}"
    );

    // Verify bisect NEVER ran block `b` more than once (just the main run on c4).
    let ran_lines = fs::read_to_string(&log).unwrap();
    let b_runs = ran_lines.lines().filter(|l| l.starts_with("b:")).count();
    assert_eq!(
        b_runs, 1,
        "bisect must only run broken block a:\n{ran_lines}"
    );

    // Verify `aigit -C <dir> agent say` was called in w3's dir, with the failing block and culprit,
    // `--need act`, `--when`, changed paths in the condition, and failure output.
    let agent_log = norm_str(&lab.agent_log());
    assert!(
        agent_log.contains(&format!("cwd={}", norm(&w3))),
        "{agent_log}"
    );
    assert!(
        agent_log.contains(&format!(
            "args=say --from fix --key aigit-test:block:a:{c3} --to mock/session --text"
        )),
        "{agent_log}"
    );
    assert!(
        agent_log.contains("\"path\":[\"a/file.txt\"]"),
        "{agent_log}"
    );
    assert!(agent_log.contains("--need act"), "{agent_log}");
    assert!(agent_log.contains("--when"), "{agent_log}");
    assert!(agent_log.contains("block a failed"), "{agent_log}");
}

#[test]
fn bisect_reuses_content_cache_across_unrelated_commits() {
    let lab = Lab::new("bisect-cache");
    let log = lab.root.join("exec.log");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!(
                "echo \"$AIGIT_TEST_COMMIT\" >> '{}'; if grep -q bad a/file.txt; then exit 1; fi",
                norm(&log)
            ),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.cmd", "exit 0"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    // Baseline caches a/file.txt == "ok\n" as PASS.
    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&log, "").unwrap();

    // 7 commits: 3 unrelated b/ changes, then c4 breaks a/, then 3 unrelated b/ changes.
    let wb = lab.connect("wb");
    for i in 1..=3 {
        lab.land_file(&wb, "b/file.txt", &format!("b-{i}\n"));
    }
    let wa = lab.connect("wa");
    let culprit = lab.land_keep_change(&wa, "a/file.txt", "bad\n");
    for i in 4..=6 {
        lab.land_file(&wb, "b/file.txt", &format!("b-{i}\n"));
    }

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    let st = lab.test_status();
    assert_eq!(st["failures"][0]["culprit"]["commit"], culprit, "{st}");

    // Main run on tip (1 execution, caches bad) + 0 bisect probe executions (all cache hits!)
    // + 4 fresh boundary confirmation runs (2 good + 2 bad) = 5 total executions!
    let exec_lines: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        exec_lines.len(),
        5,
        "expected 1 main + 0 cached probes + 4 confirmations, got: {exec_lines:?}"
    );
}

#[test]
fn bisect_includes_external_git_commits_on_first_parent_line() {
    let lab = Lab::new("bisect-external");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo 'external broke it'; exit 1; fi",
        ],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let c1 = lab.land_file(&w1, "b/file.txt", "ok-1\n");
    lab.settle();
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", "refs/heads/main"]), c1);

    // Make a plain git commit directly on `main` branch (no Aigit-Change trailer).
    lab.write(&lab.repo(), "a/file.txt", "bad-ext\n");
    lab.git(&lab.repo(), &["add", "a/file.txt"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "plain git commit"]);
    let ext_commit = lab.git(&lab.repo(), &["rev-parse", "refs/heads/main"]);

    // Land another aigit change on top so aigit aligns main and adds a landing after ext_commit.
    let w2 = lab.connect("w2");
    let _c3 = lab.land_file(&w2, "b/file.txt", "ok-3\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    let st = lab.test_status();
    assert_eq!(st["failures"][0]["culprit"]["commit"], ext_commit, "{st}");
    assert_eq!(st["failures"][0]["culprit"]["external"], true, "{st}");
    assert_eq!(st["held"][0]["reason"], "external_commit", "{st}");
    assert_eq!(
        st["held"][0]["key"],
        format!("aigit-test:@all:{ext_commit}"),
        "{st}"
    );
    assert_eq!(st["notifications"], serde_json::json!([]));
    assert_eq!(st["held"][0]["todo"], true, "{st}");
    assert_eq!(
        st["held"][0]["paths"],
        serde_json::json!(["a/file.txt"]),
        "{st}"
    );
    assert!(st["held"][0]["since"].as_i64().unwrap_or(0) > 0, "{st}");
}

#[test]
fn flaky_test_detected_on_confirmation_and_blames_nobody() {
    let lab = Lab::new("flaky");
    let marker = lab.root.join("flaky-seen");
    // Script passes on c0; on c1 (when a/file.txt contains "trigger") it fails the FIRST time
    // and passes on subsequent confirmation runs -> inconsistent => flaky!
    let script = format!(
        "if grep -q trigger a/file.txt && [ ! -f '{m}' ]; then touch '{m}'; echo 'transient failure' >&2; exit 1; fi",
        m = marker.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    lab.install_mock_agent();

    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w1");
    lab.land_keep_change(&w, "a/file.txt", "trigger\n");

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["state"], "flaky", "{st}");
    assert!(st["failures"][0]["culprit"].is_null(), "{st}");
    assert!(st["alarms"].as_array().unwrap().is_empty(), "{st}");
    assert!(lab.agent_log().is_empty(), "flaky must not tell agent");

    let text = lab.test_cmd(&["status"]);
    assert!(text.out.contains("时好时坏"), "{}", text.out);

    // Next landing passes -> flaky state clears cleanly.
    lab.land_file(&w, "a/file.txt", "stable\n");
    let fixed = lab.test_run(false);
    assert_eq!(fixed["passed"], true, "{fixed}");
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());
}

#[test]
fn alarm_after_configured_subsequent_failures_and_clear_on_fix() {
    let lab = Lab::new("alarm-and-clear");
    lab.install_mock_agent();
    lab.git(&lab.repo(), &["config", "aigit-test.alarmAfter", "2"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            "if grep -q bad a/file.txt; then echo 'still bad' >&2; exit 1; fi",
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.cmd", "exit 0"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    assert_eq!(lab.test_run(false)["passed"], true);

    // Break block `a` from w1 (keep change visible so tell goes to w1).
    let w1 = lab.connect("w1");
    let culprit = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let st0 = lab.test_status();
    assert!(
        st0["alarms"].as_array().unwrap().is_empty(),
        "no alarm on first failure: {st0}"
    );
    assert_eq!(st0["failures"][0]["culprit"]["commit"], culprit);
    assert!(lab.agent_log().contains("--need act"));
    assert!(lab.agent_log().contains("--when"));

    // 2 subsequent main tests (matching aigit-test.alarmAfter=2) where block `a` stays broken.
    let w2 = lab.connect("w2");
    lab.land_file(&w2, "b/file.txt", "b1\n");
    lab.test_run(false);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    lab.land_file(&w1, "a/file.txt", "still bad\n");
    lab.test_run(false);
    let alarmed = lab.test_status();
    assert_eq!(alarmed["alarms"].as_array().unwrap().len(), 1, "{alarmed}");
    assert_eq!(alarmed["alarms"][0]["kind"], "failing");
    assert_eq!(
        norm_str(alarmed["alarms"][0]["dir"].as_str().unwrap()),
        norm(&w1)
    );
    assert_eq!(
        alarmed["notifications"][0]["dir"],
        alarmed["alarms"][0]["dir"]
    );
    assert_eq!(alarmed["notifications"][0]["main"], alarmed["last_tested"]);
    assert_eq!(alarmed["notifications"][0]["culprit_commit"], culprit);
    assert_eq!(alarmed["alarms"][0]["block"], "a");
    assert_eq!(alarmed["alarms"][0]["subsequent_failures"], 2);
    assert!(
        alarmed["alarms"][0]["text"]
            .as_str()
            .unwrap()
            .contains("仍未修好"),
        "{alarmed}"
    );
    let first_since = alarmed["alarms"][0]["since"].as_i64().unwrap();
    assert!(first_since > 0, "{alarmed}");
    assert!(lab.test_cmd(&["status"]).out.contains("警报"));

    // One more failure keeps the original `since` timestamp.
    lab.land_file(&w2, "b/file.txt", "b2\n");
    lab.test_run(false);
    let alarmed2 = lab.test_status();
    assert_eq!(alarmed2["alarms"][0]["subsequent_failures"], 3);
    assert_eq!(alarmed2["alarms"][0]["since"], first_since);

    // Fix block `a` -> failure, alarm, and tell all cleared!
    let fixed_commit = lab.land_file(&w1, "a/file.txt", "good now\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    let cleared = lab.test_status();
    assert!(
        cleared["failures"].as_array().unwrap().is_empty(),
        "{cleared}"
    );
    assert!(
        cleared["alarms"].as_array().unwrap().is_empty(),
        "{cleared}"
    );
    assert!(cleared["held"].as_array().unwrap().is_empty(), "{cleared}");
    assert_eq!(cleared["last_passed"], fixed_commit);
    assert_eq!(cleared["notifications"], serde_json::json!([]));

    let log = norm_str(&lab.agent_log());
    assert!(
        log.contains(&format!(
            "cwd={} args=recall --from fix --key aigit-test:block:a:{culprit}",
            norm(&w1)
        )),
        "expected recall via -C in agent log:\n{log}"
    );
}

#[test]
fn missing_agent_and_gone_dir_keep_message_in_status() {
    let lab = Lab::new("missing-agent");
    // Note: do NOT install mock `aigit-agent`.
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo 'bad content' >&2; exit 1; fi",
        ],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let c1 = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "no_agent", "{st}");
    assert_eq!(st["held"][0]["commit"], c1, "{st}");
    assert_eq!(
        st["held"][0]["key"],
        format!("aigit-test:@all:{c1}"),
        "{st}"
    );
    assert_eq!(st["notifications"], serde_json::json!([]));
    assert_eq!(st["held"][0]["todo"], true, "{st}");
    assert_eq!(
        st["held"][0]["paths"],
        serde_json::json!(["a/file.txt"]),
        "{st}"
    );
    assert!(st["held"][0]["since"].as_i64().unwrap_or(0) > 0, "{st}");
    assert!(
        st["held"][0]["text"]
            .as_str()
            .unwrap()
            .contains("bad content"),
        "{st}"
    );
    assert!(
        lab.test_cmd(&["status"])
            .out
            .contains("还没交到 agent 手里的话")
    );

    // Fix it -> kept message disappears from status.
    lab.land_file(&w1, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["held"].as_array().unwrap().is_empty());

    // Now test removed workdir even when `aigit-agent` IS installed.
    lab.install_mock_agent();
    let w2 = lab.connect("w2");
    let c2 = lab.land_file(&w2, "a/file.txt", "bad again\n");
    lab.settle();
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );

    assert_eq!(lab.test_run(false)["passed"], false);
    let st2 = lab.test_status();
    assert_eq!(st2["held"].as_array().unwrap().len(), 1, "{st2}");
    assert_eq!(st2["held"][0]["reason"], "dir_gone", "{st2}");
    assert_eq!(st2["held"][0]["commit"], c2, "{st2}");
    assert!(lab.agent_log().is_empty());
}
