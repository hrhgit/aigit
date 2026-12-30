//! End-to-end regression tests for K-11 (lost trunk facts once caused a pass_locked
//! infinite loop on revert).
use super::land_line;
use crate::common::{Lab, MAIN, aigit_bin};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run `aigit request` with a hard wall-clock timeout so a regression into an
/// infinite loop fails fast instead of hanging the test runner.
fn request_with_timeout(lab: &Lab, body: Value, limit: Duration) -> (Option<i32>, String) {
    let mut payload = body;
    payload["protocol"] = json!(2);
    let mut cmd = Command::new(aigit_bin());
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
fn k11_revert_rebuilds_missing_landing_records_without_looping() {
    let lab = Lab::new("k11-no-loop");
    let (ch, _v1, l_mid) = land_line(&lab, "w1", 2, "two");
    let before_count = lab.commits_on_main();

    // Keep `last_main` at `l_mid` and remove the landing records and their watermarks.
    {
        for tag in [10, 11, 12, 13, 35] {
            crate::common::native_delete_tag(&lab, tag);
        }
        for key in ["trunk_main", "trunk_step"] {
            crate::common::native_delete_key(
                &lab,
                crate::common::native_key(1, &[crate::common::NativeKeyPart::Text(key)]),
            );
        }
    }

    {
        let last_main = crate::common::native_json(
            &lab,
            &crate::common::native_key(1, &[crate::common::NativeKeyPart::Text("last_main")]),
        )
        .and_then(|value| value.as_str().map(str::to_owned));
        assert_eq!(last_main.as_deref(), Some(l_mid.as_str()));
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

/// R-23: `guard_landed_progress` must check `cur_main == cand` on both branches so
/// a concurrent external rewrite of `refs/aigit/main` between `update_and_drop`
/// and `record_main` during `Kind::Revert` never triggers false `reconcile` errors.
#[test]
fn r23_revert_guard_does_not_false_trigger_on_concurrent_external_rewrite() {
    for (name, reader_before_rewrite) in [("r23-single", false), ("r23-reader", true)] {
        let lab = Lab::new(name);
        let (ch, _v1, l1) = land_line(&lab, "w1", 2, "two");
        let tree_l1 = lab.git(&lab.repo(), &["rev-parse", &format!("{l1}^{{tree}}")]);
        let other = lab.git(
            &lab.repo(),
            &["commit-tree", &tree_l1, "-p", &l1, "-m", "external rewrite"],
        );
        let pause_dir = lab.root.join("pause");
        std::fs::create_dir_all(&pause_dir).unwrap();
        let pause_env = format!("runner_landed={}", pause_dir.display());

        let mut payload = json!({"protocol": 2, "op": "enqueue", "revert": l1});
        let mut child = Command::new(aigit_bin())
            .current_dir(lab.repo())
            .args(["request"])
            .env("HOME", &lab.root)
            .env("XDG_CONFIG_HOME", lab.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("AIGIT_NO_RUNNER", "1")
            .env("AIGIT_TEST_PAUSE", &pause_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.take().to_string().as_bytes())
            .unwrap();

        let arrived = pause_dir.join("reached");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !arrived.is_file() {
            assert!(Instant::now() < deadline, "{name}: pause point not reached");
            std::thread::sleep(Duration::from_millis(15));
        }
        if reader_before_rewrite {
            // Concurrent reader settles the revert commit while main still points to `cand`.
            let r = lab.request(json!({"op": "main"}));
            assert_eq!(r.code, 0, "{name}: {}", r.out);
        }
        // External rewrite replaces `refs/aigit/main` with `other` (does not contain `cand`).
        lab.git(&lab.repo(), &["update-ref", MAIN, &other]);
        // Release the first pause, plus any second pause if `pass` retries the revert on `other`.
        let go_path = pause_dir.join("go");
        let wait_deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if !go_path.exists() {
                let _ = std::fs::write(&go_path, "1");
            }
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            assert!(Instant::now() < wait_deadline, "{name}: child timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            status.code(),
            Some(0),
            "{name}: revert must not fail with false reconcile error: {stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let resp: Value = serde_json::from_str(&stdout).unwrap();
        assert_ne!(resp["error"], "reconcile", "{name}: {resp}");
        // Entry was never falsely marked `rejected/error` by `guard_landed_progress`.
        let q = lab.request(json!({"op": "queue", "all": true}));
        let rev_entry = q.json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "revert")
            .unwrap();
        assert_ne!(rev_entry["reason"], "error", "{name}: {rev_entry}");
        let view = lab.request(json!({"op": "changes", "ids": [ch]}));
        assert_eq!(view.code, 0, "{name}: {}", view.out);
    }
}

/// `aigit revert <commit>` on a landing that came from another center whose version never
/// reached this one: the revert lands here, and the center that landed it counts it reverted.
#[test]
fn cli_revert_of_a_landing_from_another_center() {
    let p = super::Pair::new("rev-foreign");
    let (ch, _ver, la) = land_line(&p.a, "wa", 2, "from-a");
    assert_eq!(super::fetch_main(&p.b, &p.a), la);
    let adv =
        p.b.request(json!({"op": "advance", "commit": la, "shared": true}));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);

    let r = p.b.run(&p.b.repo(), &["revert", &la], &[], None);
    assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
    let rb = p.b.main();
    assert_ne!(rb, la);

    assert_eq!(super::fetch_main(&p.a, &p.b), rb);
    let adv =
        p.a.request(json!({"op": "advance", "commit": rb, "shared": true}));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);
    let view =
        p.a.request(json!({"op": "changes", "ids": [ch], "with": ["landings"]}));
    assert_eq!(
        view.json["changes"][0]["latest_landed"], false,
        "{}",
        view.out
    );
    assert_eq!(
        view.json["changes"][0]["landings"][0]["reverted"],
        json!(rb),
        "{}",
        view.out
    );
}
