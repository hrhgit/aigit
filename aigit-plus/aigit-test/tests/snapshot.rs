//! `status --json` reuses its last answer only while nothing it read changed.

use crate::common::{AIGIT_TEST, Lab};
use aigit_plugin_kit::snapshot;
use serde_json::Value;
use std::{fs, path::Path, time::Duration};

fn ask(lab: &Lab, env: &[(&str, &str)]) -> Value {
    let args = ["status", "--json"];
    let out = lab.run_program(Path::new(AIGIT_TEST), &lab.repo(), &args, env, None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    out.json
}

fn fresh(lab: &Lab) -> Value {
    ask(lab, &[("AIGIT_NO_SNAPSHOT", "1")])
}

/// Store the current answer and check that asking again runs no git.
fn store(lab: &Lab) -> Value {
    std::thread::sleep(Duration::from_millis(1100));
    let stored = ask(lab, &[]);
    let trace = lab.root.join("git-trace");
    let _ = fs::remove_file(&trace);
    assert_eq!(ask(lab, &[("GIT_TRACE", trace.to_str().unwrap())]), stored);
    let ran = fs::read_to_string(&trace).unwrap_or_default();
    assert!(ran.is_empty(), "git ran for an unchanged status: {ran}");
    stored
}

#[test]
fn main_results_and_settings_each_refresh_the_answer() {
    let lab = Lab::new("snapshot-inputs");
    lab.config("aigit-test.cmd", "! grep -q bad a/file.txt");
    lab.test_run(false);
    let passed = store(&lab);
    assert_eq!(passed["untested"]["count"], 0, "{passed}");

    let work = lab.connect("author");
    lab.land_keep_change(&work, "a/file.txt", "bad\n");
    let behind = ask(&lab, &[]);
    assert_eq!(behind, fresh(&lab));
    assert_eq!(behind["untested"]["count"], 1, "{behind}");
    store(&lab);

    lab.test_run(false);
    let failed = ask(&lab, &[]);
    assert_eq!(failed, fresh(&lab));
    assert_eq!(failed["failures"].as_array().unwrap().len(), 1, "{failed}");
    store(&lab);

    lab.config("aigit-test.mode", "off");
    let off = ask(&lab, &[]);
    assert_eq!(off, fresh(&lab));
    assert_eq!(off["mode"], "off", "{off}");
}

#[test]
fn a_running_worker_is_reported_and_its_death_is_noticed() {
    let lab = Lab::new("snapshot-worker");
    lab.config("aigit-test.cmd", "true");
    lab.test_run(false);
    assert!(store(&lab)["running"].is_null());

    let lock = aigit_test::state::WorkerLock::try_acquire(&lab.test_state_dir())
        .unwrap()
        .expect("nothing else is testing");
    assert!(ask(&lab, &[])["running"].is_object());
    let path = lab.test_state_dir().join(snapshot::FILE);
    let stored: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(stored["answer"]["running"].is_null());

    // A killed worker frees its lock and leaves every file as it was.
    drop(lock);
    assert!(ask(&lab, &[])["running"].is_null());
}
