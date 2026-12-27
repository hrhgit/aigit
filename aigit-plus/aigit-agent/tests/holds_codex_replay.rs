//! Static Codex background-session replay (`bench/codex_bg_sample.jsonl`):
//! verifies `controls`, `same_task`, `parallel`, `exit_unpolled`, `cross_turn`,
//! `unfinished`, and `declined` plus inspectable exit paths (matching completion,
//! explicit idle Stop, SessionEnd, and bounded independent expiry).

use crate::common;

use common::{Scene, hold_keys, kernel_holds as held, wait_for_ok};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn load_sample(scenario: &str) -> Vec<(u64, String, Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench")
        .join("codex_bg_sample.jsonl");
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let rec: Value = serde_json::from_str(line).unwrap();
            if rec["kind"] != "hook" || rec["scenario"] != scenario {
                return None;
            }
            let at_s = rec["at_s"].as_u64().unwrap_or(0);
            let event = rec["hook_event_name"].as_str().unwrap().to_string();
            let mut payload = rec.as_object().unwrap().clone();
            payload.remove("kind");
            payload.remove("scenario");
            payload.remove("at_s");
            Some((at_s, event, Value::Object(payload)))
        })
        .collect()
}

fn send_codex_row(scene: &Scene, dir: &str, event: &str, mut payload: Value) {
    let work = scene.dir(dir);
    payload["cwd"] = json!(work);
    payload["transcript_path"] = json!("/dev/null");
    let out = scene.host_hook("codex", event, &payload);
    assert!(out.status.success(), "{event}: {out:?}");
}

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

#[test]
fn codex_sample_controls_same_task_parallel_and_exit_unpolled_isolate_and_land() {
    for (scenario, check_mid) in [
        ("same_task", None),
        ("parallel", Some(("call_b1", "call_b2"))),
        ("exit_unpolled", Some(("call_e2", "call_e1"))),
        ("controls", None),
    ] {
        let scene = Scene::new(&format!("codex-sample-{scenario}"), &["a"]);
        let rows = load_sample(scenario);
        assert!(!rows.is_empty(), "missing scenario {scenario}");
        let marker = format!("pub fn from_{scenario}() {{}}\n");
        let mut edited = false;

        for (_, event, payload) in rows {
            let tool_id = payload["tool_use_id"].as_str().map(str::to_string);
            if event == "UserPromptSubmit" && !edited {
                scene.write("a", "src/lib.rs", &marker);
                edited = true;
            }
            send_codex_row(&scene, "a", &event, payload);

            if let Some((first_done, still_open)) = check_mid
                && event == "PostToolUse"
                && tool_id.as_deref() == Some(first_done)
            {
                assert_eq!(
                    hold_tool_ids(&scene, "a"),
                    vec![still_open.to_string()],
                    "{scenario}: finishing {first_done} must keep {still_open}"
                );
                assert_eq!(hold_keys(&scene, "a").len(), 1);
            }
            if event == "Stop" {
                assert!(!held(&scene, "a"), "{scenario}: no holds after clean Stop");
                scene.settle();
                assert_eq!(
                    scene.on_main("src/lib.rs").as_deref(),
                    Some(marker.as_str()),
                    "{scenario}: Stop must land work once all tasks completed"
                );
            }
        }
        assert!(!held(&scene, "a"), "{scenario}: clean after SessionEnd");
    }
}

#[test]
fn codex_sample_cross_turn_keeps_call_f1_across_stop_and_protects_call_f2() {
    let scene = Scene::new("codex-sample-cross-turn", &["a"]);
    let rows = load_sample("cross_turn");
    assert_eq!(rows.len(), 10);

    let mut stop_count = 0usize;
    for (at_s, event, payload) in rows {
        let tool_id = payload["tool_use_id"].as_str().map(str::to_string);
        if event == "UserPromptSubmit" && stop_count == 0 {
            scene.write("a", "src/lib.rs", "pub fn cross_turn() {}\n");
        }
        send_codex_row(&scene, "a", &event, payload);

        match (event.as_str(), tool_id.as_deref(), at_s) {
            ("PreToolUse", Some("call_f1"), _) => {
                assert_eq!(hold_tool_ids(&scene, "a"), vec!["call_f1"]);
                assert_eq!(hold_keys(&scene, "a").len(), 1);
            }
            ("Stop", _, _) if stop_count == 0 => {
                stop_count += 1;
                assert_eq!(hold_tool_ids(&scene, "a"), vec!["call_f1"]);
                assert_eq!(hold_keys(&scene, "a").len(), 1);
                assert!(scene.agent_status("a")["idle"].is_null());
                assert_eq!(
                    scene.on_main("src/lib.rs").as_deref(),
                    Some("pub fn cross_turn() {}\n"),
                    "Turn 1 Stop lands although call_f1 is still open"
                );
            }
            ("UserPromptSubmit", _, _) if stop_count == 1 => {
                assert_eq!(hold_tool_ids(&scene, "a"), vec!["call_f1"]);
                assert_eq!(hold_keys(&scene, "a").len(), 1);
            }
            ("PreToolUse", Some("call_f2"), _) => {
                assert_eq!(hold_tool_ids(&scene, "a"), vec!["call_f1", "call_f2"]);
                assert_eq!(hold_keys(&scene, "a").len(), 2);
            }
            ("PostToolUse", Some("call_f1"), 6) => {
                assert_eq!(
                    hold_tool_ids(&scene, "a"),
                    vec!["call_f2"],
                    "at_s=6 PostToolUse(call_f1) must NOT drop call_f2"
                );
                assert_eq!(hold_keys(&scene, "a").len(), 1);

                // Unrelated read_file while call_f2 runs must not drop call_f2.
                send_codex_row(
                    &scene,
                    "a",
                    "PostToolUse",
                    json!({
                        "hook_event_name": "PostToolUse",
                        "session_id": "<SESSION-6>",
                        "turn_id": "<TURN-7>",
                        "tool_name": "read_file",
                        "tool_use_id": "call_read_extra",
                        "tool_input": {"file_path": scene.dir("a").join("f.txt")},
                        "tool_response": "one\n"
                    }),
                );
                assert_eq!(hold_tool_ids(&scene, "a"), vec!["call_f2"]);
                assert_eq!(hold_keys(&scene, "a").len(), 1);
            }
            ("PostToolUse", Some("call_f2"), 13) => {
                assert!(hold_tool_ids(&scene, "a").is_empty());
                assert!(!held(&scene, "a"));
            }
            ("Stop", _, _) if stop_count == 1 => {
                stop_count += 1;
                assert!(!held(&scene, "a"));
                scene.settle();
                assert_eq!(
                    scene.on_main("src/lib.rs").as_deref(),
                    Some("pub fn cross_turn() {}\n"),
                    "Turn 2 Stop must land once call_f1 and call_f2 finished"
                );
            }
            _ => {}
        }
    }
    assert_eq!(stop_count, 2);
    assert!(!held(&scene, "a"));
}

#[test]
fn codex_sample_unfinished_and_declined_keep_hold_across_stop_and_release_explicitly() {
    // 1. Both unfinished and declined retain their hold across unverified Stop
    //    (indistinguishable from hook payloads alone) and release on SessionEnd.
    for (scenario, call_id) in [("unfinished", "call_c1"), ("declined", "call_g1")] {
        let scene = Scene::new(&format!("codex-sample-{scenario}"), &["a"]);
        for (_, event, payload) in load_sample(scenario) {
            send_codex_row(&scene, "a", &event, payload);
            if event == "Stop" {
                assert_eq!(
                    hold_tool_ids(&scene, "a"),
                    vec![call_id.to_string()],
                    "{scenario}: Stop without idle inventory cannot prove {call_id} ended"
                );
                assert!(held(&scene, "a"));
                assert!(scene.agent_status("a")["idle"].is_null());
            }
            if event == "SessionEnd" {
                assert!(!held(&scene, "a"), "{scenario}: SessionEnd must release");
            }
        }
    }

    // 2. Exit path without SessionEnd: explicit idle Stop (`background_tasks: []`)
    //    clears the retained declined hold immediately and lands the edit.
    let scene_idle = Scene::new("codex-declined-explicit-idle", &["a"]);
    scene_idle.write("a", "src/lib.rs", "pub fn after_decline() {}\n");
    for (_, event, payload) in load_sample("declined") {
        if event == "SessionEnd" {
            break;
        }
        send_codex_row(&scene_idle, "a", &event, payload);
    }
    assert_eq!(hold_tool_ids(&scene_idle, "a"), vec!["call_g1"]);
    send_codex_row(
        &scene_idle,
        "a",
        "Stop",
        json!({
            "hook_event_name": "Stop",
            "session_id": "<SESSION-7>",
            "stop_hook_active": false,
            "background_tasks": []
        }),
    );
    assert!(!held(&scene_idle, "a"));
    scene_idle.settle();
    assert_eq!(
        scene_idle.on_main("src/lib.rs").as_deref(),
        Some("pub fn after_decline() {}\n")
    );
}

#[test]
fn codex_sample_declined_expires_independently_and_lands_without_endless_retention() {
    let scene_exp = Scene::new("codex-declined-expiry", &["a"]);
    scene_exp.config("aigit-agent.foregroundHold", "2");
    scene_exp.write("a", "src/lib.rs", "pub fn after_expiry() {}\n");
    for (_, event, payload) in load_sample("declined") {
        if event == "SessionEnd" {
            break;
        }
        send_codex_row(&scene_exp, "a", &event, payload);
    }
    let g1_until = scene_exp.state("a")["session"]["holds"][0]["until"]
        .as_u64()
        .expect("call_g1 until");

    // Launching and completing a new Bash call in Turn 2 must NEVER extend call_g1.
    std::thread::sleep(Duration::from_secs(1));
    send_codex_row(
        &scene_exp,
        "a",
        "PreToolUse",
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "<SESSION-7>",
            "turn_id": "<TURN-9>",
            "tool_name": "Bash",
            "tool_use_id": "call_g2",
            "tool_input": {"command": "echo turn2"}
        }),
    );
    let g1_after_g2 = scene_exp.state("a")["session"]["holds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"]["tool_id"] == "call_g1")
        .expect("call_g1 still present")
        .get("until")
        .and_then(Value::as_u64)
        .unwrap();
    assert_eq!(
        g1_after_g2, g1_until,
        "starting call_g2 must not extend call_g1 expiry"
    );
    send_codex_row(
        &scene_exp,
        "a",
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "<SESSION-7>",
            "turn_id": "<TURN-9>",
            "tool_name": "Bash",
            "tool_use_id": "call_g2",
            "tool_input": {"command": "echo turn2"},
            "tool_response": "turn2\n"
        }),
    );

    // Wait past both kernel expiry (`now >= until`) and Hold::is_live's 1s grace (`now > until`).
    wait_for_ok("call_g1 expires on its own TTL", || {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        if now_secs > g1_until && !held(&scene_exp, "a") {
            Ok(())
        } else {
            Err(format!(
                "waiting for expiry: now={now_secs}, until={g1_until}, keys={:?}",
                hold_keys(&scene_exp, "a")
            ))
        }
    });
    send_codex_row(
        &scene_exp,
        "a",
        "Stop",
        json!({
            "hook_event_name": "Stop",
            "session_id": "<SESSION-7>",
            "turn_id": "<TURN-9>",
            "stop_hook_active": false
        }),
    );
    scene_exp.settle();
    assert_eq!(
        scene_exp.on_main("src/lib.rs").as_deref(),
        Some("pub fn after_expiry() {}\n")
    );
}
