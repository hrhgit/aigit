//! Hold concurrency, session boundaries, per-agent isolation, visitor holds,
//! release ordering, and legacy recovery tests (`#02` #6–9).

mod common;

use common::{Scene, base, post_tool, wait_for, write_exec};
use serde_json::json;
use std::fs;
use std::time::Duration;

fn hold_keys(scene: &Scene, dir: &str) -> Vec<String> {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["key"].as_str().map(str::to_string))
        .collect()
}

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

/// S-01: a stale `Stop` that wakes up after a new session `s2` acquires a
/// background hold must not release `s2`'s active hold.
#[test]
fn s01_stale_stop_after_wait_confirmed_does_not_release_new_session_hold() {
    let scene = Scene::new("s01-stale-stop", &["a"]);
    scene.config("aigit-agent.confirmWait", "2");
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let v1 = scene.version("a");
    let told = scene.agent(
        &dir_a,
        &[
            "tell",
            "--key",
            "k1",
            "--todo",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--text",
            "fix v1",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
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
    let scene_ref = &scene;
    std::thread::scope(|scope| {
        let stop_thread = scope.spawn(|| scene_ref.host_hook("codex", "Stop", &stop_s1));
        std::thread::sleep(Duration::from_millis(500));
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
        "S-01: stale s1 Stop must not release s2's active kernel hold; keys={:?}",
        hold_keys(&scene, "a")
    );
}

/// S-02: late same-session hooks arriving after `SessionEnd` never acquire holds.
#[test]
fn s02_late_hooks_after_session_end_never_acquire_holds() {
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

/// S-03: provisional background hold tracks `(agent, tool_id)` so a parallel
/// `Read` or shared-dir subagent `read_file` never drops the parent's hold.
#[test]
fn s03_provisional_bg_hold_survives_parallel_read_and_subagent_read() {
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

/// II.8 & S-04: unified visitor holds cover (a) cross-directory `apply_patch`,
/// (b) outside-repo `cwd` visitor foreground holds, and (c) visitor background
/// holds recorded in target `DirState` under `"visitor:..."` and released on
/// `AfterTool` by `tool_id` without polluting target session state.
#[test]
fn unified_visitor_holds_cover_cross_dir_outside_repo_and_background() {
    let scene = Scene::new("visitor-holds", &["w1", "w2"]);
    let w1 = scene.dir("w1");
    let w2 = scene.dir("w2");
    let outside = scene.root.join("outside-cwd");
    fs::create_dir_all(&outside).unwrap();
    scene.session_start("w1", "s1");

    // (a) Cross-dir apply_patch from w1 targeting w2/g.txt holds w2, not w1.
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

    // (b) Outside-repo cwd visitor foreground & background holds record in w2 DirState
    //     and release uniformly by `tool_id` on AfterTool.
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
    assert!(
        !held(&scene, "w2"),
        "AfterTool must release visitor background hold by tool_id: {:?}",
        hold_keys(&scene, "w2")
    );
    assert!(scene.agent_status("w2")["session"].is_null());
}

/// M-02: holds are released BEFORE `aigit request enqueue`.
#[test]
fn m02_hold_released_before_enqueue_on_commit_and_turn_end() {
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

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", "PostToolUse"])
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

/// M-03 (per-agent scoping): foreground tool hold keys include `agent`.
#[test]
fn m03_foreground_tool_keys_scoped_per_agent_prevent_collision() {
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

/// M-03 (session switch): switching sessions without `SessionEnd` releases `hold`,
/// and TTL expiry drops both kernel and disk holds.
#[test]
fn m03_background_cleared_on_session_switch_and_hold_timeout() {
    let scene = Scene::new("m03-bg-lifecycle", &["a"]);
    scene.config("aigit-agent.backgroundHold", "2");
    let dir = scene.dir("a");

    let start1 = json!({"hookEventName": "SessionStart", "conversationId": "c1", "rootConversationId": "c1", "cwd": dir});
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start1)
            .status
            .success()
    );
    let mut bg = post_tool(
        &dir,
        "c1",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    let start2 = json!({"hookEventName": "SessionStart", "conversationId": "c2", "rootConversationId": "c2", "cwd": dir});
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start2)
            .status
            .success()
    );
    wait_for("M-03: hold released on session switch", || {
        !held(&scene, "a")
    });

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

/// M-04: Codex `Stop(host_bg=None)` preserves confirmed bg hold until explicitly
/// cleared; denied `PreToolUse(run_in_background)` clears on `PostToolBatch`.
#[test]
fn m04_unknown_host_bg_keeps_confirmed_bg_and_denied_pretool_clears_provisional() {
    let scene = Scene::new("m04-codex-bg", &["a"]);
    let dir = scene.dir("a");

    let mut bg = post_tool(
        &dir,
        "sc",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);
    let told = scene.agent(&dir, &["tell", "--key", "k", "--todo", "--text", "fix me"]);
    assert_eq!(told["ok"], true, "{told}");

    let codex_stop = json!({
        "hook_event_name": "Stop",
        "session_id": "sc",
        "cwd": dir,
        "stop_hook_active": false
    });
    assert!(
        scene
            .host_hook("codex", "Stop", &codex_stop)
            .status
            .success()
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
    assert!(String::from_utf8_lossy(&out_clear.stdout).contains("fix me"));

    let mut pre_bg = base(&dir, "sc", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_use_id"] = json!("denied-1");
    pre_bg["tool_input"] = json!({"command": "sleep 100", "run_in_background": true});
    scene.hook(&pre_bg);
    scene.read("a", "sc");
    assert!(held(&scene, "a"));
    scene.hook(&base(&dir, "sc", "PostToolBatch"));
    assert!(!held(&scene, "a"));
}

/// M-22 & L-07: format 5 legacy state rebuilds cleanly; `backgroundHold` clamps to 86400s.
#[test]
fn m22_l07_legacy_format5_rebuilt_and_background_hold_clamped() {
    let scene = Scene::new("m22-l07", &["a"]);
    scene.session_start("a", "s1");
    let state_path = scene.state_file("a");
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let legacy_f5 = json!({
        "format": 5,
        "dir": dir_a,
        "recovered": false,
        "session": {
            "id": "s1",
            "host": "claude",
            "hook_seq": 2,
            "last_hook": 1,
            "background": {"since": 1}
        }
    });
    fs::write(&state_path, serde_json::to_vec(&legacy_f5).unwrap()).unwrap();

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
