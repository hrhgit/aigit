//! Round 9 (`agentfix9`) regression tests for unified per-agent holds:
//! S-01, S-02, S-03, S-04, S-05, S-07, M-02, M-03, M-06, M-22, L-07.

mod common;

use common::{Scene, base, post_tool, write_exec};
use serde_json::json;
use std::fs;
use std::time::{Duration, Instant};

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

/// S-01: a stale `Stop` that enters `wait_confirmed` and wakes up after a new
/// session `s2` starts and acquires a background hold MUST NOT run a stale
/// `HoldPlan::apply()` that releases `s2`'s active hold.
#[test]
fn s01_stale_stop_after_wait_confirmed_does_not_release_new_session_hold() {
    let scene = Scene::new("s01-stale-stop", &["a"]);
    scene.config("aigit-agent.confirmWait", "2");
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let v1 = scene.version("a");
    // Tell a todo bound to v1, then edit to v2 so `wait_confirmed` has an unconfirmed todo.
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

    // Confirm a background hold in s1, then run s1 Codex Stop (host_bg = None),
    // which enters `wait_confirmed` while having scheduled releasing the bg hold.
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
        // New session `s2` starts and acquires its own background hold while `s1` sleeps.
        scene_ref.session_start("a", "s2");
        let mut bg2 = post_tool(
            &scene_ref.dir("a"),
            "s2",
            "Bash",
            json!({"command": "sleep 60", "run_in_background": true}),
        );
        bg2["tool_response"] = json!({"backgroundTaskId": "bg-s2"});
        scene_ref.hook(&bg2);
        assert!(held(scene_ref, "a"), "s2 background hold must be active");

        let out = stop_thread.join().unwrap();
        assert!(out.status.success(), "{out:?}");
    });

    assert!(
        held(&scene, "a"),
        "S-01: stale s1 Stop must not release s2's active kernel hold; keys={:?}",
        hold_keys(&scene, "a")
    );
}

/// S-02: late same-session `BeforeTool`, `AfterTool(background)`, and `TurnEnd(background)`
/// arriving after `SessionEnd` must NEVER acquire new foreground or background holds.
#[test]
fn s02_late_hooks_after_session_end_never_acquire_holds() {
    let scene = Scene::new("s02-late-after-end", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.session_end("a", "s1");
    assert!(!held(&scene, "a"));

    // Late PreToolUse(Bash)
    let mut pre = base(&dir_a, "s1", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("late-fg");
    pre["tool_input"] = json!({"command": "echo hi"});
    scene.hook(&pre);
    assert!(
        !held(&scene, "a"),
        "S-02: late PreToolUse after SessionEnd must not acquire fg hold: {:?}",
        hold_keys(&scene, "a")
    );

    // Late PostToolUse(Bash, run_in_background: true)
    let mut post_bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    post_bg["tool_use_id"] = json!("late-bg");
    post_bg["tool_response"] = json!({"backgroundTaskId": "bg-late"});
    scene.hook(&post_bg);
    assert!(
        !held(&scene, "a"),
        "S-02: late PostToolUse(bg) after SessionEnd must not acquire bg hold: {:?}",
        hold_keys(&scene, "a")
    );

    // Late Stop(background_tasks: [1])
    scene.stop("a", "s1", Some(1), false);
    assert!(
        !held(&scene, "a"),
        "S-02: late Stop(bg) after SessionEnd must not acquire bg hold: {:?}",
        hold_keys(&scene, "a")
    );
}

/// S-03: provisional background hold tracks `(agent, tool_id)` so a parallel
/// `Read` in the same step or a shared-dir subagent's `read_file` never drops
/// the parent's provisional hold.
#[test]
fn s03_provisional_bg_hold_survives_parallel_read_and_subagent_read() {
    // Part A: parallel Claude [PreToolUse(Bash bg, t-bg), PostToolUse(Read, t-read)].
    let scene = Scene::new("s03-parallel", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    let mut pre_bg = base(&dir_a, "s1", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_use_id"] = json!("t-bg");
    pre_bg["tool_input"] = json!({"command": "sleep 30", "run_in_background": true});
    scene.hook(&pre_bg);
    assert!(held(&scene, "a"), "provisional bg hold must be acquired");

    let mut post_read = post_tool(
        &dir_a,
        "s1",
        "Read",
        json!({"file_path": dir_a.join("f.txt")}),
    );
    post_read["tool_use_id"] = json!("t-read");
    scene.hook(&post_read);
    assert!(
        held(&scene, "a"),
        "S-03(a): parallel PostToolUse(Read) must not release t-bg provisional hold"
    );

    // Part B: agy root `PreToolUse(invoke_subagent)` followed by shared-dir child `PostToolUse(read_file)`.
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
    assert!(
        held(&scene2, "a"),
        "S-03(b): shared-dir subagent read_file must not drop root invoke_subagent provisional hold"
    );
}

/// S-04: cross-directory `apply_patch` from `cwd = w1` targeting `w2/g.txt` must
/// not leak a 600s foreground hold on `w1`, must protect `w2` during execution,
/// and must release `w2` at `PostToolUse` without polluting `w2`'s session state.
#[test]
fn s04_cross_dir_apply_patch_does_not_leak_cwd_hold_and_protects_target() {
    let scene = Scene::new("s04-cross-patch", &["w1", "w2"]);
    let w1 = scene.dir("w1");
    let w2 = scene.dir("w2");
    scene.session_start("w1", "s1");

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
    assert!(
        !held(&scene, "w1"),
        "S-04: cross-dir apply_patch should not wrongly hold source dir w1: {:?}",
        hold_keys(&scene, "w1")
    );
    assert!(
        held(&scene, "w2"),
        "S-04: cross-dir apply_patch should protect target dir w2 while running"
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
    assert!(
        !held(&scene, "w1"),
        "S-04: w1 must remain unheld after PostToolUse: {:?}",
        hold_keys(&scene, "w1")
    );
    assert!(
        !held(&scene, "w2"),
        "S-04: w2 hold must be released after PostToolUse: {:?}",
        hold_keys(&scene, "w2")
    );
    assert!(
        scene.agent_status("w2")["session"].is_null(),
        "S-04: visitor write must not overwrite w2's session state"
    );
}

/// Round 12 II.1: single shared expiry — `backgroundHold = 0` releases any
/// existing background hold (does not keep local-only state), and a short
/// `backgroundHold` expires both kernel hold and local state together.
#[test]
fn s07_single_expiry_zero_releases_and_short_ttl_expires_both() {
    // Part 1: backgroundHold = 0 releases an existing hold instead of keeping local state.
    let scene = Scene::new("s07-zero", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    let mut bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-0"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    scene.config("aigit-agent.backgroundHold", "0");
    scene.hook(&bg);
    assert!(
        !held(&scene, "a"),
        "backgroundHold=0 must release kernel hold"
    );
    assert!(
        scene.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "backgroundHold=0 must also clear local hold: {}",
        scene.state("a")
    );

    // Part 2: short backgroundHold = 2 expires BOTH kernel hold and local hold together.
    let scene2 = Scene::new("s07-short-ttl", &["a"]);
    scene2.config("aigit-agent.backgroundHold", "2");
    let dir2 = scene2.dir("a");
    scene2.session_start("a", "s1");
    let mut bg2 = post_tool(
        &dir2,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg2["tool_response"] = json!({"backgroundTaskId": "bg-ttl"});
    scene2.hook(&bg2);
    assert!(held(&scene2, "a"));
    let start = Instant::now();
    while held(&scene2, "a") && start.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!held(&scene2, "a"), "kernel hold must expire after 2s");
    // Wait past 1s grace so `Hold::is_live(at)` drops local hold too.
    let start2 = Instant::now();
    while start2.elapsed() < Duration::from_secs(4) {
        scene2.read("a", "s1");
        if scene2.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        scene2.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "expired hold must be cleared locally too: {}",
        scene2.state("a")
    );
}

/// M-02: foreground/background holds are released BEFORE `aigit request enqueue`
/// so `spread()` does not skip catching up the landing directory itself.
#[test]
fn m02_hold_released_before_enqueue_on_commit_and_turn_end() {
    let scene = Scene::new("m02-release-order", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    // PreToolUse(Bash) acquires foreground hold.
    let mut pre = base(&dir_a, "s1", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("t-commit");
    pre["tool_input"] = json!({"command": "git commit -am feat"});
    scene.hook(&pre);
    assert!(held(&scene, "a"));

    // Make a real git commit on branch, then wrap `aigit` to log invocation order.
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
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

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
    assert!(
        rel_idx < enq_idx,
        "M-02: hold --release (idx {rel_idx}) must run before request enqueue (idx {enq_idx}): {lines:?}"
    );
}

/// M-03: foreground tool hold keys include `agent`, so main and a subagent using
/// the same short `tool_use_id` (or missing id) never delete each other's holds.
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

    assert_eq!(
        hold_keys(&scene, "a").len(),
        2,
        "M-03: main and sub-1 with same tool_use_id='1' must get distinct keys: {:?}",
        hold_keys(&scene, "a")
    );

    // sub-1 finishes tool_use_id="1": main's hold must survive!
    let mut sub_post = post_tool(&dir_a, "s1", "Bash", json!({"command": "sleep 10"}));
    sub_post["agent_id"] = json!("sub-1");
    sub_post["tool_use_id"] = json!("1");
    scene.hook(&sub_post);
    assert_eq!(
        hold_keys(&scene, "a").len(),
        1,
        "M-03: sub-1 finishing id='1' must not release main's fg hold: {:?}",
        hold_keys(&scene, "a")
    );
}

/// M-22 & L-07: format 5 legacy state with `session.background = {"since": 1}`
/// (no `until`) is cleanly rebuilt on format upgrade (recovered=true) and never
/// blocks Signal 4; `backgroundHold` is clamped to a sane upper bound (86400s).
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

    // Edit src/lib.rs then end turn: legacy 1970 lease must NOT block landing.
    scene.edit("a", "s1", "src/lib.rs", "pub fn ok() {}\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn ok() {}\n"),
        "M-22: legacy format 5 background(since=1) must not block TurnEnd landing"
    );
    assert_eq!(
        scene.agent_status("a")["recovered"],
        true,
        "M-22: format 5 state must be marked recovered after upgrade"
    );

    // L-07: absurd backgroundHold value is clamped to 86400s in real kernel hold.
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
    assert!(
        left <= 86400,
        "L-07: backgroundHold must be clamped to <= 86400s, got {list}"
    );
}
