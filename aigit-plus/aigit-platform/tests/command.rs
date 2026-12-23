use serde_json::Value;
use std::process::Command;

fn run(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_aigit-platform"))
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
fn status_is_light_and_check_only_shares_counts() {
    for (cmd, full) in [("status", false), ("check", true)] {
        let report = run(&[cmd]);
        assert_eq!(report["ok"], true);
        assert_eq!(report["git"]["core.filemode"], false);
        assert_eq!(report["git"]["core.ignorecase"], true);
        let p = &report["processes"];
        assert_eq!(p["checked"], full);
        assert_eq!(p.as_object().unwrap().len(), 4);
        match p["state"].as_str().unwrap() {
            "available" | "partial" => {
                assert!(full);
                assert!(p["visible"].as_u64().unwrap() > 0);
                assert_eq!(p["skipped"] == 0, p["state"] == "available");
            }
            "ready" => assert!(!full),
            "unsupported" | "permission_denied" | "unavailable" => assert!(p["visible"].is_null()),
            state => panic!("unexpected state {state}"),
        }
    }
}

#[test]
fn directory_identity_uses_the_caller_directory() {
    assert_eq!(run(&["same-dir", "-C", "src", ".", "../src"])["same"], true);
    assert_eq!(run(&["same-dir", "src", "tests"])["same"], false);
}

#[test]
fn permission_request_can_be_disabled_without_showing_a_system_prompt() {
    if aigit_plugin_kit::platform::complete_process_table().is_ok() {
        return;
    }
    let out = Command::new(env!("CARGO_BIN_EXE_aigit-platform"))
        .args(["process-table", "--request-permission", "--caller-pid"])
        .arg(std::process::id().to_string())
        .arg("--json")
        .env("AIGIT_PLATFORM_NO_ADMIN_PROMPT", "1")
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], false, "{value}");
    assert!(
        ["permission_denied", "unsupported"].contains(&value["error"].as_str().unwrap_or("")),
        "{value}"
    );
}
