//! 经适配器协议问停止原因：声明了能力，从 `$HOME` 下 agy 的 CLI 日志读出额度和重置时间。
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(home: &Path, args: &[&str], input: &str) -> Value {
    let mut child = Command::new(aigit_test_kit::cargo_bin!("aigit-agent-agy"))
        .args(args)
        .env("HOME", home)
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn reports_the_quota_reset_from_the_cli_log() {
    let home = tempfile::tempdir().unwrap();
    let logs = home.path().join(".gemini/antigravity-cli/log");
    fs::create_dir_all(&logs).unwrap();
    let session = "4ee02330-fa6f-4421-923e-495acd12b6c5";
    fs::write(
        logs.join("cli-20261230_212000.log"),
        format!(
            "I1230 21:20:00.000000 1 server.go:1] conversation {session}\n\
             E1230 21:28:03.000000 1 errorreport.go:282] agent executor error: \
             RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 1h34m5s.\n"
        ),
    )
    .unwrap();

    assert_eq!(run(home.path(), &["metadata"], "")["stop_reason"], true);
    let frame = json!({"version":1,"id":"agy","session":session,"start":1_798_665_600});
    let reply = run(home.path(), &["stop-reason"], &format!("{frame}\n"));
    assert_eq!(
        reply["stop_reason"],
        json!({"reason":"quota","reset_at":1_798_666_083 + 5645}),
        "{reply}"
    );
}
