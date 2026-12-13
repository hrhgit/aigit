//! Regression coverage for `suite_only` (`--all` / `mode=all`) settlement scope
//! and standing-evidence reuse on the same `main` commit:
//! 1. Config changes (rename/redefine) under `mode=part` followed by `run --all`
//!    still leave a `part` round due for `_worker` without looping.
//! 2. `run --all` or switching to `mode=all` on a `part`-settled `main` preserves
//!    carried-over named-block failures and their culprits in `refs/notes/aigit`.
//! 3. Legacy format-2 state without `part_tested`/`unit_defs` settles cleanly.

mod common;

use common::Lab;
use serde_json::Value;
use std::fs;

fn counted(lab: &Lab, tag: &str, check: &str) -> String {
    let log = lab.root.join(format!("runs-{tag}"));
    format!("echo run >> '{}'; {check}", log.display())
}

fn runs(lab: &Lab, tag: &str) -> usize {
    fs::read_to_string(lab.root.join(format!("runs-{tag}")))
        .unwrap_or_default()
        .lines()
        .count()
}

fn config(lab: &Lab, key: &str, val: &str) {
    lab.git(&lab.repo(), &["config", key, val]);
}

fn remove_block(lab: &Lab, name: &str) {
    lab.git(
        &lab.repo(),
        &[
            "config",
            "--remove-section",
            &format!("aigit-test.block.{name}"),
        ],
    );
}

fn note(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", commit])
}

fn has_note(lab: &Lab, commit: &str) -> bool {
    lab.git_code(&lab.repo(), &["notes", "--ref", "aigit", "show", commit])
        .0
        == 0
}

fn latest_main_note(lab: &Lab) -> String {
    let st = lab.aigit_ok(&lab.repo(), &["status", "--no-plugins"]);
    st["main_note"]["latest"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing main_note.latest: {st}"))
        .to_string()
}

fn failure<'a>(st: &'a Value, block: &str) -> Option<&'a Value> {
    st["failures"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["block"] == block)
}

#[test]
fn same_commit_config_change_then_run_all_still_settles_via_worker() {
    let lab = Lab::new("settle-gap1-config");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", check_a));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(latest_main_note(&lab).starts_with("tests: fail\n- a：失败"));

    // Variant 1A: failing block `a` renamed to passing `a2`, then `run --all` -> `_worker`.
    remove_block(&lab, "a");
    config(
        &lab,
        "aigit-test.block.a2.cmd",
        &counted(&lab, "a2", "true"),
    );
    config(&lab, "aigit-test.block.a2.paths", "a/**");
    let r_all = lab.test_run(true);
    assert_eq!(r_all["passed"], false, "{r_all}");
    assert_eq!(r_all["units"].as_array().unwrap().len(), 1, "{r_all}");
    assert_eq!(runs(&lab, "a2"), 0, "--all must not force-run named blocks");
    assert!(latest_main_note(&lab).starts_with("tests: fail\n- a：失败"));

    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(runs(&lab, "a2"), 1);
    let st = lab.test_status();
    assert!(st["failures"].as_array().unwrap().is_empty(), "{st}");
    assert_eq!(st["last_passed"], c1.as_str(), "{st}");
    assert_eq!(latest_main_note(&lab), "tests: pass (a2)");
    // Worker must not loop once settled.
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(runs(&lab, "a2"), 1);

    // Variant 1B: passing block `a2` renamed to failing `a3`, then `run --all` -> `_worker`.
    remove_block(&lab, "a2");
    config(
        &lab,
        "aigit-test.block.a3.cmd",
        &counted(&lab, "a3", "echo a3fail >&2; exit 1"),
    );
    config(&lab, "aigit-test.block.a3.paths", "a/**");
    let r_all2 = lab.test_run(true);
    assert_eq!(r_all2["passed"], false, "{r_all2}");
    assert_eq!(runs(&lab, "a3"), 0);
    assert_eq!(latest_main_note(&lab), "tests: pass (a2)");

    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(runs(&lab, "a3"), 1);
    let st2 = lab.test_status();
    assert!(failure(&st2, "a3").is_some(), "{st2}");
    assert_eq!(latest_main_note(&lab), "tests: fail\n- a3：失败");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(runs(&lab, "a3"), 1);

    // In-place redefinition on the same main, with `on-event` installed: `run --all` wakes worker.
    assert_eq!(lab.test_cmd(&["install", "--json"]).code, 0);
    config(
        &lab,
        "aigit-test.block.a3.cmd",
        &counted(&lab, "a3", "true"),
    );
    let r_all3 = lab.test_run(true);
    assert_eq!(r_all3["passed"], false, "{r_all3}");
    lab.wait_until_ok("background worker settles redefined a3", || {
        let st = lab.test_status();
        if st["running"].is_null() && st["failures"].as_array().unwrap().is_empty() {
            Ok(())
        } else {
            Err(st)
        }
    });
    assert_eq!(runs(&lab, "a3"), 2);
    assert_eq!(latest_main_note(&lab), "tests: pass (a3)");
}

#[test]
fn same_commit_run_all_and_mode_all_preserve_carried_over_failure_notes() {
    let lab = Lab::new("settle-gap2-carry");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", check_a));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", check_b));
    config(&lab, "aigit-test.block.b.paths", "b/**");
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let c2 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let expected_note = latest_main_note(&lab);
    assert!(
        expected_note.contains(&format!("culprit: {c1}")),
        "{expected_note}"
    );
    assert!(
        expected_note.contains(&format!("culprit: {c2}")),
        "{expected_note}"
    );
    let (a_before, b_before) = (runs(&lab, "a"), runs(&lab, "b"));

    // Gap 2: `run --all` on settled `c2` keeps carried-over `a` and both culprits in notes.
    let r_all = lab.test_run(true);
    assert_eq!(r_all["passed"], false, "{r_all}");
    assert_eq!(r_all["units"].as_array().unwrap().len(), 1, "{r_all}");
    assert_eq!(latest_main_note(&lab), expected_note);
    let st = lab.test_status();
    assert!(failure(&st, "a").unwrap()["unverified"].is_null(), "{st}");
    assert!(failure(&st, "b").unwrap()["unverified"].is_null(), "{st}");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (a_before, b_before));

    // Mode switch to `all` on settled `c2` also preserves both failures and does not loop.
    config(&lab, "aigit-test.mode", "all");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(latest_main_note(&lab), expected_note);
    let st_all = lab.test_status();
    assert!(
        failure(&st_all, "a").unwrap()["unverified"].is_null(),
        "{st_all}"
    );
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    lab.git(&lab.repo(), &["config", "--unset", "aigit-test.mode"]);

    // Redefining `a` on `c2` before `run --all`: marks `a` unverified, must not drop `a` from note,
    // and `_worker` settles `a` under the new definition.
    let check_a2 = "if grep -q bad a/file.txt; then echo afail2 >&2; exit 1; fi";
    config(
        &lab,
        "aigit-test.block.a.cmd",
        &counted(&lab, "a", check_a2),
    );
    assert_eq!(lab.test_run(true)["passed"], false);
    assert_eq!(latest_main_note(&lab), expected_note);
    let st_redef = lab.test_status();
    assert_eq!(
        failure(&st_redef, "a").unwrap()["unverified"],
        true,
        "{st_redef}"
    );
    assert!(
        failure(&st_redef, "b").unwrap()["unverified"].is_null(),
        "{st_redef}"
    );
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!(runs(&lab, "a"), a_before + 1);
    assert!(failure(&lab.test_status(), "a").unwrap()["unverified"].is_null());

    // Control: on a brand-new unsettled commit `c3`, `run --all` leaves `a` & `b` unverified
    // without writing a note, and `_worker` settles `c3`.
    let c3 = lab.land_file(&w, "b/file.txt", "bad2\n");
    assert_eq!(lab.test_run(true)["passed"], false);
    assert!(!has_note(&lab, &c3));
    let st3 = lab.test_status();
    assert_eq!(failure(&st3, "a").unwrap()["unverified"], true, "{st3}");
    assert_eq!(failure(&st3, "b").unwrap()["unverified"], true, "{st3}");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    let n3 = note(&lab, &c3);
    assert!(n3.contains("- a：失败"), "{n3}");
    assert!(n3.contains(&format!("culprit: {c2}")), "{n3}");
}

#[test]
fn legacy_state_without_part_tested_or_unit_defs_settles_cleanly() {
    let lab = Lab::new("settle-legacy-state");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", check_a));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", check_b));
    config(&lab, "aigit-test.block.b.paths", "b/**");
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let c2 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let expected_note = latest_main_note(&lab);
    let sub_a_before = failure(&lab.test_status(), "a").unwrap()["subsequent_failures"]
        .as_u64()
        .unwrap();

    // Strip `unit_defs`, `part_tested`, and `config_def` to simulate a legacy format-2 DB.
    {
        let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
        conn.execute("DELETE FROM unit_defs", []).unwrap();
        conn.execute(
            "DELETE FROM meta WHERE key IN ('part_tested', 'config_def')",
            [],
        )
        .unwrap();
    }

    // `run --all` treats legacy records without evidence as unverified without corrupting notes.
    assert_eq!(lab.test_run(true)["passed"], false);
    assert_eq!(latest_main_note(&lab), expected_note);
    let st_mid = lab.test_status();
    assert_eq!(
        failure(&st_mid, "a").unwrap()["unverified"],
        true,
        "{st_mid}"
    );
    assert_eq!(
        failure(&st_mid, "b").unwrap()["unverified"],
        true,
        "{st_mid}"
    );

    // `_worker` settles both blocks, clears `unverified`, preserves culprits & count, and stops.
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    let st_done = lab.test_status();
    let fa = failure(&st_done, "a").unwrap();
    let fb = failure(&st_done, "b").unwrap();
    assert!(fa["unverified"].is_null(), "{st_done}");
    assert!(fb["unverified"].is_null(), "{st_done}");
    assert_eq!(fa["culprit"]["commit"], c1.as_str(), "{st_done}");
    assert_eq!(fb["culprit"]["commit"], c2.as_str(), "{st_done}");
    assert_eq!(
        fa["subsequent_failures"].as_u64().unwrap(),
        sub_a_before,
        "{st_done}"
    );
    assert_eq!(latest_main_note(&lab), expected_note);
    let (a_after, b_after) = (runs(&lab, "a"), runs(&lab, "b"));
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (a_after, b_after));
}
