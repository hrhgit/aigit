//! End-to-end regression tests for K-11 (old/new format-2 mix causing pass_locked
//! infinite loop on revert) and K-16 (format-1 upgrade with side-branch landing).
use crate::common::{AIGIT, Lab, MAIN};
use crate::land_line;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run `aigit request` with a hard wall-clock timeout so a regression into an
/// infinite loop fails fast instead of hanging the test runner.
fn request_with_timeout(lab: &Lab, body: Value, limit: Duration) -> (Option<i32>, String) {
    let mut payload = body;
    payload["protocol"] = json!(2);
    let mut cmd = Command::new(AIGIT);
    cmd.current_dir(lab.repo())
        .args(["request"])
        .env("HOME", &lab.root)
        .env("XDG_CONFIG_HOME", lab.root.join(".config"))
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let out = child.wait_with_output().unwrap();
            return (
                status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            );
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return (None, "TIMEOUT".to_string());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn k11_old_binary_writes_without_trunk_landings_do_not_infinite_loop_on_revert() {
    let lab = Lab::new("k11-no-loop");
    let (ch, _v1, l_mid) = land_line(&lab, "w1", 2, "two");
    let before_count = lab.commits_on_main();

    // Simulate an old format-2 binary (`6a1fab4bd~1`) having written `l_mid` into
    // `landings` and `meta.last_main` on a DB that already has an empty `trunk_landings`
    // table (no `trunk_main` watermark or stale `trunk_main` pointing before `l_mid`).
    {
        let db = Connection::open(lab.data().join("state.db")).unwrap();
        db.execute_batch(
            "DELETE FROM trunk_landings;
             DELETE FROM meta WHERE key IN ('trunk_main', 'trunk_step');
             PRAGMA user_version = 1185966960;",
        )
        .unwrap();
    }

    // Reopen via `op: "main"` — must rebuild `trunk_landings` cleanly.
    let ping = lab.request(json!({"op": "main"}));
    assert_eq!(ping.code, 0, "{}", ping.out);

    // Enqueue revert on `l_mid`: must succeed cleanly and never loop.
    let (code, out) = request_with_timeout(
        &lab,
        json!({"op": "enqueue", "revert": l_mid}),
        Duration::from_secs(5),
    );
    assert_eq!(code, Some(0), "enqueue revert hung or failed: {out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(
        lab.commits_on_main(),
        before_count + 1,
        "must produce exactly 1 revert commit, not a loop"
    );
    let view = lab.request(json!({"op": "changes", "ids": [ch]}));
    assert_eq!(view.json["changes"][0]["landing_count"], 0, "{}", view.out);
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", MAIN]), lab.main());
}
