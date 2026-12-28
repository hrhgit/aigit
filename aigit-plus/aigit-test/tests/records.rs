use crate::common::Lab;
use serde_json::Value;
use std::fs;

fn history(lab: &Lab) -> Value {
    let result = lab.test_cmd(&["history", "--json"]);
    assert_eq!(result.code, 0, "{result:?}");
    result.json
}

#[test]
fn cache_is_a_reference_and_fresh_is_a_new_execution() {
    let lab = Lab::new("attempts");
    lab.config(
        "aigit-test.cmd",
        "printf 'first\\377\\n'; printf 'stderr\\n' >&2; yes tail | head -n 5000",
    );
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_run(false)["units"][0]["cached"], true);
    lab.test_run_args(&["run", "--fresh", "--json"]);
    let data = history(&lab);
    let rounds = data["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 3);
    assert_eq!(data["local_attempts"].as_array().unwrap().len(), 2);
    let id = rounds[0]["items"][0]["attempt"].as_str().unwrap();
    assert_eq!(rounds[1]["items"][0]["attempt"], id);
    assert_ne!(rounds[2]["items"][0]["attempt"], id);
    let log = lab.test_cmd(&["log", id, "--json"]);
    assert_eq!(log.json["verified"], true, "{log:?}");
    let bytes = fs::read(log.json["path"].as_str().unwrap()).unwrap();
    assert!(bytes.starts_with(b"first\xff\nstderr\n"));
    assert!(bytes.ends_with(b"tail\n"));
    assert_eq!(bytes.len(), 25014);
    assert_ne!(lab.test_cmd(&["log", "../outside", "--json"]).code, 0);
}

#[test]
fn cargo_errors_are_not_limited_to_the_tail_and_failed_cases_are_named() {
    let lab = Lab::new("cargo-records");
    lab.config("aigit-test.cmd", "cargo test");
    lab.config("aigit-test.env", "CARGO_NET_OFFLINE=true");
    lab.config("aigit-test.runner", "self");
    let w = lab.connect("dev");
    lab.write(
        &w,
        "Cargo.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    lab.land_file(
        &w,
        "src/lib.rs",
        "pub fn one() -> u32 { false }\npub fn two() -> u32 { false }\n",
    );
    assert_eq!(lab.test_run(false)["passed"], false);
    let data = history(&lab);
    let a = &data["rounds"][0]["attempts"][0];
    assert_eq!(a["diagnostics"]["status"], "complete", "{a}");
    let errors = a["diagnostics"]["errors"].as_array().unwrap();
    for line in [1, 2] {
        assert!(
            errors.iter().any(|e| e["code"] == "E0308"
                && e["spans"][0]["line"] == line
                && e["spans"][0]["path"] == "src/lib.rs"),
            "{a}"
        );
    }
    assert!(a["system"]["rustc"].is_string());
    assert!(a["system"]["cargo"].is_string());
    assert!(a["system"]["host"].is_string());
    // Explicit targets must be recorded separately from the compiler host.
    let host = a["system"]["host"].as_str().unwrap();
    lab.config(
        "aigit-test.cmd",
        &format!("cargo test --offline --target {host} --message-format=json"),
    );
    lab.land_file(
        &w,
        "src/lib.rs",
        "#[test] fn named_failure() { panic!() }\n",
    );
    assert_eq!(lab.test_run(false)["passed"], false);
    let data = history(&lab);
    assert_eq!(data["rounds"][0]["attempts"][0]["system"]["target"], host);
    assert_eq!(
        data["rounds"][0]["attempts"][0]["failed_tests"][0], "named_failure",
        "{data}"
    );
}

#[test]
fn incomplete_compiler_stream_and_missing_report_are_explicit() {
    let lab = Lab::new("partial-records");
    lab.config("aigit-test.cmd", r#"echo '{"reason":"compiler-message","target":{"name":"lib"},"message":{"level":"error","message":"bad","spans":[]}}'; exit 1"#);
    lab.config("aigit-test.report", "missing.xml");
    assert_eq!(lab.test_run(false)["passed"], false);
    let data = history(&lab);
    let a = &data["rounds"][0]["attempts"][0];
    assert_eq!(a["diagnostics"]["status"], "incomplete");
    assert_eq!(a["diagnostics"]["errors"][0]["message"], "bad");
    assert_eq!(a["tests_status"], "incomplete");
    assert!(a["report_error"].is_string());
    assert_eq!(data["rounds"][0]["items"][0]["confidence"], "unknown");
}

#[cfg(unix)]
#[test]
fn signal_preserves_the_partial_log_and_invalidates_the_green_fact() {
    let lab = Lab::new("interrupted-records");
    lab.config("aigit-test.runner", "self");
    lab.config("aigit-test.cmd", "echo done");
    lab.test_run(false);
    lab.config("aigit-test.cmd", "echo half; kill -TERM $$");
    let _ = lab.test_cmd(&["run", "--fresh", "--json"]);
    let data = history(&lab);
    let round = &data["rounds"][1];
    assert_eq!(round["settled"], false, "{data}");
    assert_eq!(round["items"][0]["state"], "interrupted");
    let id = round["attempts"][0]["id"].as_str().unwrap();
    let log = lab.test_cmd(&["log", id, "--json"]);
    assert_eq!(
        fs::read(log.json["path"].as_str().unwrap()).unwrap(),
        b"half\n"
    );
    let blob = lab.git(&lab.repo(), &["cat-file", "blob", "refs/aigit/facts/test"]);
    let fact: Value = serde_json::from_str(&blob).unwrap();
    assert_eq!(fact["settled"], false);
}
