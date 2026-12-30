//! Hold concurrency, session boundaries, per-agent isolation, visitor holds,
//! release ordering, and wrong-format recovery tests (`#02` #6–9).

use crate::common;

use common::{
    Scene, base, hold_keys, kernel_holds as held, post_tool, tell, wait_for, wait_hook_seq_after,
    write_exec,
};
use serde_json::json;
use std::fs;

/// A stale `Stop` that wakes up after a new session `s2` acquires a background
/// hold must not release `s2`'s active hold.
#[test]
fn stale_stop_after_wait_confirmed_does_not_release_new_session_hold() {
    let scene = Scene::new("stale-stop-hold", &["a"]);
    scene.config("aigit-agent.confirmWait", "2");
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let v1 = scene.version("a");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "fix v1",
        ],
    );
    scene.edit("a", "s1", "f.txt", "v2\n");

    let mut bg1 = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg1["tool_response"] = json!({"backgroundTaskId": "bg-s1"});
    scene.hook(&bg1);
    assert!(held(&scene, "a"));

    let stop_s1 = json!({
        "hook_event_name": "Stop",
        "session_id": "s1",
        "cwd": dir_a,
        "stop_hook_active": false,
    });
    let seq_before = scene.state("a")["session"]["hook_seq"].as_u64().unwrap();
    let scene_ref = &scene;
    std::thread::scope(|scope| {
        let stop_thread = scope.spawn(|| scene_ref.hook_raw(&stop_s1));
        wait_hook_seq_after(scene_ref, "a", seq_before);
        scene_ref.session_start("a", "s2");
        let mut bg2 = post_tool(
            &scene_ref.dir("a"),
            "s2",
            "Bash",
            json!({"command": "sleep 60", "run_in_background": true}),
        );
        bg2["tool_response"] = json!({"backgroundTaskId": "bg-s2"});
        scene_ref.hook(&bg2);
        assert!(held(scene_ref, "a"));
        assert!(stop_thread.join().unwrap().status.success());
    });

    assert!(
        held(&scene, "a"),
        "stale s1 Stop must not release s2's active kernel hold; keys={:?}",
        hold_keys(&scene, "a")
    );
}

/// Late same-session hooks arriving after `SessionEnd` never acquire holds.
#[test]
fn late_hooks_after_session_end_never_acquire_holds() {
    let scene = Scene::new("s02-late-after-end", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.session_end("a", "s1");
    assert!(!held(&scene, "a"));

    let mut pre = base(&dir_a, "s1", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("late-fg");
    pre["tool_input"] = json!({"command": "echo hi"});
    scene.hook(&pre);
    assert!(!held(&scene, "a"));

    let mut post_bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    post_bg["tool_use_id"] = json!("late-bg");
    post_bg["tool_response"] = json!({"backgroundTaskId": "bg-late"});
    scene.hook(&post_bg);
    assert!(!held(&scene, "a"));

    scene.stop("a", "s1", Some(1), false);
    assert!(!held(&scene, "a"));
}

/// Pending background hold tracks `(agent, tool_id)` so a parallel `Read` or
/// shared-dir subagent `read_file` never drops the parent's hold.
#[test]
fn pending_bg_hold_survives_parallel_read_and_subagent_read() {
    let scene = Scene::new("s03-parallel", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    let mut pre_bg = base(&dir_a, "s1", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_use_id"] = json!("t-bg");
    pre_bg["tool_input"] = json!({"command": "sleep 30", "run_in_background": true});
    scene.hook(&pre_bg);
    assert!(held(&scene, "a"));

    let mut post_read = post_tool(
        &dir_a,
        "s1",
        "Read",
        json!({"file_path": dir_a.join("f.txt")}),
    );
    post_read["tool_use_id"] = json!("t-read");
    scene.hook(&post_read);
    assert!(held(&scene, "a"));

    let scene2 = Scene::new("s03-agy-sub", &["a"]);
    let dir2 = scene2.dir("a");
    let pre_sub = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "root-conv",
        "rootConversationId": "root-conv",
        "cwd": dir2,
        "toolCall": {
            "id": "call-sub",
            "name": "invoke_subagent",
            "args": {"TypeName": "research", "Role": "Reader", "Prompt": "check"}
        }
    });
    assert!(
        scene2
            .host_hook("agy", "PreToolUse", &pre_sub)
            .status
            .success()
    );
    assert!(held(&scene2, "a"));

    let child_read = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "child-conv",
        "rootConversationId": "root-conv",
        "cwd": dir2,
        "error": "",
        "result": "Showing lines 1-3 of 3\n1: one\n",
        "toolCall": {
            "id": "call-child-read",
            "name": "read_file",
            "args": {"Path": dir2.join("f.txt")}
        }
    });
    assert!(
        scene2
            .host_hook("agy", "PostToolUse", &child_read)
            .status
            .success()
    );
    assert!(held(&scene2, "a"));
}

/// Cross-directory `apply_patch` acquires a visitor hold on the target workdir
/// without polluting its session state.
#[test]
fn visitor_cross_dir_apply_patch_holds_and_releases_target() {
    let scene = Scene::new("visitor-patch", &["w1", "w2"]);
    let w1 = scene.dir("w1");
    let w2 = scene.dir("w2");
    scene.host_reply("codex", &base(&w1, "s1", "SessionStart"));

    let target_file = w2.join("g.txt");
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-g\n+g-patched\n*** End Patch",
        target_file.display()
    );
    let pre = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s1",
        "cwd": w1,
        "tool_name": "apply_patch",
        "tool_use_id": "patch-1",
        "tool_input": {"input": patch}
    });
    assert!(
        scene
            .host_hook("codex", "PreToolUse", &pre)
            .status
            .success()
    );
    assert!(!held(&scene, "w1"));
    assert!(held(&scene, "w2"));
    assert_eq!(
        scene.state("w2")["session"]["holds"][0]["agent"],
        json!("visitor:s1")
    );

    fs::write(&target_file, "g-patched\n").unwrap();
    let post = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "s1",
        "cwd": w1,
        "tool_name": "apply_patch",
        "tool_use_id": "patch-1",
        "tool_input": {"input": patch},
        "tool_response": {"ok": true}
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &post)
            .status
            .success()
    );
    assert!(!held(&scene, "w2"));
    assert!(scene.agent_status("w2")["session"].is_null());
}

/// Outside-repo `cwd` visitor foreground and background holds record in target
/// `DirState` under `"visitor:..."` and release on `AfterTool` by `tool_id`.
#[test]
fn visitor_outside_repo_foreground_and_background_holds_release_by_tool_id() {
    let scene = Scene::new("visitor-outside", &["w2"]);
    let w2 = scene.dir("w2");
    let outside = scene.root.join("outside-cwd");
    fs::create_dir_all(&outside).unwrap();
    let target_file = w2.join("g.txt");

    let mut pre_out_fg = base(&outside, "s-out", "PreToolUse");
    pre_out_fg["tool_name"] = json!("MultiEdit");
    pre_out_fg["tool_use_id"] = json!("v-fg");
    pre_out_fg["tool_input"] = json!({"file_path": target_file});
    scene.hook(&pre_out_fg);
    assert!(held(&scene, "w2"));
    assert_eq!(
        scene.state("w2")["session"]["holds"][0]["agent"],
        json!("visitor:s-out")
    );
    let mut post_out_fg = post_tool(
        &outside,
        "s-out",
        "MultiEdit",
        json!({"file_path": target_file}),
    );
    post_out_fg["tool_use_id"] = json!("v-fg");
    scene.hook(&post_out_fg);
    assert!(!held(&scene, "w2"));

    let mut pre_out_bg = base(&outside, "s-out", "PreToolUse");
    pre_out_bg["tool_name"] = json!("MultiEdit");
    pre_out_bg["tool_use_id"] = json!("v-bg");
    pre_out_bg["tool_input"] = json!({"file_path": target_file, "run_in_background": true});
    scene.hook(&pre_out_bg);
    assert!(held(&scene, "w2"));
    assert_eq!(
        scene.state("w2")["session"]["holds"][0]["kind"]["kind"],
        json!("background")
    );
    assert_eq!(
        scene.state("w2")["session"]["holds"][0]["agent"],
        json!("visitor:s-out")
    );

    let mut post_out_bg = post_tool(
        &outside,
        "s-out",
        "MultiEdit",
        json!({"file_path": target_file}),
    );
    post_out_bg["tool_use_id"] = json!("v-bg");
    scene.hook(&post_out_bg);
    assert!(!held(&scene, "w2"), "keys={:?}", hold_keys(&scene, "w2"));
    assert!(scene.agent_status("w2")["session"].is_null());
}

/// Holds are released BEFORE `aigit request enqueue`.
#[test]
fn hold_released_before_enqueue_on_commit_and_turn_end() {
    let scene = Scene::new("m02-release-order", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    let mut pre = base(&dir_a, "s1", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("t-commit");
    pre["tool_input"] = json!({"command": "git commit -am feat"});
    scene.hook(&pre);
    assert!(held(&scene, "a"));

    scene.write("a", "f.txt", "committed change\n");
    scene.git(&dir_a, &["add", "f.txt"]);
    scene.git(&dir_a, &["commit", "-qm", "feat: m02 order"]);

    let log_file = scene.root.join("aigit-order.log");
    let real_aigit = common::bin_dir().join("aigit");
    let wrapper = scene.root.join("wrap-aigit.sh");
    write_exec(
        &wrapper,
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            log_file.display(),
            real_aigit.display()
        ),
    );

    let mut post = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "git commit -am feat"}),
    );
    post["tool_use_id"] = json!("t-commit");
    post["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});

    let mut cmd = std::process::Command::new(crate::common::claude_bin());
    cmd.args(["hook", "PostToolUse"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &wrapper);
    let mut child = cmd.spawn().unwrap();
    common::write_stdin(&mut child, post.to_string().as_bytes(), false);
    assert!(child.wait_with_output().unwrap().status.success());

    let lines: Vec<String> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let rel_idx = lines
        .iter()
        .position(|l| l.contains("hold") && l.contains("--release"))
        .unwrap_or_else(|| panic!("expected hold --release in {lines:?}"));
    let enq_idx = lines
        .iter()
        .position(|l| l.contains("request"))
        .unwrap_or_else(|| panic!("expected request enqueue in {lines:?}"));
    assert!(rel_idx < enq_idx, "{lines:?}");
}

/// Foreground tool hold keys include `agent`.
#[test]
fn foreground_tool_keys_scoped_per_agent_prevent_collision() {
    let scene = Scene::new("m03-fg-agent", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    let mut main_pre = base(&dir_a, "s1", "PreToolUse");
    main_pre["tool_name"] = json!("Bash");
    main_pre["tool_use_id"] = json!("1");
    main_pre["tool_input"] = json!({"command": "sleep 10"});
    scene.hook(&main_pre);

    let mut sub_pre = base(&dir_a, "s1", "PreToolUse");
    sub_pre["agent_id"] = json!("sub-1");
    sub_pre["tool_name"] = json!("Bash");
    sub_pre["tool_use_id"] = json!("1");
    sub_pre["tool_input"] = json!({"command": "sleep 10"});
    scene.hook(&sub_pre);
    assert_eq!(hold_keys(&scene, "a").len(), 2);

    let mut sub_post = post_tool(&dir_a, "s1", "Bash", json!({"command": "sleep 10"}));
    sub_post["agent_id"] = json!("sub-1");
    sub_post["tool_use_id"] = json!("1");
    scene.hook(&sub_post);
    assert_eq!(hold_keys(&scene, "a").len(), 1);
}

/// A second session preserves the first hold until its independent expiry.
#[test]
fn background_survives_new_session_until_hold_timeout() {
    let scene = Scene::new("m03-bg-lifecycle", &["a"]);
    scene.config("aigit-agent.backgroundHold", "2");
    let dir = scene.dir("a");

    scene.session_start("a", "c1");
    let mut bg = post_tool(
        &dir,
        "c1",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    scene.session_start("a", "c2");
    assert!(held(&scene, "a"));

    let mut bg2 = post_tool(
        &dir,
        "c2",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg2["tool_response"] = json!({"backgroundTaskId": "bg2"});
    scene.hook(&bg2);
    assert!(held(&scene, "a"));
    wait_for("M-03: hold expires after 2s", || !held(&scene, "a"));
    wait_for("single expiry clears expired local hold on disk", || {
        scene.read("a", "c2");
        scene.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty)
    });
    assert!(scene.stop("a", "c2", Some(0), false).is_null());
}

/// Codex `Stop(host_bg=None)` hands over the todo at once and preserves the
/// confirmed bg hold until explicitly cleared; denied `PreToolUse(run_in_background)` clears on `PostToolBatch`.
#[test]
fn unknown_host_bg_keeps_confirmed_bg_and_denied_pretool_clears_pending() {
    let scene = Scene::new("m04-codex-bg", &["a"]);
    let dir = scene.dir("a");

    let mut bg = post_tool(
        &dir,
        "sc",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &bg)
            .status
            .success()
    );
    let told = scene.agent(
        &dir,
        &[
            "tell",
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "fix me",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

    let codex_stop = json!({
        "hook_event_name": "Stop",
        "session_id": "sc",
        "cwd": dir,
        "stop_hook_active": false
    });
    let out_stop = scene.host_hook("codex", "Stop", &codex_stop);
    assert!(out_stop.status.success(), "{out_stop:?}");
    assert!(
        String::from_utf8_lossy(&out_stop.stdout).contains("fix me"),
        "the model has stopped, so it takes the todo now: {out_stop:?}"
    );
    assert!(held(&scene, "a"));

    let codex_clear = json!({
        "hook_event_name": "Stop",
        "session_id": "sc",
        "cwd": dir,
        "stop_hook_active": false,
        "background_tasks": []
    });
    let out_clear = scene.host_hook("codex", "Stop", &codex_clear);
    assert!(out_clear.status.success(), "{out_clear:?}");
    assert!(!held(&scene, "a"));
    assert!(
        !String::from_utf8_lossy(&out_clear.stdout).contains("fix me"),
        "handed over once: {out_clear:?}"
    );

    scene.session_start("a", "claude-batch");
    let mut pre_bg = base(&dir, "claude-batch", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_use_id"] = json!("denied-1");
    pre_bg["tool_input"] = json!({"command": "sleep 100", "run_in_background": true});
    scene.hook(&pre_bg);
    scene.read("a", "claude-batch");
    assert!(held(&scene, "a"));
    scene.hook(&base(&dir, "claude-batch", "PostToolBatch"));
    assert!(!held(&scene, "a"));
}

/// Unsupported format is rejected and preserved; truncated current state rebuilds cleanly;
/// `backgroundHold` clamps to 86400s.
#[test]
fn unsupported_format_preserved_corrupt_rebuilt_and_background_hold_clamped() {
    let scene = Scene::new("m22-l07", &["a"]);
    scene.session_start("a", "s1");
    let state_path = scene.state_file("a");
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let future_fmt = aigit_agent::core::state::FORMAT + 1;
    let wrong_fmt = serde_json::to_vec(&json!({
        "format": future_fmt,
        "dir": dir_a,
        "recovered": false,
        "session": {
            "id": "s1",
            "host": "claude",
            "hook_seq": 2,
            "last_hook": 1
        }
    }))
    .unwrap();
    fs::write(&state_path, &wrong_fmt).unwrap();

    let path = scene.write("a", "src/lib.rs", "pub fn ok() {}\n");
    let out = scene.hook_raw(&post_tool(
        &scene.dir("a"),
        "s1",
        "Edit",
        json!({"file_path": path}),
    ));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&future_fmt.to_string()) && stderr.contains("已保留原文件"),
        "future format must error and preserve file: {stderr}"
    );
    assert_eq!(fs::read(&state_path).unwrap(), wrong_fmt);

    // Truncated JSON (power cut) still recovers cleanly with `recovered = true`.
    fs::write(&state_path, br#"{"format":12,"dir":"#).unwrap();
    scene.edit("a", "s1", "src/lib.rs", "pub fn ok() {}\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn ok() {}\n")
    );
    assert_eq!(scene.agent_status("a")["recovered"], true);

    scene.config("aigit-agent.backgroundHold", "999999999");
    let mut bg = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-clamp"});
    scene.hook(&bg);
    let list = scene.aigit(&scene.dir("a"), &["hold", "--list"]);
    let left = list["holds"][0]["left"].as_i64().expect("hold left");
    assert!(left <= 86400, "{list}");
}
