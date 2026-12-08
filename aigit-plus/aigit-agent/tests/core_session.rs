//! The end of a session (docs/plus/agent/README.md, "送话" and "一直不解决
//! 就报警"): notes are dropped, nobody would read them; todos wait for
//! the next session, with an alarm meanwhile, and are handed over at the end
//! of a turn there, not at its start.

mod common;

use common::{Scene, wait_for};
use serde_json::Value;

fn tell(scene: &Scene, dir: &str, args: &[&str]) -> Value {
    let mut all = vec!["tell"];
    all.extend_from_slice(args);
    scene.agent(&scene.dir(dir), &all)
}

fn alarm_kinds(status: &Value) -> Vec<String> {
    status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap().to_string())
        .collect()
}

fn held(status: &Value) -> Vec<Value> {
    status["held"].as_array().unwrap().clone()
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
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    // The turn ends, the commit lands; the notes cannot be said there.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");
    // The plugin's note waits for a change of its file. Landing says nothing.
    let before = held(&scene.agent_status("a"));
    assert!(!before.is_empty(), "{before:?}");
    assert!(before.iter().all(|p| p["todo"] == false), "{before:?}");
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert!(held(&status).is_empty(), "{status}");
    assert!(alarm_kinds(&status).is_empty(), "{status}");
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
        &["--key", "t", "--todo", "--text", "aigit-test：主干坏了"],
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "n",
            "--path",
            "f.txt",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert_eq!(alarm_kinds(&status), ["session_ended"], "{status}");
    let text = status["alarms"][0]["text"].as_str().unwrap();
    assert!(text.contains("要它办的事"), "{text}");
    let left = held(&status);
    assert_eq!(left.len(), 1, "{status}");
    assert_eq!(left[0]["todo"], true);
    // The new session starts with the reminder only.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("git commit"), "{said}");
    assert!(
        !said.contains("主干坏了") && !said.contains("知道就行"),
        "{said}"
    );
    assert!(alarm_kinds(&scene.agent_status("a")).is_empty());
    // Not touched in the turn: handed over at its end.
    let answer = scene.stop("a", "s2", None, false);
    assert_eq!(
        Scene::said(&answer),
        "aigit 转交：aigit-test：主干坏了",
        "{answer}"
    );
}

#[test]
fn notes_after_the_session_ended_are_not_kept() {
    let scene = Scene::new("end-later", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "x two"]);
    scene.bash("a", "s1", "git commit -am 'x two'");
    scene.session_end("a", "s1");
    // A note from another plugin: not kept.
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "n",
            "--path",
            "f.txt",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    assert_eq!(told["waiting"], false, "{told}");
    // The landing's result comes in through the event reader: "landed" is
    // a note, not kept either.
    scene.settle();
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("a marked", || scene.state("a")["inbox"]["stirred"].is_u64());
    let status = scene.agent_status("a");
    assert!(held(&status).is_empty(), "{status}");
    assert!(status["landing"].as_array().unwrap().is_empty(), "{status}");
    assert!(alarm_kinds(&status).is_empty(), "{status}");
    // A todo is kept.
    let told = tell(
        &scene,
        "a",
        &["--key", "t", "--todo", "--text", "aigit-test：主干坏了"],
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
            "--text",
            "aigit-bigfile：又一条",
        ],
    );
    assert_eq!(told["waiting"], true, "{told}");
    let said = Scene::said(&scene.edit("a", "s2", "f.txt", "changed\n"));
    assert!(
        said.contains("又一条") && !said.contains("主干坏了"),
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

/// Arch #15:
/// 1. Switching sessions without `SessionEnd` (e.g. agy) closes the old session
///    and drops its notes instead of leaking them into the new session.
/// 2. Leftover `due` marks from a previous finished turn do not leak into the
///    next turn.
/// 3. A subagent `SessionStart` is ignored and never overwrites `reminded` or
///    clears the main session's `last_files`.
#[test]
fn session_switch_without_end_drops_notes_clears_due_and_ignores_subagent_start() {
    let scene = Scene::new("arch15-session", &["a"]);
    let dir = scene.dir("a");

    // 1. Subagent SessionStart must not touch main session's `reminded` or `last_files`.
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
    // Main session still gets its own reminder afterwards.
    let main_start = serde_json::json!({
        "hookEventName": "SessionStart",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir
    });
    let out = scene.host_hook("agy", "SessionStart", &main_start);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("git commit"),
        "main session must still receive reminder after subagent SessionStart"
    );

    // 2. Hang a note in `main-1` on agy, trigger it (queues `due` because agy
    //    cannot reply on PostToolUse), then finish the turn cleanly.
    tell(
        &scene,
        "a",
        &[
            "--key",
            "n-due",
            "--path",
            "g.txt",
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
    // Next turn's PreInvocation must NOT leak the old turn's leftover `due` note.
    let pre = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "main-1",
        "rootConversationId": "main-1",
        "cwd": dir,
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("旧回合的附注"),
        "leftover due note must be cleared on finished turn end: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 3. Switch directly to a brand-new conversation `main-2` without `SessionEnd`:
    //    old session's notes must be dropped.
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
    assert!(
        held(&scene.agent_status("a")).is_empty(),
        "switching sessions without SessionEnd must drop old notes: {}",
        scene.agent_status("a")
    );
}
