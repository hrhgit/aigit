//! Regression tests for aigit-web review items X28, X29, and X30.
mod common;

use common::{Lab, get_json};
use serde_json::{Value, json};
use std::path::Path;

fn local_dir<'a>(state: &'a Value, path: &Path) -> &'a Value {
    let want = path.to_string_lossy();
    state["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["local"] == true)
        .flat_map(|m| m["dirs"].as_array().into_iter().flatten())
        .find(|d| d["dir"] == want.as_ref())
        .unwrap_or(&Value::Null)
}

#[test]
fn x29_blocked_history_is_stat_only_while_todo_or_conflict_marks_stuck() {
    let lab = Lab::new("x29-stuck");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let c = lab.connect("c");
    let agent_status = json!({
        "ok": true,
        "installed": true,
        "alarms": [],
        "held": [],
        "dirs": [
            {
                "dir": a.to_string_lossy(),
                "session": "s1",
                "session_ended": null,
                "last_hook": 100,
                "idle": 95,
                "blocked": 3,
                "main_conflict": null,
                "alarms": [],
                "held": [
                    {"dir": a.to_string_lossy(), "key": "caught-up", "todo": false, "paths": ["f.txt"], "text": "fyi", "reason": "waiting", "since": 90}
                ]
            },
            {
                "dir": b.to_string_lossy(),
                "session": "s2",
                "session_ended": null,
                "last_hook": 100,
                "idle": null,
                "blocked": 0,
                "main_conflict": null,
                "alarms": [],
                "held": [
                    {"dir": b.to_string_lossy(), "key": "k-todo", "todo": true, "paths": ["f.txt"], "text": "fix it", "reason": "waiting", "since": 90}
                ]
            },
            {
                "dir": c.to_string_lossy(),
                "session": "s3",
                "session_ended": null,
                "last_hook": 100,
                "idle": null,
                "blocked": 0,
                "main_conflict": {"paths": ["f.txt"], "count": 1, "since": 90},
                "alarms": [],
                "held": []
            }
        ]
    });
    lab.fake_plugin("agent", &agent_status.to_string());

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    assert_eq!(
        local_dir(&state, &a)["state"],
        "idle",
        "historical blocked count + plain note must not mark healthy dir stuck: {state}"
    );
    assert_eq!(
        local_dir(&state, &a)["agent"]["blocked"],
        3,
        "blocked remains visible as cumulative stat"
    );
    assert_eq!(
        local_dir(&state, &b)["state"],
        "stuck",
        "pending todo note marks dir stuck: {state}"
    );
    assert_eq!(
        local_dir(&state, &c)["state"],
        "stuck",
        "active main_conflict marks dir stuck: {state}"
    );
}

#[test]
fn x30_web_keeps_repo_level_alarms_when_dirs_array_is_present() {
    let lab = Lab::new("x30-repo-alarm");
    let a = lab.connect("a");
    let dir_alarm = json!({"kind": "waiting", "text": "dir waiting", "since": 100});
    let mut top_dir_alarm = dir_alarm.clone();
    top_dir_alarm["dir"] = json!(a.to_string_lossy());
    let corrupt_alarm = json!({
        "kind": "corrupt_state",
        "text": "1 个状态文件损坏，下次 hook 会自动重建",
        "since": 200
    });
    let agent_status = json!({
        "ok": true,
        "installed": true,
        "alarms": [top_dir_alarm, corrupt_alarm],
        "held": [],
        "dirs": [
            {
                "dir": a.to_string_lossy(),
                "session": "s1",
                "session_ended": null,
                "last_hook": 100,
                "idle": null,
                "blocked": 0,
                "main_conflict": null,
                "alarms": [dir_alarm],
                "held": []
            }
        ]
    });
    lab.fake_plugin("agent", &agent_status.to_string());

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let alarms = state["alarms"].as_array().unwrap();
    let kinds: Vec<&str> = alarms.iter().filter_map(|x| x["kind"].as_str()).collect();
    assert_eq!(
        kinds,
        vec!["corrupt_state", "waiting"],
        "must include repo-level corrupt_state without duplicating dir alarm: {alarms:?}"
    );
    assert!(alarms[0]["dir"].is_null());
    assert_eq!(alarms[0]["plugin"], "agent");
}

#[test]
fn x30_web_keeps_corrupt_state_alarm_when_dirs_is_empty() {
    let lab = Lab::new("x30-empty-dirs");
    let agent_status = json!({
        "ok": true,
        "installed": true,
        "alarms": [
            {"kind": "corrupt_state", "text": "1 个状态文件损坏，下次 hook 会自动重建", "since": 200}
        ],
        "held": [],
        "dirs": []
    });
    lab.fake_plugin("agent", &agent_status.to_string());

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let alarms = state["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{alarms:?}");
    assert_eq!(alarms[0]["kind"], "corrupt_state");
    assert_eq!(alarms[0]["plugin"], "agent");
}
