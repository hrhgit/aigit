//! Host-neutral task hold isolation:
//! - per-source expiry in `HoldKind::Background` (new tasks never extend older
//!   unclosed sources endlessly);
//! - `Moment::TaskUpdate` selective finish & refresh without touching siblings;
//! - scoped M-06 reclaim (reclaims only unidentified foreground holds on
//!   `!before_model` hosts) and reliable-identity promotion target.

use crate::common;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, Moment, NoResolvers, Reply, ReplyCapabilities,
    TaskState, Tool, TurnEnd, TurnOutcome, WakeWitness,
};
use common::{Scene, hold_keys, kernel_holds as held, post_tool};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

fn hold_tool_ids(scene: &Scene, dir: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for h in scene.state(dir)["session"]["holds"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let kind = &h["kind"];
        if let Some(id) = kind["tool_id"].as_str() {
            ids.push(id.to_string());
        } else if let Some(sources) = kind["sources"].as_object() {
            ids.extend(sources.keys().cloned());
        } else {
            ids.push("<none>".to_string());
        }
    }
    ids.sort();
    ids
}

fn mock_input(
    moment: Moment,
    cwd: PathBuf,
    session: &str,
    before_model: bool,
    foreground_hold: bool,
    tool: Option<Tool>,
) -> HookInput {
    HookInput {
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: "mock-fifth".into(),
            moment,
            hook_name: "mock".into(),
            session: Some(session.into()),
            subagent: None,
            cwd: Some(cwd),
            tool,
            prompt: None,
            turn_end: None,
            raw: Value::Null,
        },
        session_source: None,
        replies: ReplyCapabilities::default(),
        before_model,
        foreground_hold,
        background_cwd_unknown: false,
        command_origin: None,
        wake_witness: WakeWitness::Keep,
    }
}

fn make_tool(name: &str, id: Option<&str>, bg: Option<bool>, task_id: Option<&str>) -> Tool {
    Tool {
        name: name.into(),
        id: id.map(str::to_string),
        writes: None,
        whole_file_writes: vec![],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: (name == "shell").then(|| "sleep 5".into()),
        ok: None,
        background: bg,
        task_id: task_id.map(str::to_string),
    }
}

#[test]
fn background_sources_expire_independently_without_endless_extension() {
    let scene = Scene::new("bg-per-source-expiry", &["a"]);
    scene.config("aigit-agent.backgroundHold", "3");
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    let mut bg1 = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg1["tool_use_id"] = json!("bg-1");
    bg1["tool_response"] = json!({"backgroundTaskId": "task-1"});
    scene.hook(&bg1);
    assert!(held(&scene, "a"));

    // Wait 2.5s, launch bg-2 (pushes shared kernel hold to ~t+5.5), wait 2.0s
    // (~t+4.5: bg-1's 3s TTL + 1s grace has elapsed while bg-2 is still live),
    // then finish bg-2: expired bg-1 must be pruned and kernel hold released.
    std::thread::sleep(Duration::from_millis(2500));
    let mut bg2 = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg2["tool_use_id"] = json!("bg-2");
    bg2["tool_response"] = json!({"backgroundTaskId": "task-2"});
    scene.hook(&bg2);
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["bg-1", "bg-2"]);

    std::thread::sleep(Duration::from_millis(2000));
    let mut done2 = post_tool(&dir_a, "s1", "Bash", json!({"command": "sleep 60"}));
    done2["tool_use_id"] = json!("bg-2");
    done2["tool_response"] = json!({"stdout": "ok", "interrupted": false});
    scene.hook(&done2);

    assert!(
        !held(&scene, "a"),
        "expired bg-1 must not be kept alive endlessly by bg-2: state={}",
        scene.state("a")
    );
}

#[test]
fn task_update_isolates_retained_async_tasks_and_selectively_refreshes() {
    let scene = Scene::new("task-update-fg-isolate", &["a"]);
    scene.config("aigit-agent.backgroundHold", "30");
    let a = scene.dir("a");
    for (call_id, task_id) in [("c1", "task-1"), ("c2", "task-2")] {
        let pre = mock_input(
            Moment::BeforeTool,
            a.clone(),
            "s-task",
            false,
            true,
            Some(make_tool("shell", Some(call_id), None, Some(task_id))),
        );
        assert_eq!(common::replay::input(&pre, &NoResolvers), Reply::Nothing);
    }
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["c1", "c2"]);

    // Selective Running refresh for task-1 updates only c1, not c2.
    let c2_before = scene.state("a")["session"]["holds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"]["tool_id"] == "c2")
        .unwrap()["until"]
        .as_u64()
        .unwrap();
    let run_t1 = mock_input(
        Moment::TaskUpdate {
            task_id: Some("task-1".into()),
            state: TaskState::Running,
        },
        a.clone(),
        "s-task",
        false,
        false,
        None,
    );
    assert_eq!(common::replay::input(&run_t1, &NoResolvers), Reply::Nothing);
    let c2_after = scene.state("a")["session"]["holds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"]["tool_id"] == "c2")
        .unwrap()["until"]
        .as_u64()
        .unwrap();
    assert_eq!(
        c2_after, c2_before,
        "refreshing task-1 must not change task-2"
    );

    // Finishing task-1 releases only c1 and preserves c2.
    let done_t1 = mock_input(
        Moment::TaskUpdate {
            task_id: Some("task-1".into()),
            state: TaskState::Finished,
        },
        a.clone(),
        "s-task",
        false,
        false,
        None,
    );
    assert_eq!(
        common::replay::input(&done_t1, &NoResolvers),
        Reply::Nothing
    );
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["c2"]);

    let done_t2 = mock_input(
        Moment::TaskUpdate {
            task_id: Some("task-2".into()),
            state: TaskState::Finished,
        },
        a,
        "s-task",
        false,
        false,
        None,
    );
    assert_eq!(
        common::replay::input(&done_t2, &NoResolvers),
        Reply::Nothing
    );
    assert!(!held(&scene, "a"));
}

#[test]
fn m06_reclaims_only_unidentified_holds_and_excludes_them_from_promotion() {
    let scene = Scene::new("m06-scoped-identity", &["a"]);
    let a = scene.dir("a");

    // Codex (`before_model: false`): identified async Bash + unidentified Bash.
    scene.host_reply("codex", &common::base(&a, "s-m06", "SessionStart"));
    for payload in [
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-m06",
            "cwd": a,
            "tool_name": "Bash",
            "tool_use_id": "keep-1",
            "tool_input": {"command": "sleep 10"}
        }),
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-m06",
            "cwd": a,
            "tool_name": "Bash",
            "tool_input": {"command": "denied without id"}
        }),
    ] {
        assert!(
            scene
                .host_hook("codex", "PreToolUse", &payload)
                .status
                .success()
        );
    }
    assert_eq!(hold_keys(&scene, "a").len(), 2);

    // Unrelated read_file reclaims ONLY the unidentified hold, never `keep-1`.
    let read_post = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "s-m06",
        "cwd": a,
        "tool_name": "read_file",
        "tool_use_id": "read-2",
        "tool_input": {"file_path": a.join("f.txt")},
        "tool_response": "one\n"
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &read_post)
            .status
            .success()
    );
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["keep-1"]);
    assert_eq!(hold_keys(&scene, "a").len(), 1);

    // An unverified Stop must still preserve the identified shell call.
    scene.host_reply("codex", &common::base(&a, "s-m06", "Stop"));
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["keep-1"]);
}

#[test]
fn m06_identified_foreground_hold_survives_reads_and_drains_on_unverified_stop() {
    // The mock host must own all three calls, including the async shell.
    let scene = Scene::new("m06-scoped-mock", &["a"]);
    let a = scene.dir("a");
    for tool in [
        make_tool("shell", Some("keep-1"), None, None),
        make_tool("patch", Some("p-1"), Some(false), None),
        make_tool("patch", None, Some(false), None),
    ] {
        let pre = mock_input(
            Moment::BeforeTool,
            a.clone(),
            "s-m06",
            false,
            true,
            Some(tool),
        );
        assert_eq!(common::replay::input(&pre, &NoResolvers), Reply::Nothing);
    }
    assert_eq!(hold_keys(&scene, "a").len(), 3);

    let after_read = mock_input(
        Moment::AfterTool,
        a.clone(),
        "s-m06",
        false,
        false,
        Some(make_tool("read", Some("r-3"), Some(false), None)),
    );
    assert_eq!(
        common::replay::input(&after_read, &NoResolvers),
        Reply::Nothing
    );
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["keep-1", "p-1"]);

    let mut stop_unverified = mock_input(Moment::TurnEnd, a.clone(), "s-m06", false, false, None);
    stop_unverified.event.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: None,
        can_continue: true,
        reply: None,
        continued: false,
    });
    assert_eq!(
        common::replay::input(&stop_unverified, &NoResolvers),
        Reply::Nothing
    );
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["keep-1"]);
}

#[test]
fn promotion_target_excludes_unidentified_async_holds_and_promotes_identified() {
    let scene = Scene::new("promotion-target-identity", &["a"]);
    let a = scene.dir("a");

    for id in [Some("keep-1"), None] {
        let pre = mock_input(
            Moment::BeforeTool,
            a.clone(),
            "s-prom",
            true,
            true,
            Some(make_tool("shell", id, None, None)),
        );
        assert_eq!(common::replay::input(&pre, &NoResolvers), Reply::Nothing);
    }
    assert_eq!(hold_keys(&scene, "a").len(), 2);

    // Unidentified async-capable hold is drained rather than promoted into
    // Background::sources; identified `keep-1` promotes as Confirmed.
    let before_model = mock_input(Moment::BeforeModel, a, "s-prom", true, false, None);
    assert_eq!(
        common::replay::input(&before_model, &NoResolvers),
        Reply::Nothing
    );
    assert_eq!(hold_tool_ids(&scene, "a"), vec!["keep-1"]);
    assert_eq!(hold_keys(&scene, "a"), vec!["aigit-agent-bg"]);
}
