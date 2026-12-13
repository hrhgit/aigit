//! Black-box verification of Git notes consistency across interruptions
//! before and after writing `refs/notes/aigit`, followed by restart with
//! unchanged config, block renames, config-only edits, or newer landings.

use super::{config, counted, has_note, note, runs};
use crate::common::Lab;
use aigit_plugin_kit::notes::{TestsOutcome, latest_by_source, parse_tests_note};
use aigit_test::state::StateDb;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

pub(super) fn notes_lock(lab: &Lab) -> PathBuf {
    lab.repo().join(".git/refs/notes/aigit.lock")
}

pub(super) fn lock_notes(lab: &Lab) {
    let lock = notes_lock(lab);
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "").unwrap();
}

pub(super) fn unlock_notes(lab: &Lab) {
    let _ = fs::remove_file(notes_lock(lab));
}

pub(super) fn set_block(lab: &Lab, name: &str, cmd: &str, paths: Option<&str>) {
    config(lab, &format!("aigit-test.block.{name}.cmd"), cmd);
    if let Some(p) = paths {
        config(lab, &format!("aigit-test.block.{name}.paths"), p);
    }
}

pub(super) fn remove_block(lab: &Lab, name: &str) {
    lab.git(
        &lab.repo(),
        &[
            "config",
            "--remove-section",
            &format!("aigit-test.block.{name}"),
        ],
    );
}

pub(super) fn tests_paragraphs(raw: &str) -> Vec<&str> {
    raw.split("\n\n")
        .map(str::trim)
        .filter(|p| p.starts_with("tests:"))
        .collect()
}

pub(super) fn main_note_tests(lab: &Lab) -> Value {
    let st = lab.aigit_ok(&lab.repo(), &["status", "--no-plugins"]);
    st["main_note"]["latest"]
        .as_array()
        .unwrap_or_else(|| panic!("missing main_note.latest: {st}"))
        .iter()
        .find(|item| item["source"] == "tests")
        .cloned()
        .unwrap_or_else(|| panic!("missing tests source in main_note.latest: {st}"))
}

pub(super) fn pending_note(lab: &Lab) -> (Option<String>, Option<String>) {
    let db = StateDb::open_if_exists(&lab.test_state_dir())
        .unwrap()
        .expect("state.db must exist");
    (
        db.get_meta("pending_note_commit").unwrap(),
        db.get_meta("pending_note_text").unwrap(),
    )
}

pub(super) fn failing_block_names(st: &Value) -> Vec<String> {
    let mut names: Vec<String> = st["failures"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| f["block"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

/// Check four-way consistency on `commit`: `refs/notes/aigit`, `aigit status`,
/// `aigit test status`, and a clean `--fresh` re-evaluation on the same commit.
pub(super) fn assert_note_matches_fresh(
    lab: &Lab,
    commit: &str,
    expected_outcome: TestsOutcome,
    expected_culprits: &[&str],
    expected_fail_blocks: &[&str],
) {
    let raw = note(lab, commit);
    let parsed = parse_tests_note(&raw).unwrap_or_else(|| panic!("invalid note:\n{raw}"));
    assert_eq!(parsed.outcome, expected_outcome, "raw note:\n{raw}");
    let want_culprits: Vec<String> = expected_culprits.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(parsed.culprits, want_culprits, "raw note:\n{raw}");

    let latest_para = latest_by_source(&raw, "tests").unwrap();
    let st_note = main_note_tests(lab);
    assert_eq!(st_note["commit"], commit, "{st_note}");
    assert_eq!(st_note["behind"], 0, "{st_note}");
    assert_eq!(st_note["outcome"], expected_outcome.as_str(), "{st_note}");
    assert_eq!(st_note["text"], latest_para, "{st_note}");

    let tst = lab.test_status();
    let mut want_blocks: Vec<String> = expected_fail_blocks
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    want_blocks.sort();
    assert_eq!(tst["last_tested"], commit, "{tst}");
    assert_eq!(failing_block_names(&tst), want_blocks, "{tst}");
    for f in tst["failures"].as_array().into_iter().flatten() {
        assert!(f["unverified"].is_null(), "unexpected unverified: {tst}");
    }

    let fresh = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(
        fresh["passed"],
        expected_outcome == TestsOutcome::Pass,
        "fresh verdict diverged from note: {fresh}"
    );
    assert_eq!(
        note(lab, commit),
        raw,
        "clean --fresh must agree with existing Git note without appending"
    );
    assert_eq!(failing_block_names(&lab.test_status()), want_blocks);
}

#[test]
fn interrupted_before_note_write_then_block_renamed_on_same_commit_reconciles_notes() {
    let lab = Lab::new("note-pre-crash-rename");
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    set_block(&lab, "a", &counted(&lab, "a", "true"), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", check_b), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!((runs(&lab, "a"), runs(&lab, "b")), (1, 1));

    // Partial failure on c1: block `b` fails while note write is blocked by lock.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "b/file.txt", "bad\n");
    lock_notes(&lab);
    let r_err = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_err.code, 2, "{} {}", r_err.out, r_err.err);
    assert!(!has_note(&lab, &c1));
    let (pc, pt) = pending_note(&lab);
    assert_eq!(pc.as_deref(), Some(c1.as_str()));
    assert!(
        pt.as_deref()
            .unwrap_or("")
            .contains(&format!("culprit: {c1}"))
    );

    // A second attempt while lock is still held must NOT lose pending_note_* metadata.
    let r_err2 = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_err2.code, 2, "{} {}", r_err2.out, r_err2.err);
    assert_eq!(pending_note(&lab).0.as_deref(), Some(c1.as_str()));
    unlock_notes(&lab);

    // Before restart on SAME c1: rename failing `b` -> failing `b2`.
    remove_block(&lab, "b");
    set_block(&lab, "b2", &counted(&lab, "b2", check_b), Some("b/**"));
    let worker = lab.test_cmd(&["_worker"]);
    assert_eq!(worker.code, 0, "{} {}", worker.out, worker.err);
    assert_eq!(runs(&lab, "a"), 1, "passing block a must not rerun");
    assert_eq!(runs(&lab, "b2"), 1);
    assert_eq!(pending_note(&lab), (None, None));

    let raw_fail = note(&lab, &c1);
    let paras = tests_paragraphs(&raw_fail);
    assert_eq!(
        paras.len(),
        2,
        "expected old pending + renamed fail:\n{raw_fail}"
    );
    assert!(paras[0].contains("- b：失败") && paras[0].contains(&format!("culprit: {c1}")));
    assert_eq!(paras[1], "tests: fail\n- b2：失败");
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[], &["b2"]);

    // Second interruption before note write: rename `b2` -> passing `b3` under lock.
    remove_block(&lab, "b2");
    set_block(&lab, "b3", &counted(&lab, "b3", "true"), Some("b/**"));
    lock_notes(&lab);
    let r_pass_err = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_pass_err.code, 2, "{} {}", r_pass_err.out, r_pass_err.err);
    assert_eq!(runs(&lab, "b3"), 1);
    assert_eq!(pending_note(&lab).1.as_deref(), Some("tests: pass (b3)"));
    assert_eq!(
        latest_by_source(&note(&lab, &c1), "tests"),
        Some("tests: fail\n- b2：失败")
    );
    unlock_notes(&lab);

    let worker2 = lab.test_cmd(&["_worker"]);
    assert_eq!(worker2.code, 0, "{} {}", worker2.out, worker2.err);
    assert_eq!(
        runs(&lab, "b3"),
        1,
        "flushing pending pass must not rerun b3"
    );
    assert_eq!(pending_note(&lab), (None, None));
    assert_eq!(lab.test_status()["last_passed"], c1.as_str());
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Pass, &[], &[]);
}

#[test]
fn interrupted_after_note_write_before_meta_clear_is_idempotent_on_restart() {
    let lab = Lab::new("note-post-crash-idempotent");
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    set_block(&lab, "a", &counted(&lab, "a", "true"), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", check_b), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "b/file.txt", "bad\n");
    lock_notes(&lab);
    let r_err = lab.test_cmd(&["run", "--json"]);
    assert_eq!(r_err.code, 2, "{} {}", r_err.out, r_err.err);
    unlock_notes(&lab);

    // Apply the exact staged note while leaving pending_note_* in state.db:
    // identical on-disk state to crashing right after `append_note` before clearing meta.
    let (staged_commit, staged_text) = pending_note(&lab);
    let staged_commit = staged_commit.expect("staged pending_note_commit");
    let staged_text = staged_text.expect("staged pending_note_text");
    assert_eq!(staged_commit, c1);
    lab.git(
        &lab.repo(),
        &["notes", "--ref", "aigit", "append", "-m", &staged_text, &c1],
    );
    // Another plugin appends its own source before restart.
    lab.git(
        &lab.repo(),
        &["notes", "--ref", "aigit", "append", "-m", "lint: ok", &c1],
    );

    let b_before = runs(&lab, "b");
    let worker = lab.test_cmd(&["_worker"]);
    assert_eq!(worker.code, 0, "{} {}", worker.out, worker.err);
    assert_eq!(pending_note(&lab), (None, None));
    assert_eq!(
        runs(&lab, "b"),
        b_before,
        "restart must not re-run settled block"
    );
    let raw1 = note(&lab, &c1);
    assert_eq!(
        tests_paragraphs(&raw1).len(),
        1,
        "post-write crash restart must not duplicate tests: fail:\n{raw1}"
    );
    assert_eq!(latest_by_source(&raw1, "lint"), Some("lint: ok"));

    // Foreground re-execution on same partial failure stays idempotent and keeps count 0.
    let r_again = lab.test_run(false);
    assert_eq!(r_again["passed"], false, "{r_again}");
    assert_eq!(lab.test_status()["failures"][0]["subsequent_failures"], 0);
    assert_eq!(tests_paragraphs(&note(&lab, &c1)).len(), 1);

    // Post-write crash on passing config fix, then another failing block added before restart.
    set_block(&lab, "b", &counted(&lab, "b", "true"), Some("b/**"));
    lock_notes(&lab);
    assert_eq!(lab.test_cmd(&["run", "--json"]).code, 2);
    unlock_notes(&lab);
    let (_, pass_text) = pending_note(&lab);
    let pass_text = pass_text.expect("staged pass note");
    lab.git(
        &lab.repo(),
        &["notes", "--ref", "aigit", "append", "-m", &pass_text, &c1],
    );
    set_block(
        &lab,
        "c",
        &counted(&lab, "c", "echo cfail >&2; exit 1"),
        Some("other.txt"),
    );

    let worker2 = lab.test_cmd(&["_worker"]);
    assert_eq!(worker2.code, 0, "{} {}", worker2.out, worker2.err);
    assert_eq!(pending_note(&lab), (None, None));
    let raw2 = note(&lab, &c1);
    let paras = tests_paragraphs(&raw2);
    assert_eq!(
        paras.len(),
        3,
        "expected [fail b, pass b, fail c] with zero duplicates:\n{raw2}"
    );
    assert!(paras[1].starts_with("tests: pass"), "{raw2}");
    assert_eq!(paras[2], "tests: fail\n- c：失败");
    assert_note_matches_fresh(&lab, &c1, TestsOutcome::Fail, &[], &["c"]);
}

#[test]
fn interrupted_before_note_write_flushes_old_commit_before_testing_new_landing() {
    let lab = Lab::new("note-pre-crash-next-commit");
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    let check_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    set_block(&lab, "a", &counted(&lab, "a", check_a), Some("a/**"));
    set_block(&lab, "b", &counted(&lab, "b", check_b), Some("b/**"));
    assert_eq!(lab.test_run(false)["passed"], true);

    // c1 breaks `a`, note write blocked by lock -> c1 has no note yet.
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    lock_notes(&lab);
    assert_eq!(lab.test_cmd(&["run", "--json"]).code, 2);
    assert!(!has_note(&lab, &c1));
    unlock_notes(&lab);

    // Before recovery, c2 fixes `a` and breaks `b`.
    let c2 = super::land_files(&lab, &w, &[("a/file.txt", "ok\n"), ("b/file.txt", "bad\n")]);
    let worker = lab.test_cmd(&["_worker"]);
    assert_eq!(worker.code, 0, "{} {}", worker.out, worker.err);
    assert_eq!(pending_note(&lab), (None, None));

    // c1 received its staged `a` failure note; c2 received its own `b` failure note.
    let p1 = parse_tests_note(&note(&lab, &c1)).expect("c1 note flushed");
    assert_eq!(p1.outcome, TestsOutcome::Fail);
    assert_eq!(p1.culprits, vec![c1.clone()]);
    assert!(note(&lab, &c1).contains("- a：失败"));
    assert_note_matches_fresh(&lab, &c2, TestsOutcome::Fail, &[&c2], &["b"]);
}
