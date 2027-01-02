//! Regression tests for aigit-web review items X28, X29, and X30.

use crate::common::{Lab, get_json};
use crate::work::answers;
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
fn x29_held_messages_follow_the_session_within_the_repository() {
    let lab = Lab::new("x29-stuck");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let c = lab.connect("c");
    let repo = lab.repo().join(".git");
    answers(
        &lab,
        "agent",
        &[
            (
                "status",
                json!({"ok":true,"installed":true,"alarms":[],"messages":[{"session":"demo/s1","count":3}]}),
            ),
            (
                "sessions",
                json!({"ok":true,"sessions":[
                    {"dir":a,"session":"demo/s1","last":100000,"phase":"idle","idle_at":95000},
                    {"dir":b,"session":"demo/s2","last":100000,"phase":"busy"},
                    {"dir":c,"session":"demo/s3","last":100000,"phase":"idle","idle_at":99000},
                    {"dir":c,"session":"demo/s4","last":98000,"phase":"busy"}
                ]}),
            ),
            (
                "messages",
                json!({"ok":true,"messages":[
                    {"origin":{"dir":a,"repo":repo},"to":"demo/s1","key":"caught-up","need":"read","text":"fyi","at":90000},
                    {"origin":{"dir":a,"repo":repo},"to":"demo/s2","key":"todo","need":"act","text":"fix it","at":91000},
                    {"origin":{"dir":a,"repo":"/other"},"to":"demo/s1","key":"other","need":"act","text":"elsewhere","at":92000}
                ]}),
            ),
        ],
    );
    let state = get_json(lab.start(), "/api/state");
    assert_eq!(local_dir(&state, &a)["state"], "idle", "{state}");
    assert_eq!(local_dir(&state, &a)["agent"]["idle"], 95);
    assert_eq!(local_dir(&state, &b)["state"], "stuck", "{state}");
    assert_eq!(local_dir(&state, &b)["agent"]["todos"], 1);
    assert_eq!(local_dir(&state, &c)["state"], "busy");
    assert_eq!(state["held"].as_array().unwrap().len(), 2);
    assert_eq!(state["held"][0]["dir"], json!(b));
    assert_eq!(state["held"][0]["since"], 91);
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
        "messages": []
    });
    answers(
        &lab,
        "agent",
        &[
            ("status", agent_status),
            (
                "sessions",
                json!({"ok":true,"sessions":[{"dir":a,"session":"demo/s1","phase":"busy","last":100000}]}),
            ),
        ],
    );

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
        "messages": []
    });
    answers(
        &lab,
        "agent",
        &[
            ("status", agent_status),
            ("sessions", json!({"ok":true,"sessions":[]})),
        ],
    );

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let alarms = state["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{alarms:?}");
    assert_eq!(alarms[0]["kind"], "corrupt_state");
    assert_eq!(alarms[0]["plugin"], "agent");
}
