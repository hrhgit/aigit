//! Unified `aigit` client via `aigit_plugin_kit::center`:
//! - `latest` batching and error propagation;
//! - two-machine same-path regression (`parse_change_dir` ignores remote `gone: null` changes);
//! - `conflict::peers` reporting `latest` errors instead of swallowing them.

use crate::common;

#[cfg(unix)]
use common::Scene;
#[cfg(unix)]
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::process::{Command, Stdio};

/// `footprint::fetch_versions` propagates `op: "changes"` errors directly
/// without falling back to serial `aigit show` calls.
#[cfg(unix)]
#[test]
fn footprint_fetch_versions_propagates_changes_errors_without_serial_show() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("kit-center-fallback", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    let root_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let root_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);

    let run_case = |label: &str, req_error: &str| -> (Value, String) {
        let log = scene.root.join(format!("calls-{label}.log"));
        let fake = scene.root.join(format!("fake-aigit-{label}"));
        let dirs_json = json!({
            "ok": true,
            "dirs": [
                {"dir": root_a, "change": "c1"},
                {"dir": root_b, "change": "c2"},
            ]
        });
        let script = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{}'\n\
             case \"$1\" in\n\
               dirs) printf '%s\\n' '{}' ;;\n\
               request) while IFS= read -r input || [ -n \"$input\" ]; do printf '{{\"ok\":false,\"error\":\"{}\",\"message\":\"boom\"}}\\n'; done ;;\n\
               show) printf '{{\"ok\":true,\"version\":null}}\\n' ;;\n\
               *) printf '{{\"ok\":false,\"error\":\"unexpected\",\"message\":\"$*\"}}\\n' ;;\n\
             esac\n",
            log.display(),
            dirs_json,
            req_error,
        );
        fs::write(&fake, script).unwrap();
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).unwrap();

        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        cmd.args(["status", "--json"])
            .current_dir(scene.dir("a"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("AIGIT_EXE", &fake);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{label}: {out:?}");
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        let logged = fs::read_to_string(&log).unwrap_or_default();
        (val, logged)
    };

    // 1. Non-usage error (`state`): must propagate error directly and never call `show`.
    let (val_err, log_err) = run_case("state", "state");
    assert!(
        !log_err.contains("show "),
        "non-usage error must not fall back to serial show: {log_err}"
    );
    let dirs_err = val_err["dirs"].as_array().unwrap();
    assert!(
        dirs_err.iter().all(|d| d["wrote_error"]
            .as_str()
            .is_some_and(|e| e.contains("state: boom"))),
        "error must propagate to wrote_error: {val_err}"
    );

    // 2. `usage` error also propagates directly without falling back to `show`.
    let (val_usage, log_usage) = run_case("usage", "usage");
    assert!(
        !log_usage.contains("show "),
        "usage error must not fall back to serial show under protocol 2: {log_usage}"
    );
    let dirs_usage = val_usage["dirs"].as_array().unwrap();
    assert!(
        dirs_usage.iter().all(|d| d["wrote_error"]
            .as_str()
            .is_some_and(|e| e.contains("usage: boom"))),
        "usage error should propagate to wrote_error: {val_usage}"
    );
}

/// Regression for #10 inconsistency #1: two machines with the identical directory
/// path (`gone: null` on a remote change) must NEVER be routed to the local worktree
/// by `on-event`, whereas a local change (`gone: false`) IS routed.
#[cfg(unix)]
#[test]
fn on_event_does_not_route_remote_same_path_change_to_local_dir() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("remote-same-path", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "local work\n");
    let local_dir = scene.state("a")["dir"].as_str().unwrap().to_string();
    let local_change = scene.state("a")["repo"]["change"]
        .as_str()
        .unwrap()
        .to_string();

    let fake = scene.root.join("fake-aigit-remote");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "dirs":
    print(json.dumps({{"ok": True, "dirs": [{{"dir": {local_dir:?}, "change": None}}]}}))
    sys.exit(0)
if sys.argv[1] == "request":
    for line in sys.stdin:
        req = json.loads(line)
        assert req["protocol"] == 2
        assert req["op"] == "changes"
        changes = []
        for cid in req["ids"]:
            if cid == "remote-chg":
                changes.append({{
                    "id": cid,
                    "ok": True,
                    "dir": {{"machine": "other-host", "path": {local_dir:?}, "gone": None}},
                }})
            elif cid == "local-closed-chg":
                changes.append({{
                    "id": cid,
                    "ok": True,
                    "dir": {{"machine": "this-host", "path": {local_dir:?}, "gone": False}},
                }})
        print(json.dumps({{"ok": True, "changes": changes}}), flush=True)
    sys.exit(0)
sys.exit(1)
"#
    );
    fs::write(&fake, script).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let run_event = |seq: i64, change: &str| {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        cmd.arg("on-event")
            .current_dir(scene.repo.join(".git"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("AIGIT_EXE", &fake);
        let mut child = cmd.spawn().unwrap();
        let ev = json!({"seq": seq, "kind": "closed", "change": change});
        writeln!(child.stdin.take().unwrap(), "{ev}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };

    // 1. Remote change with identical path (`gone: null`): local dir stays untouched.
    run_event(700, "remote-chg");
    let st1 = scene.state("a");
    assert_eq!(
        st1["repo"]["change"].as_str(),
        Some(local_change.as_str()),
        "remote same-path closed event must not close local change: {st1}"
    );
    assert_ne!(
        st1["inbox"]["event_seq"].as_i64(),
        Some(700),
        "remote same-path event must not be routed to local dir: {st1}"
    );

    // 2. Local change (`gone: false`) with identical path: routed and closes change.
    run_event(701, "local-closed-chg");
    let st2 = scene.state("a");
    assert_eq!(st2["inbox"]["event_seq"].as_i64(), Some(701), "{st2}");
    assert!(st2["repo"]["change"].is_null(), "{st2}");
}

/// `on-event` propagates `latest` center failures instead of silently dropping events.
#[cfg(unix)]
#[test]
fn on_event_reports_center_latest_error_instead_of_swallowing() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("on-event-err", &["a"]);
    scene.session_start("a", "sa");
    let fake = scene.root.join("fake-aigit-err");
    fs::write(
        &fake,
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "dirs":
    print(json.dumps({"ok": True, "dirs": []}))
    sys.exit(0)
if sys.argv[1] == "request":
    for line in sys.stdin:
        print(json.dumps({"ok": False, "error": "db", "message": "disk locked"}), flush=True)
    sys.exit(0 if "--stream" in sys.argv else 1)
sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &fake);
    assert_eq!(
        cmd.get_current_dir(),
        Some(scene.repo.join(".git").as_path())
    );
    let mut child = cmd.spawn().unwrap();
    let ev = json!({"seq": 10, "kind": "closed", "change": "unknown-chg"});
    writeln!(child.stdin.take().unwrap(), "{ev}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        !out.status.success(),
        "on-event must fail on center db error"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("disk locked"), "{err}");
}

/// `conflict::peers` reports `latest` lookup errors on stderr instead of swallowing them.
#[cfg(unix)]
#[test]
fn conflict_peers_reports_latest_error_on_stderr() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("conflict-err", &["a"]);
    scene.session_start("a", "sa");
    let path = scene.write("a", "f.txt", "edited\n");

    let fake = scene.root.join("fake-aigit-peer");
    fs::write(
        &fake,
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "publish":
    print(json.dumps({
        "ok": True,
        "published": "v1",
        "carried_version": "v1",
        "base": "m1",
        "main": "m1",
        "head": "h1",
        "status": {
            "change": {"id": "own-chg", "state": "open"},
            "version": {"commit": "v1", "seq": 1, "tree": "t1", "base": "m1"},
            "conflicts": [{"with": "other-chg", "paths": ["f.txt"]}]
        }
    }))
    sys.exit(0)
if sys.argv[1] == "request":
    for line in sys.stdin:
        print(json.dumps({"ok": False, "error": "db", "message": "peer query broken"}), flush=True)
    sys.exit(0 if "--stream" in sys.argv else 1)
sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let payload = common::post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path}));
    let mut cmd = Command::new(crate::common::claude_bin());
    cmd.args(["hook", "PostToolUse"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &fake);
    assert_eq!(cmd.get_current_dir(), Some(scene.root.as_path()));
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("peer query broken"),
        "conflict::peers must log latest error instead of swallowing: {stderr}"
    );
}
