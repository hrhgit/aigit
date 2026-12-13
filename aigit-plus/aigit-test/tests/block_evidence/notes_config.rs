//! Black-box verification of Git notes consistency on the same commit when
//! test blocks are renamed, only configuration changes, or partial failures
//! are re-executed (including timeout recovery and whole-suite recheck).

use super::notes_recovery::{
    assert_note_matches_fresh, failing_block_names, main_note_tests, remove_block, set_block,
    tests_paragraphs,
};
use super::{config, counted, failure, land_files, note, runs, unit};
use crate::common::Lab;
use aigit_plugin_kit::notes::{TestsOutcome, latest_by_source, parse_tests_note};
use std::fs;

#[test]
fn block_rename_on_same_commit_keeps_notes_consistent_across_partial_failure_and_swap() {
    let lab = Lab::new("same-commit-rename");
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    set_block(&lab, "a", &counted(&lab, "a", check_a), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", check_b), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let a_runs = runs(&lab, "a");

    // 1) Rename passing `b` -> passing `b2` while `a` is failing: note must stay `a` fail.
    remove_block(&lab, "b");
    set_block(&lab, "b2", &counted(&lab, "b2", check_b), Some("b/**"));
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(
        runs(&lab, "a"),
        a_runs,
        "unchanged failing a must not rerun"
    );
    assert_eq!(runs(&lab, "b2"), 1);
    assert_eq!(
        failure(&lab.test_status(), "a").unwrap()["subsequent_failures"],
        0
    );
    assert_eq!(tests_paragraphs(&note(&lab, &c1)).len(), 1);
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[&c1], &["a"]);

    // 2) Rename passing `b2` -> failing `b3`: note appends BOTH `a` (culprit c1) and `b3`.
    remove_block(&lab, "b2");
    set_block(
        &lab,
        "b3",
        &counted(&lab, "b3", "echo b3fail >&2; exit 1"),
        Some("b/**"),
    );
    assert_eq!(lab.test_run(false)["passed"], false);
    let latest_both = latest_by_source(&note(&lab, &c1), "tests")
        .unwrap()
        .to_string();
    assert!(
        latest_both.contains("- a：失败") && latest_both.contains("- b3：失败"),
        "{latest_both}"
    );
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[&c1], &["a", "b3"]);

    // 3) Rename failing `a` -> passing `a2`: `a` and culprit `c1` drop from latest note.
    remove_block(&lab, "a");
    set_block(&lab, "a2", &counted(&lab, "a2", "true"), Some("a/**"));
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(
        latest_by_source(&note(&lab, &c1), "tests"),
        Some("tests: fail\n- b3：失败")
    );
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[], &["b3"]);

    // 4) Swap definitions of `a2` (now failing) and `b3` (now passing) on the same commit.
    set_block(
        &lab,
        "a2",
        &counted(&lab, "a2", "echo a2fail >&2; exit 1"),
        Some("a/**"),
    );
    set_block(&lab, "b3", &counted(&lab, "b3", "true"), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(
        latest_by_source(&note(&lab, &c1), "tests"),
        Some("tests: fail\n- a2：失败")
    );
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[], &["a2"]);

    // 5) Rename failing `a2` -> passing `a3`: commit turns green and `last_passed` advances.
    remove_block(&lab, "a2");
    set_block(&lab, "a3", &counted(&lab, "a3", "true"), Some("a/**"));
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(lab.test_status()["last_passed"], c1.as_str());
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Pass, &[], &[]);
}

#[test]
fn config_only_changes_on_same_commit_reconcile_partial_fix_paths_and_report() {
    let lab = Lab::new("same-commit-config-only");
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    set_block(&lab, "a", &counted(&lab, "a", check_a), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", check_b), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    // 1) Both `a` and `b` fail on c1 -> fix ONLY `a.cmd` on same commit -> note drops `a`.
    let w = lab.connect("w");
    let c1 = land_files(
        &lab,
        &w,
        &[("a/file.txt", "bad\n"), ("b/file.txt", "bad\n")],
    );
    assert_eq!(lab.test_run(false)["passed"], false);
    let b_runs = runs(&lab, "b");

    set_block(&lab, "a", &counted(&lab, "a", "true"), Some("a/**"));
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(
        runs(&lab, "b"),
        b_runs,
        "unchanged failing b must not rerun"
    );
    let latest_b = latest_by_source(&note(&lab, &c1), "tests")
        .unwrap()
        .to_string();
    assert!(
        !latest_b.contains("- a：") && latest_b.contains("- b：失败"),
        "{latest_b}"
    );
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[&c1], &["b"]);

    // 2) Hidden dependency: `a` checks `b/file.txt` while `paths = a/**`.
    //    Break `b/file.txt` on c2 (`a` skipped -> `tests: pass`), then ONLY widen `a.paths`
    //    on same c2 -> `_worker` reruns `a` and flips the note to `tests: fail`.
    set_block(&lab, "a", &counted(&lab, "a", check_b), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", "true"), Some("b/**"));
    let _c_ok = land_files(&lab, &w, &[("a/file.txt", "ok\n"), ("b/file.txt", "ok\n")]);
    assert_eq!(lab.test_run(false)["passed"], true);
    let c2 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(
        lab.test_run(false)["passed"],
        true,
        "a skipped by narrow paths"
    );
    assert_eq!(
        parse_tests_note(&note(&lab, &c2)).unwrap().outcome,
        TestsOutcome::Pass
    );

    config(&lab, "aigit-test.block.a.paths", "b/**");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_note_matches_fresh(&lab, &c2, TestsOutcome::Fail, &[], &["a"]);

    // 3) Same hidden dependency caught by ONLY adding `aigit-test.global` on the same commit.
    config(&lab, "aigit-test.block.a.paths", "a/**");
    let _c_ok2 = land_files(&lab, &w, &[("a/file.txt", "ok2\n"), ("b/file.txt", "ok\n")]);
    assert_eq!(lab.test_run(false)["passed"], true);
    let c3 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        parse_tests_note(&note(&lab, &c3)).unwrap().outcome,
        TestsOutcome::Pass
    );

    config(&lab, "aigit-test.global", "b/file.txt");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_note_matches_fresh(&lab, &c3, TestsOutcome::Fail, &[], &["a"]);

    // 4) Adding JUnit `report` on same commit turns an exit-0 pass into a JUnit failure.
    let junit_cmd = "mkdir -p reports; \
        printf '<testsuite><testcase name=\"t1\"><failure>bad</failure></testcase></testsuite>' \
        > reports/r.xml; exit 0";
    set_block(&lab, "a", &counted(&lab, "a", "true"), Some("a/**"));
    set_block(&lab, "r", &counted(&lab, "r", junit_cmd), Some("other.txt"));
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        parse_tests_note(&note(&lab, &c3)).unwrap().outcome,
        TestsOutcome::Pass
    );

    config(&lab, "aigit-test.block.r.report", "reports/r.xml");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_note_matches_fresh(&lab, &c3, TestsOutcome::Fail, &[], &["r"]);
}

#[test]
fn config_only_suite_removal_and_mode_switch_update_notes_on_same_commit() {
    let lab = Lab::new("same-commit-suite-mode");
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    config(
        &lab,
        "aigit-test.cmd",
        &counted(&lab, "all", "if grep -q bad other.txt; then exit 1; fi"),
    );
    set_block(&lab, "a", &counted(&lab, "a", check_a), Some("a/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    // 1) Suite `@all` fails on c1 -> ONLY remove `aigit-test.cmd` on same c1 -> note turns pass.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "other.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(
        latest_by_source(&note(&lab, &c1), "tests")
            .unwrap()
            .contains("- all：失败")
    );

    lab.git(&lab.repo(), &["config", "--unset", "aigit-test.cmd"]);
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(lab.test_status()["last_passed"], c1.as_str());
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Pass, &[], &[]);

    // 2) `mode=all` passes on c2 while `a/file.txt` breaks block `a` ->
    //    ONLY unset `aigit-test.mode` (back to `part`) on same c2 -> note flips to `a` fail.
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    config(&lab, "aigit-test.mode", "all");
    let c2 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        parse_tests_note(&note(&lab, &c2)).unwrap().outcome,
        TestsOutcome::Pass
    );

    lab.git(&lab.repo(), &["config", "--unset", "aigit-test.mode"]);
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_note_matches_fresh(&lab, &c2, TestsOutcome::Fail, &[&c2], &["a"]);
}

#[test]
fn partial_failure_reruns_timeout_recovery_and_suite_recheck_match_clean_fresh() {
    let lab = Lab::new("partial-rerun-and-recheck");
    let hang_b = lab.root.join("hang-b");
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = format!(
        "if [ -f '{}' ]; then sleep 30; fi; \
         if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi",
        hang_b.display()
    );
    set_block(&lab, "a", &counted(&lab, "a", check_a), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", &check_b), Some("b/**"));
    config(&lab, "aigit-test.timeout", "2");
    assert_eq!(lab.test_run(false)["passed"], true);

    // 1) Block-only partial failure on c1 (`b` fails, `a` passes):
    //    plain `run`, `--all` (no suite cmd), and `--fresh` keep count 0 and never duplicate notes.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    for args in [
        &["run", "--json"][..],
        &["run", "--all", "--json"][..],
        &["run", "--fresh", "--json"][..],
    ] {
        let r = lab.test_run_args(args);
        assert_eq!(r["passed"], false, "{args:?}: {r}");
        assert_eq!(
            failure(&lab.test_status(), "b").unwrap()["subsequent_failures"],
            0
        );
        assert_eq!(tests_paragraphs(&note(&lab, &c1)).len(), 1, "{args:?}");
    }
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[&c1], &["b"]);

    // 2) c2 breaks `a` while `b`'s recheck times out: note records confirmed `a` only;
    //    once hang clears, rerunning c2 verifies `b` and updates note to list both `a` and `b`.
    fs::write(&hang_b, "").unwrap();
    let c2 = land_files(
        &lab,
        &w,
        &[("a/file.txt", "bad\n"), ("b/file.txt", "bad-v2\n")],
    );
    let r_mix = lab.test_cmd(&["run", "--json"]);
    assert_eq!(
        r_mix.code, 1,
        "real failure alongside timeout exits 1: {} {}",
        r_mix.out, r_mix.err
    );
    assert_eq!(unit(&r_mix.json, "b")["unverified"], true, "{}", r_mix.out);
    let p_mid = parse_tests_note(&note(&lab, &c2)).unwrap();
    assert_eq!(p_mid.outcome, TestsOutcome::Fail);
    assert_eq!(p_mid.culprits, vec![c2.clone()]);
    assert!(
        !note(&lab, &c2).contains("- b："),
        "unverified b must not be written:\n{}",
        note(&lab, &c2)
    );

    fs::remove_file(&hang_b).unwrap();
    let r_settled = lab.test_run(false);
    assert_eq!(r_settled["passed"], false, "{r_settled}");
    assert_note_matches_fresh(&lab, &c2, TestsOutcome::Fail, &[&c2, &c1], &["a", "b"]);

    // 3) Suite `@all` fails on c3, then partial landing c4 fixes `@all` while breaking `b`:
    //    suite recheck passes once and c4 note lists ONLY `b` (no stale `@all`).
    let _c_green = land_files(&lab, &w, &[("a/file.txt", "ok\n"), ("b/file.txt", "ok\n")]);
    assert_eq!(lab.test_run(false)["passed"], true);
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", check_a));
    set_block(&lab, "a", &counted(&lab, "a", "true"), Some("a/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    let c3 = land_files(&lab, &w, &[("a/file.txt", "bad\n"), ("other.txt", "v2\n")]);
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(note(&lab, &c3).contains("- all：失败"));

    let all_before = runs(&lab, "all");
    let c4 = land_files(&lab, &w, &[("a/file.txt", "ok\n"), ("b/file.txt", "bad\n")]);
    let r_c4 = lab.test_run(false);
    assert_eq!(r_c4["passed"], false, "{r_c4}");
    assert_eq!(runs(&lab, "all"), all_before + 1, "suite rechecked once");
    assert_eq!(unit(&r_c4, "all")["state"], "pass", "{r_c4}");
    assert_eq!(failing_block_names(&lab.test_status()), vec!["b"]);
    assert_eq!(main_note_tests(&lab)["outcome"], "fail");
    assert!(!note(&lab, &c4).contains("- all："), "{}", note(&lab, &c4));
    assert_note_matches_fresh(&lab, &c4, TestsOutcome::Fail, &[&c4], &["b"]);
}
