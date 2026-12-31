use crate::common::Lab;
use aigit_test::state::WorkerLock;
use serde_json::{Value, json};
use std::fs;

#[test]
fn run_on_self_queues_the_request_from_the_calling_worktree() {
    let mut lab = Lab::new("run-on-self");
    let dir = lab.connect("requester");
    let machine = lab.aigit_ok(&dir, &["status", "--no-plugins"])["machine"].clone();
    let machines = json!({"versions":true, "machines":[{"self":true, "machine":machine}]});
    lab.write_exec(
        lab.bin_dir.join("aigit-multi"),
        &format!("#!/bin/sh\necho '{machines}'\n"),
    );
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
test "$1" = whoami && test . -ef "$HOME/requester" || exit 1
echo '{"ok":true,"agent":"codex/requester"}'
"#,
    );
    lab.config("aigit-multi.fact.test-jobs", "v1:both:test");
    lab.config(
        "aigit-test.cmd",
        r#"aigit-test jobs --json > "$HOME/queued.json""#,
    );
    let state = lab.root.display().to_string();
    lab.env.push(("XDG_STATE_HOME".into(), state));

    // Keep the worker idle until we can start it under a different Agent.
    let lock = WorkerLock::acquire_blocking(&lab.test_state_dir().join("remote")).unwrap();
    let submit = lab.aigit_raw(
        &dir,
        &["test", "run", "--on", "self", "--all", "--fresh", "--json"],
        &[],
        None,
    );
    assert_eq!(submit.code, 0, "{submit:?}");
    let request = submit.json;
    assert_eq!(request["state"], "queued");
    assert_eq!(request["agent"], "codex/requester");
    assert_eq!(request["all"], true);
    assert_eq!(request["fresh"], true);
    let submitted = request["submitted_at_ms"].as_u64().unwrap();
    assert_eq!(request["created"], submitted / 1000);
    drop(lock);

    let run = lab.aigit_raw(
        &lab.repo(),
        &["test", "_remote-tests"],
        &[("AIGIT_AGENT", "codex/worker")],
        None,
    );
    assert_eq!(run.code, 0, "{run:?}");
    let id = request["id"].as_str().unwrap();
    let result = lab.test_cmd(&["status", id, "--json"]).json;
    assert_eq!(result["state"], "passed", "{result}");
    assert_eq!(result["attempts"][0]["commit"], request["commit"]);
    let bytes = fs::read(lab.root.join("queued.json")).unwrap();
    let report: Value = serde_json::from_slice(&bytes).unwrap();
    let job = &report["jobs"][0];
    assert_eq!(job["agent"], request["agent"]);
    assert_eq!(job["submitted_at_ms"], submitted);
    let asked = job["requested_command"].as_str().unwrap();
    assert!(asked.ends_with(&format!("_remote-run {id}")), "{job}");
}
