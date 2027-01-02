//! End-to-end tests for configuration, install/uninstall, full suite pass/fail,
//! git notes (`main_note`), `part` mode selection, and content-addressed reuse.

use crate::common;
use crate::common::Lab;
use std::fs;

#[test]
fn unconfigured_reports_no_command_and_does_not_run() {
    let lab = Lab::new("unconfigured");
    let st = lab.test_status();
    assert_eq!(st["configured"], false, "{st}");
    assert_eq!(st["notice"], "没有配测试命令", "{st}");
    assert_eq!(st["untested"]["count"], 0, "{st}");

    let txt = lab.test_cmd(&["status"]);
    assert_eq!(txt.code, 0);
    assert!(txt.out.contains("没有配测试命令"), "{}", txt.out);

    let ran = lab.test_run(false);
    assert_eq!(ran["skipped"], true, "{ran}");
    assert_eq!(ran["notice"], "没有配测试命令", "{ran}");

    let w = lab.connect("w1");
    let aigit_st = lab.aigit_ok(&w, &["status"]);
    assert!(aigit_st["main_note"].is_null(), "{aigit_st}");
}

#[test]
fn install_uninstall_mode_off_and_jobs_env() {
    let lab = Lab::new("install-mode-jobs");
    let r = lab.test_cmd(&["install", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["installed"], true, "{}", r.out);
    assert_eq!(r.json["changed"], true, "{}", r.out);
    assert!(r.json.get("already").is_none(), "{}", r.out);
    let st = lab.test_status();
    assert_eq!(st["installed"], true);
    assert!(st["alarms"].is_array(), "{st}");
    assert!(st["held"].is_array(), "{st}");

    // Removing only `aigit.status` leaves partial registration; status must report it clearly.
    lab.aigit_ok(&lab.repo(), &["plugin", "remove", "test", "--status"]);
    let partial = lab.test_status();
    assert_eq!(partial["installed"], false, "{partial}");
    assert_eq!(partial["registration"]["any"], true, "{partial}");
    assert_eq!(
        partial["registration"]["missing"],
        serde_json::json!(["aigit.status"]),
        "{partial}"
    );
    let partial_txt = lab.test_cmd(&["status"]).out;
    assert!(
        partial_txt.contains("登记不全")
            && partial_txt.contains("aigit.status")
            && partial_txt.contains("aigit test install"),
        "{partial_txt}"
    );
    let reinstall = lab.test_cmd(&["install", "--json"]);
    assert_eq!(reinstall.code, 0);
    assert_eq!(reinstall.json["installed"], true, "{}", reinstall.out);

    // Idempotent second install does not duplicate `aigit.onEvent` and reports changed=false.
    let r2 = lab.test_cmd(&["install", "--json"]);
    assert_eq!(r2.code, 0);
    assert_eq!(r2.json["installed"], true, "{}", r2.out);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    let entries = lab.git(&lab.repo(), &["config", "--get-all", "aigit.onEvent"]);
    assert_eq!(entries.lines().filter(|l| *l == "test").count(), 1);
    let kinds = lab.git(&lab.repo(), &["config", "--get-all", "aigit.test.events"]);
    assert_eq!(
        kinds.lines().collect::<Vec<_>>(),
        ["landed", "main_advanced", "reverted"]
    );

    let jobs_out = lab.root.join("jobs.txt");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            &format!(
                "echo \"$AIGIT_TEST_JOBS $WHERE\" > '{}'",
                jobs_out.display()
            ),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.jobs", "3"]);
    lab.git(&lab.repo(), &["config", "aigit-test.env", "WHERE=here=1"]);
    lab.git(&lab.repo(), &["config", "aigit-test.mode", "off"]);

    // With mode=off, plain `run` skips.
    let skipped = lab.test_run(false);
    assert_eq!(skipped["skipped"], true, "{skipped}");
    assert!(!jobs_out.exists());

    // `--all` ignores mode=off and runs full suite with AIGIT_TEST_JOBS=3.
    let forced = lab.test_run(true);
    assert_eq!(forced["skipped"], false, "{forced}");
    assert_eq!(forced["passed"], true, "{forced}");
    assert_eq!(fs::read_to_string(&jobs_out).unwrap().trim(), "3 here=1");

    // Uninstall removes `test` from `aigit.onEvent` and reports changed.
    let u1 = lab.test_cmd(&["uninstall", "--json"]);
    assert_eq!(u1.code, 0);
    assert_eq!(u1.json["installed"], false, "{}", u1.out);
    assert_eq!(u1.json["changed"], true, "{}", u1.out);
    let u2 = lab.test_cmd(&["uninstall", "--json"]);
    assert_eq!(u2.code, 0);
    assert_eq!(u2.json["installed"], false, "{}", u2.out);
    assert_eq!(u2.json["changed"], false, "{}", u2.out);
    assert_eq!(lab.test_status()["installed"], false);
    let (_, after) = lab.git_code(&lab.repo(), &["config", "--get-all", "aigit.onEvent"]);
    assert!(!after.lines().any(|l| l == "test"), "{after}");
}

#[test]
fn full_suite_pass_fail_notes_and_main_note() {
    let lab = Lab::new("full-notes");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo 'BOOM: a/file.txt is bad' >&2; exit 1; fi",
        ],
    );
    let w = lab.connect("w1");

    // Initial run passes and writes `tests: pass` note visible via `aigit status`.
    let c0 = lab.main();
    let r0 = lab.test_run(false);
    assert_eq!(r0["passed"], true, "{r0}");
    let st0 = lab.aigit_ok(&w, &["status"]);
    assert_eq!(st0["main_note"]["commit"], c0, "{st0}");
    assert_eq!(st0["main_note"]["behind"], 0, "{st0}");
    assert!(
        st0["main_note"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("tests: pass"),
        "{st0}"
    );

    // Land a breaking change -> fails, writes `tests: fail` note, records culprit.
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    let r1 = lab.test_run(false);
    assert_eq!(r1["passed"], false, "{r1}");
    let st1 = lab.aigit_ok(&w, &["status"]);
    assert_eq!(st1["main_note"]["commit"], c1, "{st1}");
    let note_text = st1["main_note"]["text"].as_str().unwrap_or("");
    assert!(note_text.contains("tests: fail"), "{note_text}");
    assert!(note_text.contains(&c1[..8]), "{note_text}");

    let tst = lab.test_status();
    assert_eq!(tst["last_tested"], c1);
    assert_eq!(tst["last_passed"], c0);
    assert_eq!(tst["failures"][0]["culprit"]["commit"], c1);

    // Subsequent unrelated landing while already failing is NOT blamed.
    let w2 = lab.connect("w2");
    let c2 = lab.land_file(&w2, "b/file.txt", "still ok\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["passed"], false, "{r2}");
    let tst2 = lab.test_status();
    assert_eq!(tst2["last_tested"], c2);
    assert_eq!(
        tst2["failures"][0]["culprit"]["commit"], c1,
        "must keep original culprit c1, not blame c2"
    );
    assert_eq!(tst2["failures"][0]["subsequent_failures"], 1);
}

#[test]
fn part_mode_runs_only_affected_blocks_and_full_on_global_or_unmatched() {
    let lab = Lab::new("part-mode");
    let log = lab.root.join("runs.log");
    let log_s = log.display().to_string();

    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            &format!("echo all >> '{log_s}'"),
        ],
    );
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!("echo block-a >> '{log_s}'"),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            &format!("echo block-b >> '{log_s}'"),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);
    lab.git(&lab.repo(), &["config", "aigit-test.global", "global.cfg"]);

    // Baseline run: the full suite as always, and in `part` mode each named
    // block once too, since a block's result rests on its own run.
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "all\nblock-a\nblock-b\n");
    fs::write(&log, "all\n").unwrap();

    let w = lab.connect("w1");

    // Touch only a/ -> only block `a` runs.
    lab.land_file(&w, "a/file.txt", "ok v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "all\nblock-a\n");

    // Touch only b/ -> only block `b` runs.
    lab.land_file(&w, "b/file.txt", "ok v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "all\nblock-a\nblock-b\n");

    // Touch global file -> full suite (`all`) runs.
    lab.land_file(&w, "global.cfg", "v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "all\nblock-a\nblock-b\nall\n"
    );

    // Touch unmatched file (`other.txt`) -> full suite (`all`) runs.
    lab.land_file(&w, "other.txt", "v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "all\nblock-a\nblock-b\nall\nall\n"
    );
}

#[test]
fn content_reuse_skips_rerun_and_preserves_build_cache_dir() {
    let lab = Lab::new("content-reuse");
    let log = lab.root.join("exec.log");
    let cache_dir = lab.root.join("persistent-work");
    let log_s = log.display().to_string();

    lab.git(
        &lab.repo(),
        &["config", "aigit-test.dir", cache_dir.to_str().unwrap()],
    );
    // Block-only config: verifies per-block content reuse AND persistent build cache file.
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!(
                "echo run-a >> '{log_s}'; mkdir -p .build-cache; echo hit >> .build-cache/count"
            ),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            &format!("echo run-b >> '{log_s}'"),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    let w = lab.connect("w1");

    // Run 1 (initial): executes a and b.
    lab.test_run(false);
    assert_eq!(fs::read_to_string(&log).unwrap(), "run-a\nrun-b\n");

    // Change a/ -> runs a (new content hash).
    lab.land_file(&w, "a/file.txt", "v2\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["units"][0]["cached"], false, "{r2}");
    assert_eq!(fs::read_to_string(&log).unwrap(), "run-a\nrun-b\nrun-a\n");

    // Revert a/ back to "ok\n" (same tree OIDs as Run 1) -> cache HIT, command NOT re-executed!
    lab.land_file(&w, "a/file.txt", "ok\n");
    let r3 = lab.test_run(false);
    assert_eq!(r3["units"][0]["cached"], true, "{r3}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "run-a\nrun-b\nrun-a\n",
        "block a must reuse cached result without executing"
    );

    // Persistent build cache directory survived checkouts.
    let cache_hits = fs::read_to_string(cache_dir.join(".build-cache/count")).unwrap();
    assert_eq!(cache_hits.lines().count(), 2);

    // Also verify whole-tree reuse for `aigit-test.cmd`.
    let full_log = lab.root.join("full.log");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            &format!("echo full >> '{}'", full_log.display()),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.mode", "all"]);

    lab.test_run(false); // runs once on current tree
    assert_eq!(fs::read_to_string(&full_log).unwrap(), "full\n");
    lab.land_file(&w, "other.txt", "changed\n");
    lab.test_run(false); // runs once on changed tree
    assert_eq!(fs::read_to_string(&full_log).unwrap(), "full\nfull\n");
    lab.land_file(&w, "other.txt", "v1\n");
    let reused = lab.test_run(false); // tree identical to earlier full run -> cache hit!
    assert_eq!(reused["units"][0]["cached"], true, "{reused}");
    assert_eq!(fs::read_to_string(&full_log).unwrap(), "full\nfull\n");
}

#[test]
fn status_without_data_dir_is_readonly() {
    let repo = common::TestRepo::new("aigit-test-it", "status-ro", common::test_bin());
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    let r = repo.exec(
        common::test_bin(),
        &repo.repo,
        &["status", "--json"],
        &[],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["installed"], false, "{}", r.out);
    assert!(
        !repo.data_dir().exists(),
        "readonly status must not create .git/aigit/"
    );
}

#[test]
fn help_matches_install_config() {
    let lab = Lab::new("help-reg");
    // 按配置键比较安装前后，先卸下夹具中同样登记到 aigit.status 的 fix。
    lab.aigit_ok(&lab.repo(), &["fix", "uninstall"]);
    let added = aigit_test_kit::assert_help_matches_install_config(
        &lab,
        common::test_bin(),
        Some("test"),
        &["aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/test.md",
        &["aigit test install", "aigit test uninstall"],
        &added,
        &["aigit."],
    );
}
