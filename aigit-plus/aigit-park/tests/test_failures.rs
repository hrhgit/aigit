use crate::common::{BAD, Lab};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

// The suite sees both cases. A rerun gets the original JUnit class and name,
// even when both contain the separator used in the display name.
const SUITE: &str = r#"#!/bin/sh
set -eu
echo "$AIGIT_TEST_COMMIT $*" >> "$HOME/runs"
case "$#" in
    0) ;;
    2) test "$1" = 'api::suite';;
    *) exit 2;;
esac
status=0
case_result() {
    printf '<testcase classname="api::suite" name="%s">' "$1"
    if [ "$2" = bad ]; then
        printf '<failure/>'
        status=1
    fi
    printf '</testcase>'
}
{
    printf '<testsuite>'
    if [ "$AIGIT_TEST_BLOCK" != secondary ] && { [ "$#" = 0 ] || [ "$2" = 'primary::case' ]; }; then
        result=good
        if grep -qx broken progress.txt; then result=bad; fi
        if grep -qx flaky progress.txt || { [ "$result" = bad ] && [ -f "$HOME/alternate" ]; }; then
            if [ -f "$HOME/failed" ]; then
                rm "$HOME/failed"
                result=good
            else
                touch "$HOME/failed"
                result=bad
            fi
        fi
        case_result 'primary::case' "$result"
    fi
    if [ "$AIGIT_TEST_BLOCK" != primary ] && { [ "$#" = 0 ] || [ "$2" = secondary ]; }; then
        result=good
        if { [ "$#" = 2 ] && [ -f "$HOME/isolated-secondary-fails" ]; } ||
            grep -qx 'always broken' caller.txt || {
            grep -qx initial progress.txt && grep -qx 'requires change' caller.txt
        }; then
            result=bad
        fi
        case_result secondary "$result"
    fi
    printf '</testsuite>'
} > report.xml
exit "$status"
"#;

fn run(lab: &Lab, passed: bool) -> Value {
    let out = lab.aigit_raw(&lab.repo, &["test", "run", "--json"], &[], None);
    assert_eq!(out.json["passed"], passed, "{out:?}");
    lab.settle();
    lab.aigit(&lab.repo, &["test", "status"])
}

fn setup(name: &str, rerun: bool) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    let suite = lab.root.join("suite");
    lab.write_exec(&suite, SUITE);
    lab.config("aigit-test.cmd", suite.to_str().unwrap());
    lab.config("aigit-test.report", "report.xml");
    if rerun {
        lab.config(
            "aigit-test.rerun",
            &format!("{} {{class}} {{name}}", suite.display()),
        );
    }
    run(&lab, true);
    let author = lab.connect("author");
    lab.enable();
    (lab, author)
}

#[test]
fn a_different_block_can_expose_a_new_failure() {
    let lab = Lab::new("other-block");
    lab.git(&lab.repo, &["config", "--unset", "aigit-test.cmd"]);
    let suite = lab.root.join("suite");
    lab.write_exec(&suite, SUITE);
    for block in ["primary", "secondary"] {
        let key = format!("aigit-test.block.{block}");
        lab.config(&format!("{key}.cmd"), suite.to_str().unwrap());
        lab.config(&format!("{key}.report"), "report.xml");
        lab.config(
            &format!("{key}.rerun"),
            &format!("{} {{class}} {{name}}", suite.display()),
        );
    }
    run(&lab, true);
    let author = lab.connect("author");
    let other = lab.connect("other");
    fail(&lab, &author);
    let main = lab.land(&other, &[("caller.txt", "requires change\n")]);
    run(&lab, false);
    lab.enable();
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    assert_eq!(
        result["problem"]["data"]["judge"]["new"][0]["name"], "api::suite::secondary",
        "{result}"
    );
    assert_eq!(lab.main_commit(), main);
    assert!(!lab.hold(&author));
}

fn fail(lab: &Lab, author: &Path) -> String {
    let origin = lab.land(author, &[("progress.txt", "broken\n")]);
    let state = run(lab, false);
    let item = &state["failures"][0]["items"][0];
    assert_eq!(item["kind"], "test", "{state}");
    assert_eq!(item["state"], "failing", "{state}");
    assert_eq!(item["culprit"], origin, "{state}");
    origin
}

fn reran(lab: &Lab, commit: &str) -> bool {
    lab.read(&lab.root, "runs")
        .lines()
        .any(|line| line == format!("{commit} api::suite primary::case"))
}

#[test]
fn stable_failure_is_parked_and_restored_after_the_main_failure_clears() {
    let (lab, author) = setup("stable-test", true);
    let origin = fail(&lab, &author);
    let stopped = lab.reconcile();
    assert_eq!(stopped["parked"], json!([origin]), "{stopped}");
    let parked = lab.main_commit();
    assert_eq!(stopped["candidate"], parked);
    assert!(lab.compiled(&parked) && reran(&lab, &parked));
    assert_eq!(lab.on_main("progress.txt"), "initial");
    assert_eq!(lab.read(&author, "progress.txt"), "broken\n");
    assert!(lab.hold(&author));
    lab.wait("repair handoff identifies the failing test", || {
        lab.tells().contains("测试失败 api::suite::primary::case")
    });
    assert_eq!(run(&lab, true)["failures"], json!([]));
    lab.write(&author, "extra.txt", "unfinished fix\n");
    lab.aigit(&author, &["publish"]);
    lab.reconcile();
    assert_eq!(lab.main_commit(), parked);
    assert!(lab.hold(&author));
    lab.write(&author, "progress.txt", "fixed\n");
    lab.write(&author, "caller.txt", "always broken\n");
    lab.aigit(&author, &["publish"]);
    lab.reconcile();
    let state = lab.status();
    let judge = &state["parks"][0]["attempt"]["problem"]["data"]["judge"];
    assert_eq!(judge["new"][0]["name"], "api::suite::secondary", "{state}");
    assert_eq!(lab.main_commit(), parked);
    assert!(lab.hold(&author));

    lab.write(&author, "caller.txt", "call=none\n");
    lab.aigit(&author, &["publish"]);
    let restored = lab.reconcile();
    assert_eq!(restored["unparked"], stopped["stopped"], "{restored}");
    let fixed = lab.main_commit();
    assert!(lab.compiled(&fixed) && reran(&lab, &fixed));
    assert_eq!(lab.on_main("progress.txt"), "fixed");
    assert_eq!(lab.on_main("extra.txt"), "unfinished fix");
    assert!(!lab.hold(&author));
    assert_eq!(lab.count("Aigit-Park"), 1);
    assert_eq!(lab.count("Aigit-Unpark"), 1);
}

#[test]
fn flaky_test_does_not_park() {
    let (lab, author) = setup("flaky-test", true);
    let main = lab.land(&author, &[("progress.txt", "flaky\n")]);
    let state = run(&lab, false);
    assert_eq!(
        state["failures"][0]["items"][0]["state"], "flaky",
        "{state}"
    );
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    assert!(result["problem"].is_null(), "{result}");
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&author));
}

#[test]
fn a_previously_stable_case_that_now_alternates_cannot_be_parked() {
    let (lab, author) = setup("alternating-test", true);
    let main = fail(&lab, &author);
    lab.write(&lab.root, "alternate", "");
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&author));
}

#[test]
fn another_failure_exposed_by_removal_prevents_parking() {
    let (lab, author) = setup("secondary-test", true);
    let other = lab.connect("other");
    fail(&lab, &author);
    let main = lab.land(&other, &[("caller.txt", "requires change\n")]);
    let state = run(&lab, false);
    assert_eq!(state["failures"][0]["items"].as_array().unwrap().len(), 1);
    // This case passes in the baseline suite but fails when run in isolation.
    lab.write(&lab.root, "isolated-secondary-fails", "");
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    let judge = &result["problem"]["data"]["judge"];
    assert_eq!(judge["new"][0]["name"], "api::suite::secondary", "{result}");
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&author));
}

#[test]
fn without_single_case_rerun_the_suite_alone_cannot_trigger_parking() {
    let (lab, author) = setup("no-rerun", false);
    let main = fail(&lab, &author);
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    assert_eq!(result["problem"]["reason"], "judge_rerun", "{result}");
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&author));
}

#[test]
fn a_test_failure_does_not_block_parking_a_later_compile_error() {
    let (lab, author) = setup("compile-before-tests", true);
    let other = lab.connect("other");
    let test_origin = fail(&lab, &author);
    let compile_origin = lab.land(&other, &[("api.txt", BAD)]);
    lab.fast();
    let state = lab.aigit(&lab.repo, &["test", "status"]);
    let items = state["failures"][0]["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| item["culprit"] == test_origin),
        "{state}"
    );
    assert!(
        items.iter().any(|item| item["culprit"] == compile_origin),
        "{state}"
    );
    let stopped = lab.reconcile();
    assert_eq!(stopped["parked"], json!([compile_origin]), "{stopped}");
    assert_eq!(lab.on_main("progress.txt"), "broken");
    assert!(lab.hold(&other));
}

#[test]
fn a_new_compile_error_also_prevents_parking_a_test_failure() {
    let (lab, author) = setup("test-removal-breaks-build", true);
    let other = lab.connect("other");
    lab.land(
        &author,
        &[("progress.txt", "broken\n"), ("api.txt", "api=new\n")],
    );
    let main = lab.land(&other, &[("caller.txt", "call=new\n")]);
    run(&lab, false);
    let result = lab.reconcile();
    assert_eq!(result["will_park"], false, "{result}");
    assert_eq!(
        result["problem"]["data"]["judge"]["new"][0]["path"],
        "caller.txt"
    );
    assert_eq!(lab.main_commit(), main);
    assert!(!lab.hold(&author));
}

#[test]
fn already_failing_case_is_not_a_new_failure_of_the_candidate() {
    let (lab, author) = setup("existing-failure", true);
    let other = lab.connect("other");
    let origin = fail(&lab, &author);
    lab.land(&other, &[("caller.txt", "always broken\n")]);
    let state = run(&lab, false);
    assert_eq!(state["failures"][0]["items"].as_array().unwrap().len(), 2);
    let stopped = lab.reconcile();
    assert_eq!(stopped["parked"], json!([origin]), "{stopped}");
    assert_eq!(lab.on_main("caller.txt"), "always broken");
    assert_eq!(lab.on_main("progress.txt"), "initial");
    assert!(!lab.hold(&other));
}

#[test]
fn a_test_location_is_not_an_api_upgrade_target() {
    let (lab, author) = setup("test-file", true);
    lab.link_bin(crate::common::plugin("aigit-card"), "aigit-card");
    lab.write_exec(
        lab.root.join("suite"),
        &SUITE.replace("<testcase ", "<testcase file=\"caller.txt\" "),
    );
    let maintainer = lab.connect("maintainer");
    lab.land(&maintainer, &[("caller.txt", "call=old\n")]);
    lab.aigit(
        &author,
        &["card", "new", "--goal", "upgrade", "--alters", "api"],
    );
    fail(&lab, &author);
    assert!(lab.reconcile()["stopped"].is_string());
    let state = lab.status();
    assert!(state["parks"][0]["upgrade"].is_null(), "{state}");
    lab.write(&author, "progress.txt", "fixed\n");
    lab.aigit(&author, &["publish"]);
    lab.reconcile();
    assert_eq!(lab.on_main("progress.txt"), "fixed");
}
