use serde_json::Value;
use std::process::Command;

fn run(args: &[&str]) -> Value {
    let out = Command::new(aigit_test_kit::cargo_bin!("aigit-platform"))
        .args(args)
        .arg("--json")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.fileMode")
        .env("GIT_CONFIG_VALUE_0", "off")
        .env("GIT_CONFIG_KEY_1", "core.ignoreCase")
        .env("GIT_CONFIG_VALUE_1", "yes")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn status_reports_git_file_settings() {
    for args in [&["status"][..], &[]] {
        let report = run(args);
        assert_eq!(report["ok"], true);
        assert_eq!(report["git"]["core.filemode"], false);
        assert_eq!(report["git"]["core.ignorecase"], true);
    }
}

#[test]
fn directory_identity_uses_the_caller_directory() {
    assert_eq!(run(&["same-dir", "-C", "src", ".", "../src"])["same"], true);
    assert_eq!(run(&["same-dir", "src", "tests"])["same"], false);
}
