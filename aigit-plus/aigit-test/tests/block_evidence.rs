//! A block's result stands only on evidence: a block that is new or whose
//! definition changed is tested even when main has not moved (in the
//! foreground and in the background), a whole-suite failure is rechecked once
//! after a partial fix instead of being carried onto the new commit, a suite
//! pass never clears a named block's failure it did not test, and the result
//! survives an interrupted note write without testing again.

mod common;

use common::Lab;
use serde_json::Value;
use std::fs;

/// A shell command that appends a line to `<root>/runs-<tag>` and then runs `check`.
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

fn note(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", commit])
}

fn has_note(lab: &Lab, commit: &str) -> bool {
    let args = ["notes", "--ref", "aigit", "show", commit];
    lab.git_code(&lab.repo(), &args).0 == 0
}

fn failure<'a>(st: &'a Value, block: &str) -> Option<&'a Value> {
    st["failures"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["block"] == block)
}

fn unit<'a>(r: &'a Value, block: &str) -> &'a Value {
    r["units"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|u| u["block"] == block)
        .unwrap_or_else(|| panic!("block {block} did not run: {r}"))
}

/// Land several files in one landing and return the new main.
fn land_files(lab: &Lab, dir: &std::path::Path, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        lab.write(dir, path, content);
    }
    let r = lab.aigit_ok(dir, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    lab.main()
}

#[test]
fn added_or_redefined_block_is_tested_on_the_same_main() {
    let lab = Lab::new("evidence-same-main");
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    let main = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(runs(&lab, "a"), 1);

    // A new block on the same main: tested, not skipped and called a pass.
    let failing_b = counted(&lab, "b", "echo bfail >&2; exit 1");
    config(&lab, "aigit-test.block.b.cmd", &failing_b);
    config(&lab, "aigit-test.block.b.paths", "b/**");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(unit(&r, "b")["state"], "failing", "{r}");
    assert_eq!(runs(&lab, "a"), 1, "block a has evidence: not rerun");
    assert_eq!(runs(&lab, "b"), 1);
    let st = lab.test_status();
    let b = failure(&st, "b").unwrap_or_else(|| panic!("{st}"));
    assert!(
        b["culprit"].is_null(),
        "a new block's failure blames no landing: {st}"
    );
    let text = note(&lab, &main);
    assert!(text.starts_with("tests: pass"), "history kept: {text}");
    assert!(text.ends_with("tests: fail\n- b：失败"), "{text}");

    // Same main, nothing changed: the known result stands, nothing reruns.
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (1, 1));

    // The command of b is fixed in config: b reruns and passes.
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", "true"));
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(runs(&lab, "b"), 2);
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());
    assert!(note(&lab, &main).ends_with("tests: pass (b)"));

    // Paths and globals are part of the definition too, and a result cached
    // under the old definition is not reused even when the same files match.
    config(&lab, "aigit-test.block.a.paths", "a/");
    let r = lab.test_run(false);
    assert_eq!(unit(&r, "a")["cached"], false, "{r}");
    assert_eq!(runs(&lab, "a"), 2, "changed paths: a reruns");
    config(&lab, "aigit-test.block.a.paths", "other.txt");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(runs(&lab, "a"), 3);
    config(&lab, "aigit-test.global", "global.cfg");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (4, 3));
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (4, 3), "settled");
}

#[test]
fn background_worker_tests_new_blocks_with_or_without_a_new_main() {
    let lab = Lab::new("evidence-worker");
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    assert_eq!(lab.test_run(false)["passed"], true);

    // Config changed, main did not: the next wake-up tests block b.
    let failing_b = counted(&lab, "b", "echo bfail >&2; exit 1");
    config(&lab, "aigit-test.block.b.cmd", &failing_b);
    config(&lab, "aigit-test.block.b.paths", "b/**");
    let (woke, _) = lab.call_on_event("{\"kind\":\"landed\"}\n");
    assert_eq!(woke.code, 0, "{} {}", woke.out, woke.err);
    lab.wait_until_ok("worker to test the new block b", || {
        let st = lab.test_status();
        match failure(&st, "b") {
            Some(_) if st["running"].is_null() => Ok(()),
            _ => Err(st),
        }
    });
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (1, 1));

    // Another new block, then a landing that only touches a/: the worker
    // tests a for the landing and c for its missing evidence.
    config(&lab, "aigit-test.block.c.cmd", &counted(&lab, "c", "true"));
    config(&lab, "aigit-test.block.c.paths", "c/**");
    let w = lab.connect("w");
    let m = lab.land_keep_change(&w, "a/file.txt", "v2\n");
    let (woke, _) = lab.call_on_event("{\"kind\":\"landed\"}\n");
    assert_eq!(woke.code, 0, "{} {}", woke.out, woke.err);
    lab.wait_tested(&m);
    assert_eq!(
        (runs(&lab, "a"), runs(&lab, "b"), runs(&lab, "c")),
        (2, 1, 1)
    );
    assert!(failure(&lab.test_status(), "c").is_none());
}

/// `aigit-test.cmd` checks `a/file.txt`; block a does not. A landing that
/// also touches an unblocked file runs the suite, which fails.
fn suite_failing_lab(name: &str) -> (Lab, std::path::PathBuf, String) {
    let lab = Lab::new(name);
    let suite = counted(
        &lab,
        "all",
        &format!(
            "if [ -f '{}' ]; then sleep 30; fi; \
             if grep -q bad a/file.txt; then echo allfail >&2; exit 1; fi",
            lab.root.join("hang").display()
        ),
    );
    config(&lab, "aigit-test.cmd", &suite);
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    let w = lab.connect("w");
    let c1 = land_files(&lab, &w, &[("a/file.txt", "bad\n"), ("other.txt", "v2\n")]);
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    let st = lab.test_status();
    let all = failure(&st, "all").unwrap_or_else(|| panic!("{st}"));
    assert_eq!(all["culprit"]["commit"], c1.as_str(), "{st}");
    assert!(note(&lab, &c1).starts_with("tests: fail"));
    (lab, w, c1)
}

#[test]
fn suite_failure_fixed_by_a_partial_landing_is_rechecked_once() {
    let (lab, w, c1) = suite_failing_lab("evidence-suite-fixed");
    let before = runs(&lab, "all");

    // The fix only touches a/: part mode runs block a, and the suite is
    // rechecked once on the same round before anything is concluded.
    let c2 = lab.land_file(&w, "a/file.txt", "fixed\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(unit(&r, "all")["state"], "pass", "{r}");
    assert_eq!(runs(&lab, "all"), before + 1, "one recheck, no more");
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());
    assert!(
        note(&lab, &c2).starts_with("tests: pass"),
        "{}",
        note(&lab, &c2)
    );
    assert!(
        note(&lab, &c1).starts_with("tests: fail"),
        "old failure kept on c1"
    );

    // The suite passed: a later landing in a/ does not rerun it.
    lab.land_file(&w, "a/more.txt", "x\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(runs(&lab, "all"), before + 1);
}

#[test]
fn suite_failure_still_failing_after_recheck_keeps_its_culprit() {
    let (lab, w, c1) = suite_failing_lab("evidence-suite-still");
    let before = runs(&lab, "all");
    let c2 = lab.land_file(&w, "a/more.txt", "x\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(
        runs(&lab, "all"),
        before + 1,
        "rechecked once, not bisected again"
    );
    let st = lab.test_status();
    let all = failure(&st, "all").unwrap_or_else(|| panic!("{st}"));
    assert_eq!(all["since_commit"], c1.as_str(), "{st}");
    assert_eq!(all["culprit"]["commit"], c1.as_str(), "{st}");
    assert_eq!(all["subsequent_failures"], 1, "{st}");
    assert!(
        note(&lab, &c2).starts_with("tests: fail"),
        "confirmed on c2"
    );
}

#[test]
fn suite_recheck_that_times_out_leaves_the_old_failure_unverified() {
    let (lab, w, c1) = suite_failing_lab("evidence-suite-timeout");
    config(&lab, "aigit-test.timeout", "2");
    fs::write(lab.root.join("hang"), "").unwrap();
    let c2 = lab.land_file(&w, "a/x", "x\n");
    let r = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r.code, 2, "not tested: {} {}", r.out, r.err);
    assert_eq!(r.json["passed"], false, "{}", r.out);
    assert_eq!(unit(&r.json, "all")["unverified"], true, "{}", r.out);
    let st = lab.test_status();
    let all = failure(&st, "all").unwrap_or_else(|| panic!("{st}"));
    assert_eq!(all["unverified"], true, "{st}");
    assert_eq!(all["since_commit"], c1.as_str(), "{st}");
    assert_eq!(
        all["subsequent_failures"], 0,
        "a timeout adds no failure: {st}"
    );
    assert!(!has_note(&lab, &c2), "neither pass nor a new fail on c2");
    assert!(note(&lab, &c1).starts_with("tests: fail"));

    // The hang is gone: the next round on the same main rechecks and settles it.
    fs::remove_file(lab.root.join("hang")).unwrap();
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(unit(&r, "all")["state"], "failing", "{r}");
    let st = lab.test_status();
    let all = failure(&st, "all").unwrap_or_else(|| panic!("{st}"));
    assert!(all["unverified"].is_null(), "{st}");
    assert_eq!(all["since_commit"], c1.as_str(), "{st}");
    assert!(note(&lab, &c2).starts_with("tests: fail"));
}

#[test]
fn suite_pass_does_not_clear_a_named_failure_it_did_not_test() {
    let lab = Lab::new("evidence-suite-pass");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", check_b));
    config(&lab, "aigit-test.block.b.paths", "b/**");
    config(&lab, "aigit-test.global", "global.cfg");
    assert_eq!(lab.test_run(false)["passed"], true);
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let b_runs = runs(&lab, "b");

    // A global change runs only the suite; it passes, but b's failure is
    // tested again rather than cleared on the suite's word.
    lab.land_file(&w, "global.cfg", "v2\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(unit(&r, "b")["state"], "failing", "{r}");
    assert_eq!(runs(&lab, "b"), b_runs + 1);
    let st = lab.test_status();
    let b = failure(&st, "b").unwrap_or_else(|| panic!("{st}"));
    assert_eq!(b["since_commit"], c1.as_str(), "{st}");
    assert_eq!(b["culprit"]["commit"], c1.as_str(), "{st}");
}

#[test]
fn interrupted_note_write_is_finished_without_testing_again() {
    let lab = Lab::new("evidence-note-crash");
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    let main = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    // Block b is added; the round is saved but the note cannot be written.
    let failing_b = counted(&lab, "b", "echo bfail >&2; exit 1");
    config(&lab, "aigit-test.block.b.cmd", &failing_b);
    config(&lab, "aigit-test.block.b.paths", "b/**");
    let notes_lock = lab.repo().join(".git/refs/notes/aigit.lock");
    fs::create_dir_all(notes_lock.parent().unwrap()).unwrap();
    fs::write(&notes_lock, "").unwrap();
    let r = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r.code, 2, "{} {}", r.out, r.err);
    assert_eq!(runs(&lab, "b"), 1);
    assert_eq!(note(&lab, &main), "tests: pass (a)");
    fs::remove_file(&notes_lock).unwrap();

    // The background worker finishes the note; nothing is tested again.
    let worker = lab.test_cmd(&["_worker"]);
    assert_eq!(worker.code, 0, "{} {}", worker.out, worker.err);
    assert_eq!(runs(&lab, "b"), 1, "the saved result stands");
    assert!(note(&lab, &main).ends_with("tests: fail\n- b：失败"));
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (1, 1));
}

/// The counterexample of the plan: a suite command that passes says nothing
/// about a block it never ran, new or redefined.
#[test]
fn a_passing_suite_is_no_evidence_for_a_new_or_redefined_block() {
    let lab = Lab::new("evidence-suite-no-cover");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(&lab, "aigit-test.global", "global.cfg");
    assert_eq!(lab.test_run(false)["passed"], true);

    // A global change selects the suite, and b = false is added meanwhile.
    config(
        &lab,
        "aigit-test.block.b.cmd",
        &counted(&lab, "b", "exit 1"),
    );
    config(&lab, "aigit-test.block.b.paths", "b/**");
    let w = lab.connect("w");
    let m = lab.land_file(&w, "global.cfg", "v2\n");
    let (all_before, a_before) = (runs(&lab, "all"), runs(&lab, "a"));
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(unit(&r, "all")["state"], "pass", "{r}");
    assert_eq!(unit(&r, "b")["state"], "failing", "{r}");
    assert_eq!(runs(&lab, "all"), all_before + 1);
    assert_eq!(
        runs(&lab, "a"),
        a_before,
        "a has its own evidence: not rerun"
    );
    assert!(
        note(&lab, &m).starts_with("tests: fail"),
        "{}",
        note(&lab, &m)
    );

    // Same main: a is redefined to fail; the suite's pass here is no evidence.
    config(
        &lab,
        "aigit-test.block.a.cmd",
        &counted(&lab, "a", "exit 1"),
    );
    let r = lab.test_run(false);
    assert_eq!(unit(&r, "a")["state"], "failing", "{r}");
    assert_eq!(runs(&lab, "a"), a_before + 1);
}

/// `--all` and `mode=all` verify the suite command only: named blocks are
/// neither run nor rewritten, and the next `part` round checks what changed
/// meanwhile and what lacks evidence.
#[test]
fn suite_only_rounds_leave_named_blocks_to_the_next_part_round() {
    let lab = Lab::new("evidence-suite-only");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", check_a));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", "true"));
    config(&lab, "aigit-test.block.b.paths", "b/**");
    assert_eq!(lab.test_run(false)["passed"], true);
    let (a0, b0) = (runs(&lab, "a"), runs(&lab, "b"));

    config(&lab, "aigit-test.mode", "all");
    let w = lab.connect("w");
    let m1 = lab.land_file(&w, "a/file.txt", "bad\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "the suite passes: {r}");
    assert_eq!(r["units"].as_array().unwrap().len(), 1, "{r}");
    config(&lab, "aigit-test.block.c.cmd", &counted(&lab, "c", "true"));
    config(&lab, "aigit-test.block.c.paths", "c/**");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        (runs(&lab, "a"), runs(&lab, "b"), runs(&lab, "c")),
        (a0, b0, 0)
    );

    // Back to `part` on the same main: a changed since the last part round,
    // c has no evidence; b neither changed nor lacks evidence.
    lab.git(&lab.repo(), &["config", "--unset", "aigit-test.mode"]);
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(unit(&r, "a")["state"], "failing", "{r}");
    assert_eq!(unit(&r, "c")["state"], "pass", "{r}");
    assert_eq!(runs(&lab, "b"), b0, "{r}");
    let st = lab.test_status();
    let a = failure(&st, "a").unwrap_or_else(|| panic!("{st}"));
    assert_eq!(a["culprit"]["commit"], m1.as_str(), "{st}");

    // `--all` passes the suite again but leaves a's own failure alone.
    let r = lab.test_run(true);
    assert_eq!(r["units"].as_array().unwrap().len(), 1, "{r}");
    assert!(failure(&lab.test_status(), "a").is_some());
    assert_eq!(lab.test_run(false)["passed"], false);
}

#[test]
fn suite_only_all_flag_never_overwrites_named_failure_or_skips_part_worker() {
    let lab = Lab::new("evidence-all-no-false-pass");
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", check_a));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(&lab, "aigit-test.block.b.cmd", &counted(&lab, "b", "true"));
    config(&lab, "aigit-test.block.b.paths", "b/**");
    let c0 = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    // 1) Block `a` fails on `c1`; `run --all` on `c1` must NOT write `tests: pass` or bump `last_passed`.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(note(&lab, &c1).starts_with("tests: fail"));

    let r_all_c1 = lab.test_run(true);
    assert_eq!(r_all_c1["passed"], false, "{r_all_c1}");
    assert_eq!(r_all_c1["units"].as_array().unwrap().len(), 1, "{r_all_c1}");
    assert_eq!(lab.test_status()["last_passed"], c0.as_str());
    let n1 = note(&lab, &c1);
    assert!(!n1.contains("tests: pass"), "c1 fail overwritten:\n{n1}");

    // 2) `c2` touches `b/` while `a` is still broken; `run --all` leaves `a` unverified,
    //    must NOT write `tests: pass` on `c2`, and `_worker` must still settle `part` on `c2`.
    let c2 = lab.land_file(&w, "b/file.txt", "v2\n");
    let r_all_c2 = lab.test_run(true);
    assert_eq!(r_all_c2["passed"], false, "{r_all_c2}");
    assert!(
        !has_note(&lab, &c2),
        "unverified failure must not write pass/fail note on c2"
    );
    assert_eq!(lab.test_status()["last_passed"], c0.as_str());
    let st2 = lab.test_status();
    assert_eq!(failure(&st2, "a").unwrap()["unverified"], true, "{st2}");
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    assert!(
        note(&lab, &c2).starts_with("tests: fail"),
        "{}",
        note(&lab, &c2)
    );

    // 3) Control: fixing `a` on `c3` passes in `part`, and `run --all` on settled `c3` passes.
    let c3 = lab.land_file(&w, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_run(true)["passed"], true);
    assert_eq!(lab.test_status()["last_passed"], c3.as_str());
    assert!(note(&lab, &c3).starts_with("tests: pass"));

    // 4) Break `a` on `c4` and run `--all` BEFORE `part`: must NOT emit `tests: pass` on `c4`,
    //    and `_worker` must still run `part` and catch `a` failing on `c4`.
    let c4 = lab.land_file(&w, "a/file.txt", "bad-again\n");
    let r_all_c4 = lab.test_run(true);
    assert_eq!(r_all_c4["passed"], false, "{r_all_c4}");
    assert!(
        !has_note(&lab, &c4),
        "unsettled part main must not get tests: pass"
    );
    assert_eq!(lab.test_status()["last_passed"], c3.as_str());
    assert_eq!(lab.test_cmd(&["_worker"]).code, 0);
    let st4 = lab.test_status();
    assert_eq!(
        failure(&st4, "a").unwrap()["culprit"]["commit"],
        c4.as_str(),
        "{st4}"
    );
    assert!(
        note(&lab, &c4).starts_with("tests: fail"),
        "{}",
        note(&lab, &c4)
    );
}

#[test]
fn named_block_recheck_timeout_reruns_on_next_round_and_preserves_failure() {
    let lab = Lab::new("evidence-named-recheck-timeout");
    let hang = lab.root.join("hang-b");
    let check_b = format!(
        "if [ -f '{}' ]; then sleep 30; fi; \
         if grep -q bad b/file.txt && ! grep -q fix-b global.cfg; then echo bfail >&2; exit 1; fi",
        hang.display()
    );
    config(&lab, "aigit-test.cmd", &counted(&lab, "all", "true"));
    config(&lab, "aigit-test.block.a.cmd", &counted(&lab, "a", "true"));
    config(&lab, "aigit-test.block.a.paths", "a/**");
    config(
        &lab,
        "aigit-test.block.b.cmd",
        &counted(&lab, "b", &check_b),
    );
    config(&lab, "aigit-test.block.b.paths", "b/**");
    config(&lab, "aigit-test.global", "global.cfg");
    config(&lab, "aigit-test.timeout", "2");
    assert_eq!(lab.test_run(false)["passed"], true);

    // 1) Break `b` on `c1`, then fix via `global.cfg` on `c2` while `b` hangs during `after_suite_pass`.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    fs::write(&hang, "").unwrap();
    let c2 = lab.land_file(&w, "global.cfg", "fix-b\n");
    let r_to = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_to.code, 2, "{} {}", r_to.out, r_to.err);
    assert_eq!(unit(&r_to.json, "b")["unverified"], true, "{}", r_to.out);
    assert!(!has_note(&lab, &c2));

    // Remove hang: next manual run on the SAME main `c2` MUST recheck `b` and see it pass.
    fs::remove_file(&hang).unwrap();
    let r_ok = lab.test_run(false);
    assert_eq!(r_ok["passed"], true, "{r_ok}");
    assert_eq!(unit(&r_ok, "b")["state"], "pass", "{r_ok}");
    assert_eq!(unit(&r_ok, "b")["cached"], false, "{r_ok}");
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());
    assert!(
        note(&lab, &c2).starts_with("tests: pass"),
        "{}",
        note(&lab, &c2)
    );
    assert!(note(&lab, &c1).starts_with("tests: fail"));

    // 2) Break `b` on `c3`, then fix `b/file.txt` directly on `c4` while `b` hangs:
    //    `select_units` picks `b` directly, yet timeout must still keep `c3`'s
    //    failure intact without caching timeout, and recheck cleanly on the next run.
    lab.land_file(&w, "b/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.land_file(&w, "global.cfg", "v1\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let c3 = lab.land_file(&w, "b/file.txt", "bad2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    fs::write(&hang, "").unwrap();
    let c4 = lab.land_file(&w, "b/file.txt", "fixed2\n");
    let r_to2 = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_to2.code, 2, "{} {}", r_to2.out, r_to2.err);
    assert_eq!(unit(&r_to2.json, "b")["unverified"], true, "{}", r_to2.out);
    let st_mid = lab.test_status();
    let fb = failure(&st_mid, "b").unwrap_or_else(|| panic!("{st_mid}"));
    assert_eq!(fb["unverified"], true, "{st_mid}");
    assert_eq!(fb["since_commit"], c3.as_str(), "{st_mid}");
    assert_eq!(fb["subsequent_failures"], 0, "{st_mid}");
    assert_eq!(
        fb["timed_out"], false,
        "must preserve original failure reason: {st_mid}"
    );
    assert!(
        fb["output_tail"].as_str().unwrap_or("").contains("bfail"),
        "{st_mid}"
    );
    assert!(!has_note(&lab, &c4));

    fs::remove_file(&hang).unwrap();
    let r_ok2 = lab.test_run(false);
    assert_eq!(r_ok2["passed"], true, "{r_ok2}");
    assert_eq!(unit(&r_ok2, "b")["state"], "pass", "{r_ok2}");
    assert_eq!(unit(&r_ok2, "b")["cached"], false, "{r_ok2}");
    assert!(note(&lab, &c4).starts_with("tests: pass"));
}

#[path = "block_evidence/notes_recovery.rs"]
mod notes_recovery;

#[path = "block_evidence/notes_config.rs"]
mod notes_config;
