//! `aigit test run --fresh` (no outcome taken from the cache) and the note
//! on main kept up to date when the result on the same commit changes: the
//! last paragraph is always the newest result.

mod common;

use common::Lab;
use std::fs;

/// A command whose verdict comes from a file outside the repository, so the
/// tree stays the same while the result changes (like a tester that was
/// broken and got fixed).
fn verdict_cmd(lab: &Lab) -> String {
    let verdict = lab.root.join("verdict");
    fs::write(&verdict, "fail\n").unwrap();
    format!(
        "echo ran >> '{}'; if grep -q fail '{}'; then echo 'stale failure' >&2; exit 1; fi",
        lab.root.join("runs").display(),
        verdict.display()
    )
}

fn runs(lab: &Lab) -> usize {
    fs::read_to_string(lab.root.join("runs"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn note(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", commit])
}

#[test]
fn fresh_reruns_without_the_cache_and_the_note_follows_the_result() {
    let lab = Lab::new("fresh");
    let cmd = verdict_cmd(&lab);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", &cmd]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/"]);
    let main = lab.main();

    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(runs(&lab), 1);
    assert_eq!(note(&lab, &main), "tests: fail\n- a：失败");

    // The tester is fixed. The same main again: nothing runs, the known
    // failure stands and the note gets nothing new.
    fs::write(lab.root.join("verdict"), "pass\n").unwrap();
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(runs(&lab), 1);
    assert_eq!(
        note(&lab, &main),
        "tests: fail\n- a：失败",
        "same result: no new paragraph"
    );

    // `--fresh` runs every block again, not from the cache; the result
    // changed, so the note gets a new last paragraph and `aigit status`
    // says the newest.
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(r["units"][0]["block"], "a", "{r}");
    assert_eq!(r["units"][0]["cached"], false, "{r}");
    assert_eq!(runs(&lab), 2);
    let text = note(&lab, &main);
    assert!(text.ends_with("\n\ntests: pass (a)"), "{text}");
    let st = lab.aigit_ok(&lab.repo(), &["status"]);
    let said = st["main_note"]["text"].as_str().unwrap_or("");
    assert!(said.trim_end().ends_with("tests: pass (a)"), "{st}");
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());

    // Fresh again with the same result: it runs, nothing is appended.
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(runs(&lab), 3);
    assert_eq!(note(&lab, &main), text, "still passing: nothing appended");

    // Another plugin appends a note from a different source: `tests` latest
    // paragraph is still `tests: pass`, so re-running does not append a duplicate.
    lab.git(
        &lab.repo(),
        &["notes", "--ref", "aigit", "append", "-m", "lint: ok", &main],
    );
    let with_lint = note(&lab, &main);
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(
        note(&lab, &main),
        with_lint,
        "other plugin note must not trigger duplicate tests: pass"
    );

    // External verdict flip makes the failure flaky: note has no `culprit:` line.
    let w = lab.connect("flaky-note");
    fs::write(lab.root.join("verdict"), "fail\n").unwrap();
    let flaky_main = lab.land_file(&w, "a/touch.txt", "x\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    let flaky_note = note(&lab, &flaky_main);
    assert!(
        flaky_note.starts_with("tests: flaky"),
        "flaky note first line must match flaky conclusion, not tests: fail: {flaky_note}"
    );
    assert!(
        !flaky_note.contains("culprit:"),
        "flaky note must not carry culprit: {flaky_note}"
    );
    let parsed = aigit_plugin_kit::notes::parse_tests_note(&flaky_note).unwrap();
    assert_eq!(parsed.outcome, aigit_plugin_kit::notes::TestsOutcome::Flaky);
    assert!(parsed.culprits.is_empty(), "{parsed:?}");

    // `aigit status` summary line must agree with flaky (never show `tests: fail`).
    let status_out = std::process::Command::new(common::aigit_bin())
        .current_dir(lab.repo())
        .args(["status", "--no-plugins"])
        .output()
        .unwrap();
    let status_text = String::from_utf8_lossy(&status_out.stdout);
    assert!(
        status_text.contains("时好时坏") && !status_text.contains("tests: fail"),
        "aigit status summary should match flaky conclusion:\n{status_text}"
    );
}

#[test]
fn failing_note_writes_structured_culprit_commit() {
    let lab = Lab::new("structured-culprit");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", "test ! -f a/broken.txt"],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/"]);

    assert_eq!(lab.test_run(false)["passed"], true);
    let w = lab.connect("break-note");
    let culprit = lab.land_file(&w, "a/broken.txt", "boom\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");

    let fail_note = note(&lab, &culprit);
    assert!(
        fail_note.contains(&format!("culprit: {culprit}")),
        "failing note must carry structured full culprit line: {fail_note}"
    );
    let parsed = aigit_plugin_kit::notes::parse_tests_note(&fail_note).unwrap();
    assert_eq!(parsed.outcome, aigit_plugin_kit::notes::TestsOutcome::Fail);
    assert_eq!(parsed.culprits, vec![culprit]);
}

/// A failing outcome cached before the change of how tests run is not
/// reused: the cache key names how results are made.
#[test]
fn cache_key_names_the_way_results_are_made() {
    let v = aigit_test::bisect::CACHE_VERSION;
    assert!(v.starts_with("v3/"), "{v}");
    assert!(v.ends_with(env!("CARGO_PKG_VERSION")), "{v}");
}
