//! Unified turn-end hold release table (`turn::decide_turn`) covering Lead vs
//! Helper, `host_bg` (`Some(true)`/`Some(false)`/`None`), subtree confirmed
//! background holds, host-agnostic dsh/Claude/Codex parity, and pre-enqueue
//! release ordering (coherence audit #02 items #2–#5, S-05, M-06).

use crate::common;

use common::{Scene, Sub, base, hold_keys, kernel_holds as held, post_tool};
use serde_json::json;

/// S-05(1)(2): shared-dir subagent releases its own bg hold on `SubagentStop(bg: false)`
/// and keeps bg hold on agy `Stop(fullyIdle: false)`.
#[test]
fn shared_dir_subagent_bg_lifecycle() {
    let scene = Scene::new("s05-sub-bg", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    let mut sub_bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 10", "run_in_background": true}),
    );
    sub_bg["agent_id"] = json!("sub-1");
    sub_bg["agent_type"] = json!("worker");
    sub_bg["tool_response"] = json!({"backgroundTaskId": "bg-sub"});
    scene.hook(&sub_bg);
    assert!(held(&scene, "a"));

    let mut sub_stop = base(&dir_a, "s1", "SubagentStop");
    sub_stop["agent_id"] = json!("sub-1");
    sub_stop["agent_type"] = json!("worker");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    scene.hook(&sub_stop);
    assert!(
        !held(&scene, "a"),
        "shared-dir subagent SubagentStop(bg:false) must release its own bg hold: {:?}",
        hold_keys(&scene, "a")
    );

    common::wake::agy_session_start(&scene, "a", "s1");
    let pre_agy_sub = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "sub-agy",
        "rootConversationId": "s1",
        "cwd": dir_a,
        "toolCall": {"id": "c-sub", "name": "run_command", "args": {"CommandLine": "cargo test"}}
    });
    assert!(
        scene
            .host_hook("agy", "PreToolUse", &pre_agy_sub)
            .status
            .success()
    );
    assert!(held(&scene, "a"));
    let stop_agy_sub = json!({
        "hookEventName": "Stop",
        "conversationId": "sub-agy",
        "rootConversationId": "s1",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    assert!(
        scene
            .host_hook("agy", "Stop", &stop_agy_sub)
            .status
            .success()
    );
    assert!(
        held(&scene, "a"),
        "agy shared-dir subagent Stop(fullyIdle:false) must keep bg hold: {:?}",
        hold_keys(&scene, "a")
    );
}

/// S-05(3): two sibling standalone subagents in one worktree do not release each
/// other's holds or land the other's half-done WIP when the first finishes.
#[test]
fn sibling_standalone_subagent_isolation() {
    let scene = Scene::new("s05-siblings", &["w"]);
    let dir_w = scene.dir("w");
    let pre_b = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "worker-B",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "toolCall": {"id": "cb1", "name": "run_command", "args": {"CommandLine": "cargo test"}}
    });
    assert!(
        scene
            .host_hook("agy", "PreToolUse", &pre_b)
            .status
            .success()
    );
    scene.write("w", "g.txt", "worker B half-done WIP\n");
    let edit_b = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "worker-B",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "error": "",
        "result": "ok",
        "toolCall": {"id": "cb2", "name": "write_file", "args": {"Path": dir_w.join("g.txt")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &edit_b)
            .status
            .success()
    );
    let stop_a = json!({
        "hookEventName": "Stop",
        "conversationId": "worker-A",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop_a).status.success());
    assert!(
        held(&scene, "w"),
        "worker-A ending must not clear worker-B's active hold"
    );
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("g\n"),
        "worker-A ending must not land worker-B's half-done WIP"
    );
}

/// Scoped M-06: Codex unidentified fg hold is reclaimed on next unrelated tool,
/// while an identified Codex `Bash` hold is preserved until matching completion;
/// `Interrupt` still drains strictly-foreground subagent holds.
#[test]
fn codex_denied_fg_hold_reclaimed_and_failed_turn_end_drains_subagent_fg() {
    let scene = Scene::new("m06-codex-fg", &["a"]);
    let dir_a = scene.dir("a");
    let send = |ev: &str, body: serde_json::Value| {
        assert!(scene.host_hook("codex", ev, &body).status.success());
    };

    // 1. Unidentified Codex PreToolUse + identified Codex PreToolUse (`t1`).
    send(
        "PreToolUse",
        json!({
            "hook_event_name": "PreToolUse", "session_id": "sc", "cwd": dir_a,
            "tool_name": "Bash", "tool_input": {"command": "rm -rf /tmp/x"}
        }),
    );
    send(
        "PreToolUse",
        json!({
            "hook_event_name": "PreToolUse", "session_id": "sc", "cwd": dir_a,
            "tool_name": "Bash", "tool_use_id": "t1", "tool_input": {"command": "sleep 5"}
        }),
    );
    assert_eq!(hold_keys(&scene, "a").len(), 2);

    // Unrelated read_file reclaims ONLY the unidentified hold, never `t1`.
    send(
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse", "session_id": "sc", "cwd": dir_a,
            "tool_name": "read_file", "tool_use_id": "t2",
            "tool_input": {"file_path": dir_a.join("f.txt")}, "tool_response": {"ok": true}
        }),
    );
    assert_eq!(hold_keys(&scene, "a").len(), 1);

    send(
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse", "session_id": "sc", "cwd": dir_a,
            "tool_name": "Bash", "tool_use_id": "t1",
            "tool_input": {"command": "sleep 5"}, "tool_response": "done\n"
        }),
    );
    assert!(!held(&scene, "a"));

    let mut sub_pre = base(&dir_a, "sc", "PreToolUse");
    sub_pre["agent_id"] = json!("sub-m06");
    sub_pre["tool_name"] = json!("Bash");
    sub_pre["tool_use_id"] = json!("tsub");
    sub_pre["tool_input"] = json!({"command": "cargo test", "run_in_background": false});
    send("PreToolUse", sub_pre);
    assert!(held(&scene, "a"));

    send(
        "Interrupt",
        json!({"hook_event_name": "Interrupt", "session_id": "sc", "cwd": dir_a}),
    );
    assert!(
        !held(&scene, "a"),
        "Interrupt must drain leftover subagent foreground holds: {:?}",
        hold_keys(&scene, "a")
    );
}

/// #02-2: when a subagent holds a confirmed background hold and main stops with
/// `host_bg == None` (Codex / omitted `background_tasks`), main stays busy and
/// KEEPS the confirmed background hold intact; that task is still open, so the
/// turn end does not land until the host reports no background work.
#[test]
fn main_stop_unknown_bg_with_subagent_confirmed_bg_keeps_hold_and_waits() {
    let scene = Scene::new("c02-2-sub-bg-none", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn wip() {}\n");

    let mut sub_bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    sub_bg["agent_id"] = json!("sub-bg");
    sub_bg["tool_response"] = json!({"backgroundTaskId": "bg-child"});
    scene.hook(&sub_bg);
    assert!(held(&scene, "a"));

    let mut stop_unknown = base(&dir_a, "s1", "Stop");
    stop_unknown["stop_hook_active"] = json!(false);
    let out = scene.hook_raw(&stop_unknown);
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"));
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() {}\n"),
        "an open background task keeps the turn end from landing"
    );
    assert!(
        held(&scene, "a"),
        "#02-2: host_bg=None must keep confirmed subtree bg hold intact"
    );
    assert!(scene.agent_status("a")["idle"].is_null());

    // Once host explicitly reports `background_tasks: []` (`host_bg == Some(false)`),
    // the entire subtree's holds are released.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(!held(&scene, "a"));
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn wip() {}\n")
    );
}

/// #02-3: when host explicitly reports `host_bg == Some(false)` even with
/// `outcome == Unknown` (`Unverified`), ALL holds of the actor and its
/// descendants (including a leftover subagent bg hold) are released.
#[test]
fn host_bg_false_with_unknown_outcome_releases_subtree_holds() {
    let scene = Scene::new("c02-3-unknown-outcome", &["a"]);
    let dir_a = scene.dir("a");
    assert!(
        scene
            .host_hook(
                "dsh",
                "agent/created",
                &json!({
                    "hook":"agent/created", "session_id":"sd", "cwd":dir_a
                })
            )
            .status
            .success()
    );
    let sub_bg = json!({
        "hook":"tools/post-execute", "dsh_event":"tools/post-execute", "session_id":"sub-orphan", "cwd":dir_a,
        "subagent":{"id":"sub-orphan", "parent_is_root":true, "root_session":"sd"},
        "tool_name":"bash", "tool_input":{"command":"sleep 60", "run_in_background":true},
        "tool_result":{"is_error":false,"value":{"kind":"background","jobId":"bg-orphan"}}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &sub_bg)
            .status
            .success()
    );
    assert!(held(&scene, "a"));

    // dsh turn-end with unknown stop_reason (outcome = Unknown, Unverified)
    // but explicit active_jobs = 0, active_subagents = 0 -> host_bg = Some(false).
    let dsh_stop = json!({
        "hook": "turn/end",
        "dsh_event": "turn/end",
        "session_id": "sd",
        "cwd": dir_a,
        "stop_reason": null,
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": false
    });
    assert!(
        scene
            .host_hook("dsh", "turn/end", &dsh_stop)
            .status
            .success()
    );
    assert!(
        !held(&scene, "a"),
        "#02-3: host_bg=Some(false) with outcome=Unknown must release descendant bg hold: {:?}",
        hold_keys(&scene, "a")
    );
}

#[test]
fn dsh_standalone_subagent_end_follows_host_bg_uniformly() {
    let scene = Scene::new("dsh-sub-host-bg", &["d"]);
    let dir_d = scene.dir("d");

    let dsh_bg = json!({
        "hook": "tools/post-execute",
        "dsh_event": "tools/post-execute",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "tool_name": "bash",
        "tool_input": {"command": "sleep 30", "run_in_background": true},
        "tool_result": {"is_error": false, "value": {"kind": "background", "jobId": "j1"}}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &dsh_bg)
            .status
            .success()
    );
    scene.write("d", "src/lib.rs", "pub fn from_dsh() {}\n");
    let dsh_edit = json!({
        "hook": "tools/post-execute",
        "dsh_event": "tools/post-execute",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "tool_name": "edit",
        "tool_input": {"file_path": dir_d.join("src/lib.rs")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &dsh_edit)
            .status
            .success()
    );

    // `active_jobs: null, active_subagents: null` -> `host_bg == None` -> keeps bg hold,
    // so the task stays open and nothing lands, and does NOT mark `session_ended`!
    let dsh_end_null = json!({
        "hook": "subagent/end",
        "dsh_event": "subagent/end",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "origin": "subagent",
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "stop_reason": "completed",
        "active_jobs": null,
        "active_subagents": null,
        "continued": false
    });
    let out_null = scene.host_hook("dsh", "subagent/end", &dsh_end_null);
    assert!(out_null.status.success(), "{out_null:?}");
    assert!(!String::from_utf8_lossy(&out_null.stderr).contains("后台命令还在跑"));
    assert!(
        held(&scene, "d"),
        "#02-4: dsh host_bg=None must keep bg hold"
    );
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() {}\n")
    );
    assert!(scene.agent_status("d")["session_ended"].is_null());

    // `active_jobs: 0, active_subagents: 0` -> `host_bg == Some(false)` -> releases, marks ended!
    let mut dsh_end_zero = dsh_end_null;
    dsh_end_zero["active_jobs"] = json!(0);
    dsh_end_zero["active_subagents"] = json!(0);
    assert!(
        scene
            .host_hook("dsh", "subagent/end", &dsh_end_zero)
            .status
            .success()
    );
    assert!(!held(&scene, "d"));
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_dsh() {}\n")
    );
    assert!(scene.agent_status("d")["session_ended"].is_u64());
}

#[test]
fn claude_standalone_subagent_end_follows_host_bg_uniformly() {
    let scene = Scene::new("claude-sub-host-bg", &["c"]);
    let dir_c = scene.dir("c");

    let mut claude_bg = post_tool(
        &dir_c,
        "s-root",
        "Bash",
        json!({"command": "sleep 30", "run_in_background": true}),
    );
    claude_bg["agent_id"] = json!("cl-sub");
    claude_bg["tool_response"] = json!({"backgroundTaskId": "bg-cl"});
    scene.hook(&claude_bg);
    let f_c = scene.write("c", "g.txt", "from claude sub\n");
    let mut claude_edit = post_tool(&dir_c, "s-root", "Write", json!({"file_path": f_c}));
    claude_edit["agent_id"] = json!("cl-sub");
    scene.hook(&claude_edit);

    let mut claude_stop_none = base(&dir_c, "s-root", "SubagentStop");
    claude_stop_none["agent_id"] = json!("cl-sub");
    claude_stop_none["stop_hook_active"] = json!(false);
    let out_cl_none = scene.hook_raw(&claude_stop_none);
    assert!(out_cl_none.status.success(), "{out_cl_none:?}");
    assert!(
        held(&scene, "c"),
        "#02-4: Claude host_bg=None must keep bg hold"
    );
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g\n"));
    assert!(scene.agent_status("c")["session_ended"].is_null());

    claude_stop_none["background_tasks"] = json!([]);
    assert!(scene.hook(&claude_stop_none).is_null());
    assert!(!held(&scene, "c"));
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("from claude sub\n"));
    assert!(scene.agent_status("c")["session_ended"].is_u64());
}

/// #02-5: a standalone subagent with a descendant holding a background hold releases
/// that descendant's hold BEFORE `enqueue` (verified inside `pre-land`, while the
/// landing request is running!).
#[test]
fn standalone_subagent_releases_descendant_holds_before_enqueue() {
    let scene = Scene::new("c02-5-pre-enqueue", &["a"]);
    let dir_a = scene.dir("a");
    let hold_check_file = scene.root.join("holds-at-pre-land.txt");
    let bin = common::bin_dir().join("aigit");
    scene.pre_land(&format!(
        "'{}' -C '{}' hold --list --json > '{}' 2>&1 || true\nexit 0",
        bin.display(),
        dir_a.display(),
        hold_check_file.display()
    ));

    // Lead standalone subagent `lead-1` spawns child `child-1` which acquires a bg hold.
    let lead = Sub {
        id: "lead-1",
        parent: None,
    };
    let child = Sub {
        id: "child-1",
        parent: Some("lead-1"),
    };
    scene.sub_edit("a", "s-root", lead, "src/lib.rs", "pub fn lead() {}\n");

    let mut child_bg = post_tool(
        &dir_a,
        "s-root",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    child_bg["tool_response"] = json!({"backgroundTaskId": "bg-grandchild"});
    let child_bg = scene.sent_by(child_bg, child);
    scene.hook(&child_bg);
    assert!(held(&scene, "a"));

    let mut lead_stop = base(&dir_a, "s-root", "SubagentStop");
    lead_stop["stop_hook_active"] = json!(false);
    lead_stop["background_tasks"] = json!([]);
    let lead_stop = scene.sent_by(lead_stop, lead);
    assert!(scene.hook(&lead_stop).is_null());

    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn lead() {}\n")
    );
    let recorded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hold_check_file).unwrap()).unwrap();
    assert_eq!(
        recorded["held"], false,
        "#02-5: descendant hold must already be released BEFORE enqueue/pre-land: {recorded}"
    );
}

#[test]
fn main_turn_end_releases_holds_before_waiting_for_landing() {
    let scene = Scene::new("turn-end-hold-order", &["a", "b"]);
    let dir_a = scene.dir("a");
    let hold_check_file = scene.root.join("main-holds-at-pre-land.txt");
    let bin = common::bin_dir().join("aigit");
    scene.pre_land(&format!(
        "if [ ! -e '{}' ]; then '{}' -C '{}' hold --list --json > '{}' 2>&1 || true; fi\nexit 0",
        hold_check_file.display(),
        bin.display(),
        dir_a.display(),
        hold_check_file.display()
    ));

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn main_turn() {}\n");
    // Acquire both a foreground tool hold and a confirmed background hold during the turn.
    let mut pre = base(&dir_a, "sa", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("fg-1");
    pre["tool_input"] = json!({"command": "cargo check"});
    scene.hook(&pre);
    let mut bg = post_tool(
        &dir_a,
        "sa",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    // Turn ends with no background tasks left: holds must be released BEFORE publish/enqueue/wait.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn main_turn() {}\n")
    );
    let recorded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hold_check_file).unwrap()).unwrap();
    assert_eq!(
        recorded["held"], false,
        "turn holds must already be released before waiting for landing: {recorded}"
    );
}
