//! Addressed notes survive a session switch and stay with their recipient.
//! Only outstanding todos raise an alarm when a session ends.

use crate::common;

use common::{Scene, alarm_kinds_from, tell, undelivered, undelivered_from, wait_for};
use serde_json::Value;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

#[test]
fn session_ended_with_only_notes_left_raises_no_alarm() {
    let scene = Scene::new("end-notes", &["a"]);
    // Anything waiting would be an alarm at once.
    scene.config("aigit-agent.alarmAfter", "0");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "x one"]);
    scene.bash("a", "s1", "git commit -am 'x one'");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--path",
            "src/lib.rs",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    // A continued turn cannot hand over the note a second time.
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");
    // The plugin's note waits for a change of its file. Landing says nothing.
    let before = undelivered_from(&scene.agent_status("a"));
    assert!(!before.is_empty(), "{before:?}");
    assert!(before.iter().all(|p| p["todo"] == false), "{before:?}");
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert_eq!(undelivered_from(&status).len(), 1, "{status}");
    assert!(alarm_kinds_from(&status).is_empty(), "{status}");
    // The next session hears only the reminder.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("git commit"), "{said}");
    assert!(!said.contains("进了主干"), "{said}");
    assert!(!said.contains("知道就行"), "{said}");
}

#[test]
fn session_ended_with_a_todo_alarms_and_hands_it_over_at_a_turn_end_next_session() {
    let scene = Scene::new("end-todo", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to",
            "s2",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "n",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert_eq!(alarm_kinds_from(&status), ["session_ended"], "{status}");
    let text = status["alarms"][0]["text"].as_str().unwrap();
    assert!(text.contains("要它办的事"), "{text}");
    let left = undelivered_from(&status);
    assert_eq!(left.len(), 2, "{status}");
    assert!(
        left.iter()
            .any(|w| w["todo"] == true && w["to"]["ids"] == serde_json::json!(["s2"]))
    );
    assert!(
        left.iter()
            .any(|w| w["todo"] == false && w["to"]["ids"] == serde_json::json!(["s1"]))
    );
    // The new session starts with the reminder only.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("git commit"), "{said}");
    assert!(
        !said.contains("主干坏了") && !said.contains("知道就行"),
        "{said}"
    );
    assert!(alarm_kinds_from(&scene.agent_status("a")).is_empty());
    // Not touched in the turn: handed over at its end.
    let answer = scene.stop("a", "s2", None, false);
    assert_eq!(
        Scene::said(&answer),
        "aigit 转交：aigit-test：主干坏了",
        "{answer}"
    );
}

#[test]
fn notes_after_the_session_ended_wait_for_the_specified_address() {
    let scene = Scene::new("end-later", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "x two"]);
    scene.bash("a", "s1", "git commit -am 'x two'");
    scene.session_end("a", "s1");
    // A plugin may address a session which has not started yet.
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "n",
            "--path",
            "f.txt",
            "--to",
            "s2",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    assert_eq!(told["waiting"], true, "{told}");
    // Landing should neither add a note nor discard the addressed one.
    scene.settle();
    scene.drain_plugins();
    wait_for("a marked", || scene.state("a")["inbox"]["stirred"].is_u64());
    let status = scene.agent_status("a");
    assert_eq!(undelivered_from(&status).len(), 1, "{status}");
    assert!(status["landing"].as_array().unwrap().is_empty(), "{status}");
    assert!(alarm_kinds_from(&status).is_empty(), "{status}");
    // A todo is kept.
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to",
            "s2",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    assert_eq!(told["waiting"], true, "{told}");
    // A new session: only the reminder at its start, and notes are kept again.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("git commit"), "{said}");
    assert!(
        !said.contains("主干坏了") && !said.contains("知道就行"),
        "{said}"
    );
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "m",
            "--path",
            "f.txt",
            "--to",
            "s2",
            "--text",
            "aigit-bigfile：又一条",
        ],
    );
    assert_eq!(told["waiting"], true, "{told}");
    let said = Scene::said(&scene.edit("a", "s2", "f.txt", "changed\n"));
    assert!(
        said.contains("又一条") && said.contains("知道就行") && !said.contains("主干坏了"),
        "{said}"
    );
    let answer = scene.stop("a", "s2", None, false);
    assert!(
        Scene::said(&answer).contains("aigit-test：主干坏了"),
        "{answer}"
    );
}

#[test]
fn publish_from_hook_sets_aigit_agent_with_host_and_session() {
    let scene = Scene::new("agent-name", &["a"]);
    scene.session_start("a", "5f3a9999");
    scene.edit("a", "5f3a9999", "f.txt", "edited by claude\n");
    let v1 = scene.version("a");
    let msg = scene.git(&scene.repo, &["log", "-1", "--format=%B", &v1]);
    assert!(msg.contains("Aigit-Agent: claude/5f3a9999"), "{msg}");
    assert!(!msg.contains("Aigit-Label:"), "{msg}");

    let st = scene.status("a");
    assert_eq!(
        st["status"]["version"]["who"]["agent"], "claude/5f3a9999",
        "{st}"
    );
    assert_eq!(
        st["status"]["change"]["who"]["agent"], "claude/5f3a9999",
        "{st}"
    );
    assert_eq!(st["status"]["version"]["labels"], serde_json::json!({}));

    // A later publish from turn end with another session updates Aigit-Agent.
    scene.session_start("a", "88bbccdd");
    scene.write("a", "g.txt", "from turn end\n");
    scene.stop("a", "88bbccdd", Some(0), false);
    scene.settle();
    let main_msg = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%B", "refs/aigit/main"],
    );
    assert!(
        main_msg.contains("Aigit-Agent: claude/88bbccdd"),
        "{main_msg}"
    );
}

#[test]
fn subagent_session_start_is_ignored_and_due_clears_on_turn_end() {
    let scene = Scene::new("sub-start-and-due", &["a"]);
    let dir = scene.dir("a");

    let sub_start = serde_json::json!({
        "hookEventName": "SessionStart",
        "conversationId": "sub-1",
        "rootConversationId": "main-1",
        "cwd": dir
    });
    let out = scene.host_hook("agy", "SessionStart", &sub_start);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        serde_json::json!({})
    );

    let main_start = serde_json::json!({
        "hookEventName": "SessionStart",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir
    });
    let out = scene.host_hook("agy", "SessionStart", &main_start);
    assert!(String::from_utf8_lossy(&out.stdout).contains("git commit"));

    tell(
        &scene,
        "a",
        &[
            "--key",
            "n-due",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "aigit-x：旧回合的附注",
        ],
    );
    let path = scene.write("a", "g.txt", "g2\n");
    let post = serde_json::json!({
        "hookEventName": "PostToolUse",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir,
        "toolCall": {"id": "t1", "name": "write_file", "args": {"Path": path}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );
    let stop = serde_json::json!({
        "hookEventName": "Stop",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop).status.success());
    let pre = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir,
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("旧回合的附注"));
}

#[test]
fn session_switch_without_end_keeps_notes_at_the_original_address() {
    let scene = Scene::new("switch-no-end", &["a"]);
    let dir = scene.dir("a");
    let start1 = serde_json::json!({
        "hookEventName": "SessionStart",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start1)
            .status
            .success()
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "n1",
            "--path",
            "g.txt",
            "--to",
            "main-1",
            "--text",
            "aigit-x：旧附注",
        ],
    );
    assert_eq!(undelivered(&scene, "a").len(), 1);

    let start2 = serde_json::json!({
        "hookEventName": "SessionStart",
        "conversationId": "main-2",
        "rootConversationId": "main-2",
        "cwd": dir
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start2)
            .status
            .success()
    );
    assert_eq!(
        undelivered(&scene, "a")[0]["to"]["ids"],
        serde_json::json!(["main-1"])
    );
}

#[test]
fn late_turn_end_after_session_end_does_not_resurrect_session() {
    let scene = Scene::new("late-turn-end-ended", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "unlanded work\n");
    scene.session_end("a", "sa");
    assert!(scene.state("a")["session"]["ended"].is_u64());

    assert!(scene.stop("a", "sa", None, false).is_null());
    let st = scene.state("a");
    assert!(st["session"]["ended"].is_u64(), "{st}");
    assert!(st["session"]["idle"].is_null(), "{st}");
    assert!(
        alarm_kinds_from(&scene.agent_status("a"))
            .iter()
            .any(|k| k == "session_ended")
    );
}

#[test]
fn rejected_landing_then_session_end_still_raises_alarm() {
    let scene = Scene::new("reject-session-end", &["a"]);
    scene.pre_land("echo 'tests failed'; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "unlanded edit\n");

    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    scene.session_end("a", "s1");

    assert!(
        alarm_kinds_from(&scene.agent_status("a"))
            .iter()
            .any(|k| k == "session_ended")
    );
    assert_eq!(scene.on_main("f.txt").unwrap(), "one\ntwo\nthree\n");
}

#[test]
fn session_ended_alarm_clears_after_commits_land_cleanly() {
    let scene = Scene::new("session-end-clear", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let allow = scene.root.join("allow");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'deny once'; exit 1",
        allow.display()
    ));

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 102; }\n");
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    scene.session_end("a", "s1");
    assert!(
        alarm_kinds_from(&scene.agent_status("a"))
            .iter()
            .any(|k| k == "session_ended")
    );

    std::fs::write(&allow, "").unwrap();
    scene.git(&scene.dir("a"), &["commit", "-qam", "fix 1"]);
    assert_eq!(scene.aigit(&scene.dir("a"), &["land"])["ok"], true);
    scene.write("a", "src/lib.rs", "pub fn x() { 103; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "fix 2"]);
    assert_eq!(scene.aigit(&scene.dir("a"), &["land"])["ok"], true);
    scene.settle();
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(alarm_kinds_from(&st).is_empty(), "{st}");
    assert!(undelivered_from(&st).is_empty(), "{st}");
}

#[test]
fn session_start_delivers_explicit_session_due_next_turn_todo_once_only_to_that_session() {
    let scene = Scene::new("session-start-to", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t-s1",
            "--to",
            "s1",
            "--todo",
            "--text",
            "aigit-x：只给 s1 的待办",
        ],
    );
    // A continued stop defers the unfinished todo to the next turn opening.
    assert!(scene.stop("a", "s1", None, true).is_null());
    assert_eq!(scene.state("a")["inbox"]["notes"][0]["due_next_turn"], true);

    // Another session opening (or ending) must never receive s1's todo.
    let other_open = Scene::said(&scene.session_start("a", "s2"));
    assert!(!other_open.contains("只给 s1 的待办"), "{other_open}");
    assert!(scene.stop("a", "s2", None, false).is_null());
    assert_eq!(
        undelivered(&scene, "a")[0]["to"]["ids"],
        serde_json::json!(["s1"])
    );

    // Re-entering s1 defers again via continued stop, then s1's SessionStart delivers
    // once and confirms via receipt so a second SessionStart does not repeat it.
    scene.session_start("a", "s1");
    assert!(scene.stop("a", "s1", None, true).is_null());
    assert_eq!(scene.state("a")["inbox"]["notes"][0]["due_next_turn"], true);
    let first = Scene::said(&scene.session_start("a", "s1"));
    assert!(first.contains("只给 s1 的待办"), "{first}");
    assert!(undelivered(&scene, "a").is_empty());
    let second = Scene::said(&scene.session_start("a", "s1"));
    assert!(!second.contains("只给 s1 的待办"), "{second}");
}

#[cfg(unix)]
#[test]
fn all_machine_sessions_prefer_live_local_history_without_refreshing() {
    use aigit_plugin_kit::testing::{TestRepo, build_bin};
    use serde_json::json;
    use std::path::Path;
    const PROGRAM: &str = env!("CARGO_BIN_EXE_aigit-agent");
    let mut repo = TestRepo::new("agent", "machine-sessions", PROGRAM);
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "initial"]);
    repo.init_aigit();
    repo.link_bin(PROGRAM, "aigit-agent");
    let adapter = build_bin(Path::new(PROGRAM), "aigit-host-codex", "aigit-agent-codex");
    repo.config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
    repo.config("aigit.machineName", "desk");
    let home = repo.root.join("codex");
    repo.set_env("CODEX_HOME", home.to_str().unwrap());
    let record = json!({"type":"session_meta","payload":{"cwd":repo.repo,"id":"new-local"}});
    repo.write(&home, "sessions/thread.jsonl", &record.to_string());
    let run = |args: &[&str]| repo.exec(PROGRAM, &repo.repo, args, &[], None).json;
    let plain = run(&["sessions", "--json"]);
    assert_eq!(plain["sessions"][0]["session"], "new-local", "{plain}");
    assert!(plain["sessions"][0].get("machine").is_none());
    let local = run(&["sessions", "--on", "self", "--json"]);
    let id = local["sessions"][0]["machine"].as_str().unwrap();
    assert_eq!(local["sessions"][0]["local"], true);
    let remote = "123456789abcdeffedcba98765432100";
    let machines = json!({"ok":true,"machines":[{"name":"other","machine":remote}]});
    repo.write_exec(
        repo.bin_dir.join("aigit-multi"),
        &format!("#!/bin/sh\ntest \"$*\" = 'status --json' || exit 1\necho '{machines}'\n"),
    );
    let report = json!({"ok":true,"sessions":[
        {"machine":id,"local":true,"agent":"codex","session":"stale"},
        {"machine":remote,"local":false,"agent":"codex","session":"new-local","snapshot_at":17}
    ]});
    repo.write_exec(
        repo.bin_dir.join("aigit-message"),
        &format!("#!/bin/sh\ntest \"$*\" = 'sessions --json' || exit 1\necho '{report}'\n"),
    );
    let all = run(&["sessions", "--all-machines", "--json"]);
    let entries = all["sessions"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{all}");
    assert_eq!(entries[0], local["sessions"][0]);
    assert_eq!(entries[1]["snapshot_at"], 17);
    assert_eq!(all["current_sessions"], plain["current_sessions"]);
    for name in ["desk", id] {
        assert_eq!(
            run(&["sessions", "--on", name, "--json"])["sessions"],
            local["sessions"]
        );
    }
    for name in ["other", remote, &remote[..12]] {
        let result = run(&["sessions", "--on", name, "--json"]);
        assert_eq!(result["sessions"], json!([entries[1]]), "{result}");
    }
    assert_eq!(
        run(&["sessions", "--all-machines", "--on", "self", "--json"])["error"],
        "usage"
    );
}
