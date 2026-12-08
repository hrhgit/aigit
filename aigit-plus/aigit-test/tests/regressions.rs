//! Regression tests for pure-upside fixes in `aigit-test`:
//! - `tests_gone` fallback paths, `held` persistence, and structured `no_agent` vs `tell_failed`
//! - `@all` pass preserving named block `cases_commit` for `tests_gone` bisect
//! - consistent relative `aigit-test.dir` across worktree, `_worker`, and bare repo
//! - pruning deleted config-block zombie rows
//! - clearing `--checking` when `run_units` errors
//! - preserving JUnit `failed_files` on resend via `dir_failures`
//! - never caching transient `report_error` for 30 days
//! - accurate `untested` count during bisect

mod common;

use aigit_test::config::Config;
use aigit_test::git::Repo;
use common::{AIGIT_TEST, Lab};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(AIGIT_TEST).parent().expect("bin dir");
        let exe = dir.join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .args(["build", "-q", "-p", "aigit-agent"])
                .status()
                .expect("spawn cargo build -p aigit-agent");
            assert!(status.success(), "cargo build -p aigit-agent failed");
        }
        exe
    })
}

fn install_real_agent(lab: &Lab) {
    let dst = lab
        .root
        .join("bin")
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(agent_bin(), &dst).is_err() {
        fs::copy(agent_bin(), &dst).unwrap();
    }
}

fn install_failing_mock_agent(lab: &Lab, stdout: &str, stderr: &str) {
    let path = lab.root.join("bin").join("aigit-agent");
    let script =
        format!("#!/bin/sh\nprintf '%s\\n' '{stdout}'\nprintf '%s\\n' '{stderr}' >&2\nexit 1\n");
    fs::write(&path, script).unwrap();
    let _ = Command::new("chmod").args(["+x"]).arg(&path).status();
}

const COPY_REPORT_CMD: &str = "mkdir -p reports; \
    if [ -s a/report.xml ]; then cp a/report.xml reports/junit.xml; fi; \
    code=0; if [ -f a/exit.txt ]; then code=$(cat a/exit.txt); fi; exit $code";

#[test]
fn tell_error_distinguishes_installed_agent_failure_from_missing_agent() {
    let lab = Lab::new("tell-structured-err");
    // Installed `aigit-agent` fails with a JSON error mentioning `usage`, `aigit-agent`,
    // and Chinese text — must classify as `tell_failed`, NEVER `no_agent`!
    install_failing_mock_agent(
        &lab,
        r#"{"ok":false,"error":"usage","message":"aigit-agent 不认识的命令"}"#,
        "usage: aigit-agent",
    );
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo fail >&2; exit 1; fi",
        ],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "tell_failed", "{st}");
}

#[test]
fn tests_gone_stores_undelivered_notes_in_held_and_avoids_empty_path_tell() {
    // 1) When `aigit-agent` is absent, undelivered `tests_gone` notes are persisted in `held`
    //    (todo=false, key=aigit-test-gone:<block>) and cleared once restored.
    let lab = Lab::new("gone-held-no-agent");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", COPY_REPORT_CMD],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.report", "reports/*.xml"],
    );

    let w1 = lab.connect("w1");
    let two = r#"<testsuite><testcase name="t1"/><testcase name="t2"/></testsuite>"#;
    let one = r#"<testsuite><testcase name="t1"/></testsuite>"#;
    lab.land_file(&w1, "a/report.xml", two);
    assert_eq!(lab.test_run(false)["passed"], true);

    let c_gone = lab.land_keep_change(&w1, "a/report.xml", one);
    assert_eq!(lab.test_run(false)["passed"], true);

    let st = lab.test_status();
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], "aigit-test-gone:a");
    assert_eq!(held[0]["todo"], false);
    assert_eq!(held[0]["reason"], "no_agent");
    assert_eq!(held[0]["commit"], c_gone);
    assert!(held[0]["text"].as_str().unwrap().contains("t2"));

    // Restoring the test clears both the alarm and the held note.
    lab.land_file(&w1, "a/report.xml", two);
    assert_eq!(lab.test_run(false)["passed"], true);
    let cleared = lab.test_status();
    assert!(
        cleared["alarms"].as_array().unwrap().is_empty(),
        "{cleared}"
    );
    assert!(cleared["held"].as_array().unwrap().is_empty(), "{cleared}");

    // 2) Empty commit + JUnit without `file` attr + block `paths = a/**`:
    //    falls back to concrete dir path `a` so real `aigit-agent` accepts it (no `no_paths` error).
    let lab2 = Lab::new("gone-fallback-path");
    install_real_agent(&lab2);
    let report_src = lab2.root.join("ext-report.xml");
    fs::write(&report_src, two).unwrap();
    let ext_cmd = format!(
        "mkdir -p reports; cp '{}' reports/junit.xml",
        report_src.display()
    );
    lab2.git(
        &lab2.repo(),
        &["config", "aigit-test.block.a.cmd", &ext_cmd],
    );
    lab2.git(
        &lab2.repo(),
        &["config", "aigit-test.block.a.paths", "a/**"],
    );
    lab2.git(
        &lab2.repo(),
        &["config", "aigit-test.block.a.report", "reports/*.xml"],
    );
    assert_eq!(lab2.test_run(false)["passed"], true);

    // Register a change in w2 so `aigit show <ch>` resolves to w2, then advance main
    // with an empty commit carrying `Aigit-Change: <ch>` (0 changed paths).
    let w2 = lab2.connect("w2");
    lab2.write(&w2, "a/scratch.txt", "wip\n");
    let pub_out = lab2.aigit_ok(&w2, &["publish"]);
    let ch = pub_out["status"]["change"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no change id in {pub_out}"))
        .to_string();
    let main = lab2.main();
    let tree = lab2.git(&lab2.repo(), &["rev-parse", &format!("{main}^{{tree}}")]);
    let commit = lab2.git(
        &lab2.repo(),
        &[
            "commit-tree",
            &tree,
            "-p",
            &main,
            "-m",
            &format!("empty\n\nAigit-Change: {ch}\n"),
        ],
    );
    lab2.git(&lab2.repo(), &["update-ref", "refs/aigit/main", &commit]);

    fs::write(&report_src, one).unwrap();
    assert_eq!(
        lab2.test_run_args(&["run", "--fresh", "--json"])["passed"],
        true
    );
    let st2 = lab2.test_status();
    assert!(
        st2["held"].as_array().unwrap().is_empty(),
        "fallback path should deliver cleanly: {st2}"
    );

    let agent_st = lab2.aigit_raw(&lab2.repo(), &["agent", "status", "--json"], &[], None);
    let w2_top = lab2.git(&w2, &["rev-parse", "--show-toplevel"]);
    let words: Vec<&Value> = agent_st.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["dir"] == w2_top.as_str())
        .flat_map(|d| d["held"].as_array().unwrap().iter())
        .collect();
    assert_eq!(words.len(), 1, "{:?}", agent_st.json);
    assert_eq!(
        words[0]["paths"],
        serde_json::json!(["a"]),
        "{:?}",
        words[0]
    );

    // 3) `@all` (no `unit.paths`) + empty commit + JUnit without `file`:
    //    refuses empty-path tell upfront and holds with reason `no_paths`.
    let lab3 = Lab::new("gone-no-paths");
    lab3.install_mock_agent();
    let report3 = lab3.root.join("ext-report.xml");
    fs::write(&report3, two).unwrap();
    let cmd3 = format!(
        "mkdir -p reports; cp '{}' reports/junit.xml",
        report3.display()
    );
    lab3.git(&lab3.repo(), &["config", "aigit-test.cmd", &cmd3]);
    lab3.git(
        &lab3.repo(),
        &["config", "aigit-test.report", "reports/*.xml"],
    );
    assert_eq!(lab3.test_run(false)["passed"], true);

    let w3 = lab3.connect("w3");
    lab3.write(&w3, "a/scratch.txt", "wip\n");
    let pub3 = lab3.aigit_ok(&w3, &["publish"]);
    let ch3 = pub3["status"]["change"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no change id in {pub3}"))
        .to_string();
    let m3 = lab3.main();
    let t3 = lab3.git(&lab3.repo(), &["rev-parse", &format!("{m3}^{{tree}}")]);
    let ec3 = lab3.git(
        &lab3.repo(),
        &[
            "commit-tree",
            &t3,
            "-p",
            &m3,
            "-m",
            &format!("empty\n\nAigit-Change: {ch3}\n"),
        ],
    );
    lab3.git(&lab3.repo(), &["update-ref", "refs/aigit/main", &ec3]);
    fs::write(&report3, one).unwrap();
    assert_eq!(
        lab3.test_run_args(&["run", "--fresh", "--json"])["passed"],
        true
    );
    assert!(lab3.agent_log().trim().is_empty(), "{}", lab3.agent_log());
    let st3 = lab3.test_status();
    assert_eq!(st3["held"].as_array().unwrap().len(), 1, "{st3}");
    assert_eq!(st3["held"][0]["reason"], "no_paths", "{st3}");
    assert_eq!(st3["held"][0]["todo"], false, "{st3}");
    assert_eq!(st3["held"][0]["key"], "aigit-test-gone:all", "{st3}");
}

#[test]
fn all_pass_does_not_corrupt_named_block_tests_gone_culprit() {
    let lab = Lab::new("all-pass-cases-commit");
    lab.install_mock_agent();
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "exit 0"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", COPY_REPORT_CMD],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.report", "reports/*.xml"],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.global", "global.cfg"]);

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let two = r#"<testsuite><testcase name="t1"/><testcase name="t2"/></testsuite>"#;
    let one = r#"<testsuite><testcase name="t1"/></testsuite>"#;

    // Seed baseline for block `a` with [t1, t2].
    lab.land_file(&w1, "a/report.xml", two);
    assert_eq!(lab.test_run(false)["passed"], true); // runs `@all` (first run)
    lab.land_file(&w1, "a/file.txt", "seed-block-a\n");
    assert_eq!(lab.test_run(false)["passed"], true); // runs `block:a`, stores [t1, t2]

    // c1 (w1): touches `global.cfg` AND deletes `t2` in `a/report.xml`.
    // Because `global.cfg` changed, `@all` runs and passes without running `block:a`.
    lab.write(&w1, "global.cfg", "v2\n");
    let c1 = lab.land_keep_change(&w1, "a/report.xml", one);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    // c2 (w2, innocent!): touches `a/unrelated.txt` -> `block:a` runs and sees `t2` missing.
    // Must bisect back across `c1` and blame `c1` (w1), NOT innocent `c2` (w2)!
    let _c2 = lab.land_keep_change(&w2, "a/unrelated.txt", "innocent\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    let st = lab.test_status();
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "tests_gone");
    assert_eq!(
        alarms[0]["culprit_commit"], c1,
        "must blame c1 where t2 was deleted, not innocent c2: {st}"
    );
    let log = lab.agent_log().replace('\\', "/");
    let w1_s = w1.to_string_lossy().replace('\\', "/");
    let w2_s = w2.to_string_lossy().replace('\\', "/");
    assert!(log.contains(&format!("cwd={w1_s}")), "{log}");
    assert!(!log.contains(&format!("cwd={w2_s}")), "{log}");
}

#[test]
fn relative_dir_resolves_consistently_across_worktree_worker_and_bare_repo() {
    let lab = Lab::new("rel-dir");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.dir", ".shared-test-work"],
    );
    let w1 = lab.connect("w1");

    let r_main = Repo::discover(&lab.repo()).unwrap();
    let r_wt = Repo::discover(&w1).unwrap();
    let r_common = Repo::discover(&r_main.common_dir).unwrap();

    let c_main = Config::load(&r_main).unwrap();
    let c_wt = Config::load(&r_wt).unwrap();
    let c_common = Config::load(&r_common).unwrap();
    assert_eq!(c_main.dir, c_wt.dir);
    assert_eq!(c_main.dir, c_common.dir);
    assert!(
        !c_wt.dir.starts_with(&w1),
        "linked worktree must not resolve relative dir inside itself: {}",
        c_wt.dir.display()
    );

    // Bare repo: relative `aigit-test.dir` must stay inside bare repo, not escape to parent!
    let bare = lab.root.join("bare.git");
    lab.git(&lab.root, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    lab.git(&bare, &["config", "aigit-test.dir", "work-cache"]);
    let r_bare = Repo::discover(&bare).unwrap();
    let c_bare = Config::load(&r_bare).unwrap();
    assert_eq!(c_bare.dir, r_bare.common_dir.join("work-cache"));
    assert!(c_bare.dir.starts_with(&r_bare.common_dir));
}

#[test]
fn removed_config_block_does_not_leave_zombie_failure() {
    let lab = Lab::new("zombie-block");
    lab.install_mock_agent();
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", "exit 0"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.old.cmd",
            "if grep -q bad b/file.txt; then exit 1; fi",
        ],
    );
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.old.paths", "b/**"],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    lab.land_keep_change(&w1, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(lab.test_status()["failures"].as_array().unwrap().len(), 1);

    // Remove `block.old` from git config.
    lab.git(
        &lab.repo(),
        &["config", "--remove-section", "aigit-test.block.old"],
    );

    // Even before next run, read-only `status` immediately hides the deleted block.
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());

    // Next run passes (exit 0), prunes the zombie row, writes pass note, and clears agent tell!
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert!(lab.agent_log().contains("--clear"), "{}", lab.agent_log());
}

#[test]
fn checking_is_cleared_when_run_units_errors() {
    let lab = Lab::new("clear-checking-on-err");
    install_real_agent(&lab);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo broke >&2; exit 1; fi",
        ],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let m1 = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    // Point `aigit-test.dir` at a regular file so `checkout_into` inside `run_units` fails
    // AFTER `mark_checking` has been sent for new main `m2`.
    let blocker = lab.root.join("not-a-dir");
    fs::write(&blocker, "block").unwrap();
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.dir", blocker.to_str().unwrap()],
    );
    lab.land_file(&w1, "b/file.txt", "v2\n");

    let run = lab.test_cmd(&["run", "--json"]);
    assert_eq!(run.code, 2, "run error exits 2: {} {}", run.out, run.err);

    // `checking` must have been cleared immediately rather than stuck for 30 minutes!
    let agent_st = lab.aigit_raw(&lab.repo(), &["agent", "status", "--json"], &[], None);
    let w1_top = lab.git(&w1, &["rev-parse", "--show-toplevel"]);
    let word = agent_st.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["dir"] == w1_top.as_str())
        .flat_map(|d| d["held"].as_array().unwrap().iter())
        .find(|w| w["key"] == "aigit-test")
        .expect("aigit-test todo still present");
    assert!(
        word["checking"].is_null(),
        "checking must be cleared after run_units error: {word}"
    );
    assert_eq!(
        word["main"],
        m1.as_str(),
        "must stay anchored on m1: {word}"
    );
}

#[test]
fn resend_preserves_junit_failed_files() {
    let lab = Lab::new("preserve-failed-files");
    lab.install_mock_agent();
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", COPY_REPORT_CMD],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.report", "reports/*.xml"],
    );
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi",
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    let w1 = lab.connect("w1");
    let ok_xml = r#"<testsuite><testcase classname="m" name="t1" file="a/spec.rs"/></testsuite>"#;
    let fail_xml = r#"<testsuite><testcase classname="m" name="t1" file="a/spec.rs"><failure>boom</failure></testcase></testsuite>"#;
    lab.land_file(&w1, "a/report.xml", ok_xml);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Break both block `a` (JUnit file `a/spec.rs`) and block `b` from `w1`.
    lab.write(&w1, "a/report.xml", fail_xml);
    lab.land_keep_change(&w1, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    // Clear agent log, then fix ONLY block `b` -> `clear_or_update_tell` resends block `a`
    // via `dir_failures`, which MUST still attach JUnit `a/spec.rs`!
    fs::write(lab.root.join("agent.log"), "").unwrap();
    lab.land_file(&w1, "b/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let log = lab.agent_log();
    assert!(log.contains("--todo"), "expected resend tell: {log}");
    assert!(
        log.contains("stdin=") && log.contains("a/spec.rs"),
        "resend must preserve JUnit failed_files on stdin: {log}"
    );
}

#[test]
fn transient_report_error_is_not_cached() {
    let lab = Lab::new("no-cache-report-err");
    let flag = lab.root.join("break-xml");
    fs::write(&flag, "1").unwrap();
    let cmd = format!(
        "mkdir -p reports; if [ -f '{}' ]; then echo '<broken' > reports/junit.xml; \
         else echo '<testsuite><testcase name=\"t1\"/></testsuite>' > reports/junit.xml; fi",
        flag.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &cmd]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.report", "reports/*.xml"],
    );

    // Run 1: transient malformed XML -> `report_error` recorded, must NOT enter cache.
    let r1 = lab.test_run(false);
    assert!(r1["units"][0]["report_error"].is_string(), "{r1}");
    assert_eq!(r1["units"][0]["cached"], false, "{r1}");

    // Fix the transient report issue and run on the exact same tree (`--all`, NOT `--fresh`).
    fs::remove_file(&flag).unwrap();
    let r2 = lab.test_run(true);
    assert_eq!(
        r2["units"][0]["cached"], false,
        "report_error must not be cached: {r2}"
    );
    assert!(r2["units"][0]["report_error"].is_null(), "{r2}");
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());
}

#[test]
fn untested_count_uses_target_commit_during_bisect() {
    let lab = Lab::new("untested-bisect");
    let gate = lab.root.join("gate");
    let in_bisect = lab.root.join("in-bisect");
    let pause_sha_file = lab.root.join("pause-sha");
    let script = format!(
        "if [ -f '{p}' ] && [ \"$AIGIT_TEST_COMMIT\" = \"$(cat '{p}')\" ]; then \
           touch '{b}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi; \
         if grep -q bad a/file.txt; then exit 1; fi",
        p = pause_sha_file.display(),
        b = in_bisect.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let _c1 = lab.land_file(&w1, "a/file.txt", "ok-1\n");
    let c2 = lab.land_file(&w1, "a/file.txt", "bad-2\n");
    let _c3 = lab.land_file(&w1, "a/file.txt", "bad-3\n");
    let c4 = lab.land_file(&w1, "a/file.txt", "bad-4\n");
    fs::write(&pause_sha_file, &c2).unwrap();

    let w2 = lab.connect("w2");
    std::thread::scope(|s| {
        let fg = s.spawn(|| lab.test_run(false));
        lab.wait_until("bisect probe on c2", || in_bisect.exists());

        let st = lab.test_status();
        assert_eq!(st["running"]["phase"], "bisecting", "{st}");
        assert_eq!(st["running"]["commit"], c2, "{st}");
        assert_eq!(st["running"]["target_commit"], c4, "{st}");
        assert_eq!(
            st["untested"]["count"], 0,
            "bisecting c2 for target c4 must not count c3/c4 as untested: {st}"
        );

        let c5 = lab.land_file(&w2, "b/file.txt", "after-c4\n");
        let st2 = lab.test_status();
        assert_eq!(st2["untested"]["count"], 1, "{st2}");
        assert_eq!(st2["untested"]["commits"], serde_json::json!([c5]), "{st2}");

        fs::write(&gate, "go").unwrap();
        let report = fg.join().expect("fg test_run");
        assert_eq!(report["passed"], false, "{report}");
    });
}
