use super::{build, who_text};
use crate::fetch::{PluginState, Raw};
use serde_json::{Value, json};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const R: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";

fn show(id: &str, machine: &str, path: &str, gone: Value, commit: &str, conflicts: Value) -> Value {
    json!({
        "change": {"id": id, "name": "aigit", "title": format!("t-{}", &id[..1]), "state": "open"},
        "dir": {"machine": machine, "path": path, "gone": gone},
        "version": {"base": "base", "commit": commit, "created": 100},
        "conflicts": conflicts,
    })
}

/// 两台机器：本机两个目录（a、b 撞在 f.txt 上）和一个闲着的目录，别的机器上一个改动 r。
fn raw() -> Raw {
    let mut raw = Raw::default();
    let ch = |id: &str, n: i64| json!({"id": id, "name": "aigit", "title": format!("t-{}", &id[..1]), "state": "open", "versions": n, "conflicts": 1, "landed": 0});
    raw.changes = Some(Ok(json!({"changes": [ch(A, 2), ch(B, 3), ch(R, 1)]})));
    raw.dirs = Some(Ok(json!({"dirs": [
        {"dir": "/w/a", "branch": "aigit/a", "change": A},
        {"dir": "/w/b", "branch": "aigit/b", "change": B},
        {"dir": "/w/c", "branch": "aigit/c", "change": null},
    ]})));
    raw.queue = Some(Ok(json!({"entries": []})));
    raw.landings = Some(Ok(json!([
        {"commit": "m2", "time": 9, "author": "x", "subject": "s2", "change": A, "version": "v", "note": null},
        {"commit": "m1", "time": 8, "author": "x", "subject": "s1", "change": null, "version": null, "note": "tests: fail\n- all"},
    ])));
    let conflict = |with: &str| json!([{"with": with, "paths": ["f.txt"], "since": 5}]);
    raw.shows.insert(
        A.into(),
        Ok(show(A, "m-local", "/w/a", json!(false), "va", conflict(B))),
    );
    raw.shows.insert(
        B.into(),
        Ok(show(B, "m-local", "/w/b", json!(false), "vb", conflict(A))),
    );
    raw.shows.insert(
        R.into(),
        Ok(show(R, "m-far", "/far/r", Value::Null, "vr", json!([]))),
    );
    raw.files.insert("va".into(), (vec!["f.txt".into()], 1));
    raw.plugins
        .insert("crosscheck".into(), PluginState::Missing);
    raw
}

#[test]
fn dirs_are_grouped_by_machine_with_files_and_one_row_per_conflict() {
    let v = build(&raw(), 1000);
    let machines = v["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2, "{v}");
    let local = machines.iter().find(|m| m["local"] == true).unwrap();
    assert_eq!(local["dirs"].as_array().unwrap().len(), 3);
    assert_eq!(local["dirs"][0]["files"], json!(["f.txt"]));
    assert_eq!(local["dirs"][2]["change"], Value::Null);
    let far = machines.iter().find(|m| m["machine"] == "m-far").unwrap();
    assert_eq!(far["dirs"][0]["dir"], "/far/r");
    assert_eq!(far["dirs"][0]["gone"], Value::Null);
    assert_eq!(v["conflicts"].as_array().unwrap().len(), 1, "a↔b 只列一次");
    assert_eq!(v["conflicts"][0]["paths"], json!(["f.txt"]));
}

#[test]
fn missing_plugins_leave_their_blocks_null_and_the_rest_works() {
    let v = build(&raw(), 1000);
    assert_eq!(v["crosscheck"], Value::Null);
    // 没装 aigit-agent：忙闲是 null（页面上不显示那一列）。
    for m in v["machines"].as_array().unwrap() {
        assert!(
            m["dirs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["state"].is_null())
        );
    }
    // 没装 aigit-test：退回主干提交上的说明。
    assert_eq!(v["main"]["tests"]["source"], "note");
    assert_eq!(v["main"]["tests"]["state"], "fail");
    assert_eq!(v["main"]["commit"], "m2");
    assert_eq!(v["errors"], json!([]));
}

#[test]
fn agent_status_gives_busy_idle_stuck_and_alarms_are_collected() {
    let mut raw = raw();
    let alarm = json!({"kind": "session_ended", "text": "会话结束了", "since": 50});
    let held = json!({"dir": "/w/b", "key": "k", "todo": true, "paths": [], "text": "请修", "reason": "waiting", "since": 40});
    // 顶层是各目录的汇总，和真的 `aigit agent status --json` 一样。
    let mut summary = alarm.clone();
    summary["dir"] = json!("/w/b");
    let agent = json!({"alarms": [summary], "held": [held], "dirs": [
        {"dir": "/w/a", "session": "s1", "session_ended": null, "last_hook": 990, "idle": null, "blocked": 0, "main_conflict": null, "alarms": [], "held": []},
        {"dir": "/w/b", "session": "s2", "session_ended": null, "last_hook": 10, "blocked": 0, "main_conflict": null,
         "alarms": [alarm], "held": [held]},
    ]});
    raw.plugins.insert("agent".into(), PluginState::Ok(agent));
    raw.plugins
        .insert("test".into(), PluginState::Failed("坏了".into()));
    let v = build(&raw, 1000);
    let local = v["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["local"] == true);
    let dirs = &local.unwrap()["dirs"];
    assert_eq!(dirs[0]["state"], "busy");
    assert_eq!(dirs[1]["state"], "stuck");
    assert_eq!(dirs[2]["state"], "none", "没有会话的目录");
    assert_eq!(v["alarms"][0]["plugin"], "agent");
    assert_eq!(v["alarms"][0]["dir"], "/w/b");
    assert_eq!(v["held"][0]["text"], "请修");
    let n = |k: &str| v[k].as_array().map(Vec::len);
    assert_eq!(
        (n("alarms"), n("held")),
        (Some(1), Some(1)),
        "顶层的汇总不重复收"
    );
    assert_eq!(v["decisions"][0]["kind"], "session_ended");
    assert_eq!(v["errors"][0]["what"], "test status");
}

#[test]
fn who_text_follows_the_three_part_name() {
    let who = json!({"name": "alice", "machine": "laptop", "agent": "claude/5f3a9b"});
    assert_eq!(who_text(&who, "x"), "alice@laptop/claude#5f3a");
    let who = json!({"name": "alice", "machine": "laptop", "agent": null});
    assert_eq!(who_text(&who, "x"), "alice@laptop");
    assert_eq!(who_text(&Value::Null, "aigit"), "aigit");
}
