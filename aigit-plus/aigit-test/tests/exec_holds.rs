use crate::common::{AIGIT_TEST, Lab, agent_bin};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};

#[test]
fn background_exec_keeps_the_running_tree_stable_and_leaves_the_session_free() {
    let lab = Lab::new("exec-other-dir");
    lab.link_bin(agent_bin(), "aigit-agent");
    let session = lab.repo();
    let target = lab.connect("target-work");
    let peer = lab.connect("peer");
    let adapter = lab.start_session(&session, "claude", "session-a");
    let before = lab.main();
    let command = r#"cd "$HOME/target-work/a" && aigit test exec -- sh -c 'touch "$HOME/running"; while test -f "$HOME/running"; do sleep 0.05; done; cat file.txt'"#;
    let hook = |name: &str| {
        let mut payload = json!({
            "hook_event_name": name, "session_id": "session-a", "cwd": session,
            "tool_name": "Bash", "tool_use_id": "build-in-b",
            "tool_input": {"command": command, "run_in_background": true},
        });
        if name == "PostToolUse" {
            payload["tool_response"] = json!({"backgroundTaskId": "build-task"});
        }
        if name == "Stop" {
            payload = json!({"hook_event_name": name, "session_id": "session-a", "cwd": session,
                "background_tasks": [{"id":"build-task", "type":"shell", "command":command}]});
        }
        let result = lab.run_program(
            &adapter,
            &session,
            &["hook", name],
            &[],
            Some(&payload.to_string()),
        );
        assert_eq!(result.code, 0, "{result:?}");
    };
    hook("PreToolUse");
    assert_eq!(lab.aigit_ok(&session, &["hold"])["held"], false);
    let mut child = lab
        .command("sh", &session)
        .env("AIGIT_AGENT", "claude/session-a")
        .args(["-c", command])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let running = lab.root.join("running");
    lab.wait_until("command in target directory", || {
        assert!(child.try_wait().unwrap().is_none());
        running.exists()
    });
    hook("PostToolUse");
    let after_launch = lab.aigit_ok(&session, &["hold"]);
    hook("Stop");
    let main = lab.land_file(&peer, "a/file.txt", "from peer\n");
    let during = lab.git(&target, &["rev-parse", "HEAD"]);
    let active = lab.aigit_ok(&target, &["hold", "--list"]);
    let session_holds = lab.aigit_ok(&session, &["hold", "--list"]);
    fs::remove_file(running).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(during, before, "test sources changed during exec");
    assert_eq!(output.stdout, b"ok\n");
    assert_eq!(active["held"], true, "{active}");
    assert_eq!(after_launch["held"], false, "{after_launch}");
    assert_eq!(session_holds["held"], false, "{session_holds}");
    assert_eq!(lab.git(&session, &["rev-parse", "HEAD"]), main);
    assert_eq!(lab.aigit_ok(&target, &["hold"])["held"], false);
    // The next ordinary landing must bring in the missed file as well.
    let next = lab.land_file(&peer, "next.txt", "after exec\n");
    assert_ne!(next, main);
    assert_eq!(lab.git(&target, &["rev-parse", "HEAD"]), next);
    assert_eq!(
        fs::read_to_string(target.join("a/file.txt")).unwrap(),
        "from peer\n"
    );
}

fn running_exec(lab: &Lab, dir: &Path, marker: &str) -> Child {
    running_exec_with(lab, dir, marker, crate::common::aigit_bin())
}

fn running_exec_with(lab: &Lab, dir: &Path, marker: &str, aigit: &Path) -> Child {
    let mut child = lab
        .command(AIGIT_TEST, &lab.repo())
        .env("AIGIT_EXE", aigit)
        .arg("-C")
        .arg(dir)
        .args([
            "exec",
            "--",
            "sh",
            "-c",
            r#"touch "$HOME/$1"; while test -f "$HOME/$1"; do sleep 0.05; done"#,
            "sh",
            marker,
        ])
        .spawn()
        .unwrap();
    lab.wait_until("exec started", || {
        assert!(child.try_wait().unwrap().is_none());
        lab.root.join(marker).is_file()
    });
    child
}

#[test]
fn exec_protects_the_primary_checkout_immediately_after_init() {
    let lab = Lab::new("exec-primary");
    let primary = lab.repo();
    let mut child = running_exec(&lab, &primary, "running");
    let during = lab.aigit_ok(&primary, &["hold"]);
    fs::remove_file(lab.root.join("running")).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(during["held"], true, "{during}");
    assert_eq!(lab.aigit_ok(&primary, &["hold"])["held"], false);
}

#[test]
fn exec_allows_the_directory_to_land_while_its_files_stay_put() {
    let lab = Lab::new("exec-own-landing");
    lab.link_bin(agent_bin(), "aigit-agent");
    let dir = lab.connect("work");
    let adapter = lab.start_session(&dir, "claude", "own");
    let before = lab.main();
    lab.write(&dir, "other.txt", "own edit\n");
    let mut child = running_exec(&lab, &dir, "running");
    let payload =
        json!({"hook_event_name":"Stop", "session_id":"own", "cwd":dir, "background_tasks":[]});
    let stop = || {
        lab.run_program(
            &adapter,
            &dir,
            &["hook", "Stop"],
            &[],
            Some(&payload.to_string()),
        )
    };
    let first = stop();
    lab.settle();
    let on_main = lab.git(&dir, &["show", "refs/aigit/main:other.txt"]);
    // A second turn may finish while the first landing still awaits catch-up.
    // The running test must not cause an endless publish-failed continuation.
    let second = stop();
    let during = lab.git(&dir, &["rev-parse", "HEAD"]);
    fs::remove_file(lab.root.join("running")).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(first.code, 0, "{first:?}");
    assert_eq!(second.code, 0, "{second:?}");
    assert!(second.out.trim().is_empty(), "{second:?}");
    assert_eq!(on_main, "own edit");
    assert_eq!(during, before);
    lab.aigit_ok(&dir, &["publish", "--catch-up"]);
    assert_eq!(lab.git(&dir, &["rev-parse", "HEAD"]), lab.main());
}

#[cfg(unix)]
#[test]
fn concurrent_exec_renews_and_cancellation_only_frees_its_own_hold() {
    let lab = Lab::new("exec-parallel");
    let dir = lab.connect("work");
    let holds = || lab.aigit_ok(&dir, &["hold"])["holds"].take();
    let mut first = running_exec(&lab, &dir, "first");
    let first_hold = holds()[0].clone();
    let mut second = running_exec(&lab, &dir, "second");
    let together = holds();
    assert!(aigit_plugin_kit::platform::terminate_pid(second.id()));
    assert_eq!(second.wait().unwrap().code(), Some(143));
    assert_eq!(together.as_array().unwrap().len(), 2, "{together}");
    let remaining = holds();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["key"], first_hold["key"]);
    lab.wait_until("remaining hold renewed", || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let live = holds();
        assert_eq!(live[0]["key"], first_hold["key"]);
        live[0]["until"].as_i64().unwrap() > first_hold["until"].as_i64().unwrap()
    });
    fs::remove_file(lab.root.join("first")).unwrap();
    assert!(first.wait().unwrap().success());
    assert_eq!(holds(), json!([]));
}

#[cfg(unix)]
#[test]
fn failed_renewals_leave_the_command_running_and_are_retried() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new("exec-renewal");
    let dir = lab.connect("work");
    let flaky = lab.root.join("flaky-aigit");
    fs::write(
        &flaky,
        format!(
            r#"#!/bin/sh
if test -f "$HOME/refuse"; then
  case "$*" in *--for*) echo x >> "$HOME/refused"
    echo '{{"ok":false,"error":"busy","message":"test"}}'; exit 1;; esac
fi
exec "{}" "$@"
"#,
            crate::common::aigit_bin().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&flaky, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = running_exec_with(&lab, &dir, "running", &flaky);
    let until = || lab.aigit_ok(&dir, &["hold"])["holds"][0]["until"].as_i64();
    let first = until().unwrap();
    fs::write(lab.root.join("refuse"), "").unwrap();
    lab.wait_until("two refused renewals", || {
        assert!(
            child.try_wait().unwrap().is_none(),
            "the command was stopped"
        );
        fs::read_to_string(lab.root.join("refused")).is_ok_and(|log| log.lines().count() >= 2)
    });
    fs::remove_file(lab.root.join("refuse")).unwrap();
    lab.wait_until("hold renewed again", || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        until().is_some_and(|now| now > first)
    });
    fs::remove_file(lab.root.join("running")).unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(lab.aigit_ok(&dir, &["hold"])["held"], false);
}

#[test]
fn exec_still_runs_without_aigit_or_a_connected_directory() {
    let lab = Lab::new("exec-standalone");
    let plain = lab.root.join("plain");
    fs::create_dir(&plain).unwrap();
    lab.git(&plain, &["init", "-q"]);
    // Plugins may have created their own data before the center was initialized.
    fs::create_dir_all(plain.join(".git/aigit/test")).unwrap();
    let missing = lab.root.join("no-aigit");
    for (dir, exe) in [
        (&plain, crate::common::aigit_bin()),
        (&lab.connect("connected"), missing.as_path()),
    ] {
        let result = lab
            .command(AIGIT_TEST, dir)
            .env("AIGIT_EXE", exe)
            .args(["exec", "--", "sh", "-c", "exit 23"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(23), "{result:?}");
    }
    assert!(!plain.join(".git/aigit-hold").exists());
}
