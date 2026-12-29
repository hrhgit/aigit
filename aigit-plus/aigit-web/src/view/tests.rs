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
    let mut raw = Raw {
        machine: Some("m-local".into()),
        ..Default::default()
    };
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
        (n("alarms"), n("held"), n("decisions")),
        (Some(1), Some(1), Some(1)),
        "顶层的汇总不重复收，决策卡也不重复"
    );
    assert_eq!(v["decisions"][0]["kind"], "session_ended");
    assert_eq!(v["errors"][0]["what"], "test status");
}

#[test]
fn agent_idle_field_and_unknown_machine_is_not_local() {
    let mut raw = Raw {
        changes: Some(Ok(json!({"changes": [
            {"id": R, "name": "ghost", "title": "no-dir", "state": "open", "versions": 1, "conflicts": 0, "landed": 0},
        ]}))),
        dirs: Some(Ok(json!({"dirs": [
            {"dir": "/w/explicit-busy", "branch": "aigit/c", "change": null},
            {"dir": "/w/explicit-idle", "branch": "aigit/d", "change": null},
        ]}))),
        queue: Some(Ok(json!({"entries": []}))),
        landings: Some(Ok(json!([]))),
        ..Default::default()
    };
    // 未知机器改动：dir 为 null（没有 machine）。
    raw.shows.insert(
        R.into(),
        Ok(json!({
            "change": {"id": R, "name": "ghost", "title": "no-dir", "state": "open"},
            "dir": null,
            "version": {"base": "base", "commit": "vr", "created": 100},
            "conflicts": [],
        })),
    );
    raw.plugins.insert(
        "agent".into(),
        PluginState::Ok(json!({
            "alarms": [], "held": [],
            "dirs": [
                // 显式 idle: null -> busy（即使 last_hook 很久以前）
                {"dir": "/w/explicit-busy", "session": "s3", "session_ended": null, "last_hook": 100, "idle": null, "blocked": 0, "main_conflict": null, "alarms": [], "held": []},
                // 显式 idle: <ts> -> idle
                {"dir": "/w/explicit-idle", "session": "s4", "session_ended": null, "last_hook": 990, "idle": 980, "blocked": 0, "main_conflict": null, "alarms": [], "held": []},
            ]
        })),
    );

    let v = build(&raw, 1000);
    let machines = v["machines"].as_array().unwrap();
    assert_eq!(
        machines.len(),
        2,
        "本机和未知机器不能因 None==None 合并：{v}"
    );
    let local = machines.iter().find(|m| m["local"] == true).unwrap();
    let unknown = machines.iter().find(|m| m["local"] == false).unwrap();
    assert_eq!(unknown["machine"], Value::Null);
    assert_eq!(unknown["dirs"].as_array().unwrap().len(), 1);
    assert_eq!(unknown["dirs"][0]["change"], R);

    let states: Vec<(&str, &str)> = local["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["dir"].as_str().unwrap(), d["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        states,
        vec![("/w/explicit-busy", "busy"), ("/w/explicit-idle", "idle")]
    );

    // 内核直接给出 machine_id 时，即使 0 个本机改动也有本机 machine id。
    raw.machine = Some("m-from-kernel".into());
    let v2 = build(&raw, 1000);
    let local2 = v2["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["local"] == true)
        .unwrap();
    assert_eq!(local2["machine"], "m-from-kernel");
}

#[test]
fn closed_landing_keeps_three_part_who_and_old_culprit_finds_open_fixer() {
    let mut raw = raw();
    let closed_id = "cccccccccccccccccccccccccccccccc";
    let closed_who = json!({
        "name": "alice", "email": "a@example.com",
        "machine": "laptop", "machine_id": "m1", "agent": "claude/5f3a9b"
    });
    raw.landings = Some(Ok(json!([
        {
            "commit": "m2", "time": 9, "author": "alice", "subject": "closed landing",
            "change": closed_id, "version": "vc", "who": closed_who, "note": null
        },
    ])));
    // 较早的 culprit 落地不在最近 landings 里，但在 culprit_landings 里，且改动 A 仍开着。
    raw.culprit_landings.insert(
        "old-culprit".into(),
        json!({
            "commit": "old-culprit", "time": 2, "author": "bob", "subject": "older landing",
            "change": A, "version": "va0", "who": Value::Null, "note": null
        }),
    );
    raw.plugins.insert(
        "test".into(),
        PluginState::Ok(json!({
            "ok": true, "installed": true, "configured": true,
            "last_tested": "m2", "last_passed": null, "running": null, "untested": {"count": 0},
            "alarms": [], "held": [],
            "failures": [{
                "block": "unit", "state": "failing",
                "culprit": {"commit": "old-culprit", "change": A, "dir": "/w/a", "external": false},
                "subsequent_failures": 5, "updated_at": 10
            }]
        })),
    );

    let v = build(&raw, 1000);
    let landing = &v["main"]["landings"][0];
    assert_eq!(landing["who"]["machine"], "laptop");
    assert_eq!(landing["who_text"], "alice@laptop/claude#5f3a");

    let cl = &v["main"]["tests"]["failures"][0]["culprit_landing"];
    assert_eq!(cl["commit"], "old-culprit");
    assert_eq!(cl["change"]["change"], A);
    assert_eq!(cl["external"], false);
    assert_eq!(
        cl["fixer"]["change"], A,
        "旧回归对应的开放改动应被认出为 fixer：{v}"
    );
    assert!(
        v["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["kind"] != "tests_failing"),
        "有人在修时不该误报 tests_failing 决策：{v}"
    );
}

#[test]
fn flaky_test_is_not_failing_and_external_culprit_is_recognized() {
    let mut raw = raw();
    raw.plugins.insert(
        "test".into(),
        PluginState::Ok(json!({
            "ok": true, "installed": true, "configured": true,
            "last_tested": "m2", "last_passed": "m1", "running": null, "untested": {"count": 0},
            "alarms": [], "held": [],
            "failures": [{
                "block": "unit", "state": "flaky", "culprit": null,
                "subsequent_failures": 0, "updated_at": 10
            }]
        })),
    );
    let v = build(&raw, 1000);
    assert_eq!(v["main"]["tests"]["state"], "flaky", "{v}");
    assert!(
        v["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["kind"] != "tests_failing"),
        "时好时坏不应生成 tests_failing 决策卡：{v}"
    );

    raw.plugins.insert(
        "test".into(),
        PluginState::Ok(json!({
            "ok": true, "installed": true, "configured": true,
            "last_tested": "m2", "last_passed": "m1", "running": null, "untested": {"count": 0},
            "alarms": [], "held": [],
            "failures": [{
                "block": "unit", "state": "failing",
                "culprit": {"commit": "deadbeef1234", "change": null, "dir": null, "external": true},
                "subsequent_failures": 2, "updated_at": 20
            }]
        })),
    );
    let v2 = build(&raw, 1000);
    assert_eq!(v2["main"]["tests"]["state"], "fail");
    let cl = &v2["main"]["tests"]["failures"][0]["culprit_landing"];
    assert_eq!(cl["commit"], "deadbeef1234");
    assert_eq!(cl["change"], Value::Null);
    assert_eq!(cl["external"], true);
    let dec = v2["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "tests_failing")
        .expect("非落地提交损坏应生成 tests_failing 决策卡");
    assert!(dec["title"].as_str().unwrap().contains("deadbeef"), "{dec}");
}

#[test]
fn crosscheck_null_other_maps_to_null_and_closed_other_uses_landing_brief() {
    let mut raw = raw();
    let closed_id = "cccccccccccccccccccccccccccccccc";
    let closed_who = json!({
        "name": "alice", "email": "a@example.com",
        "machine": "laptop", "machine_id": "m1", "agent": "claude/5f3a9b"
    });
    raw.landings = Some(Ok(json!([
        {
            "commit": "m2", "time": 9, "author": "alice", "subject": "closed landing",
            "change": closed_id, "version": "vc", "who": closed_who, "note": null
        },
    ])));
    raw.plugins.insert(
        "crosscheck".into(),
        PluginState::Ok(json!({
            "ok": true, "installed": true, "alarms": [], "held": [],
            "hits": [
                {
                    "kind": "unique", "rule": "err", "key": "E100",
                    "change": A, "other": null, "other_landed": true,
                    "at": {"file": "f.txt", "line": 1, "text": "E100"},
                    "other_at": {"file": "f.txt", "line": 1, "text": "E100"},
                    "first_seen": 10, "last_seen": 10, "active": true,
                    "text": "和主干重号"
                },
                {
                    "kind": "name", "rule": null, "key": "foo",
                    "change": B, "other": closed_id, "other_landed": true,
                    "other_landing": "m2",
                    "at": {"file": "f.txt", "line": 2, "text": "foo()"},
                    "other_at": {"file": "lib.rs", "line": 1, "text": "fn foo()"},
                    "first_seen": 20, "last_seen": 20, "active": true,
                    "text": "foo 被删了"
                },
            ]
        })),
    );
    let v = build(&raw, 1000);
    let cc = v["crosscheck"].as_array().unwrap();
    assert_eq!(cc.len(), 2, "{cc:?}");
    assert_eq!(cc[0]["a"]["change"], A);
    assert_eq!(cc[0]["b"], Value::Null, "other: null 应映射为 null：{cc:?}");
    assert_eq!(cc[1]["b"]["change"], closed_id);
    assert_eq!(
        cc[1]["b"]["title"], "closed landing",
        "已关闭改动应从主干落地补全标题：{cc:?}"
    );
    assert_eq!(
        cc[1]["b"]["who_text"], "alice@laptop/claude#5f3a",
        "已关闭改动应从主干落地补全三段名字：{cc:?}"
    );
}

#[test]
fn who_text_follows_the_three_part_name() {
    let who = json!({"name": "alice", "machine": "laptop", "agent": "claude/5f3a9b"});
    assert_eq!(who_text(&who, "x"), "alice@laptop/claude#5f3a");
    let who = json!({"name": "alice", "machine": "laptop", "agent": null});
    assert_eq!(who_text(&who, "x"), "alice@laptop");
    assert_eq!(who_text(&Value::Null, "aigit"), "aigit");
}

#[test]
fn note_tests_uses_latest_tests_paragraph_and_ignores_body_lines() {
    let mut raw = raw();
    raw.landings = Some(Ok(json!([
        {
            "commit": "m3", "time": 10, "author": "x", "subject": "retested",
            "change": A, "version": "v3",
            "note": "tests: fail\n- all：失败\n\nlint: ok\n\ntests: pass (all)\n\nreview: ok\ntests: fail in prose"
        },
        {
            "commit": "m2", "time": 9, "author": "x", "subject": "other source mentions tests",
            "change": B, "version": "v2",
            "note": "review: ok\ntests: pass in body"
        },
    ])));
    let v = build(&raw, 1000);
    let landings = v["main"]["landings"].as_array().unwrap();
    assert_eq!(landings[0]["tests"], json!("pass"));
    assert_eq!(landings[1]["tests"], Value::Null);
    assert_eq!(v["main"]["tests"]["source"], "note");
    assert_eq!(v["main"]["tests"]["state"], "pass");
}

#[test]
fn blocked_history_is_not_stuck_and_repo_alarms_survive_dirs() {
    let mut raw = raw();
    let dir_alarm = json!({"kind": "session_ended", "text": "会话结束了", "since": 50});
    let mut dir_summary = dir_alarm.clone();
    dir_summary["dir"] = json!("/w/b");
    let repo_alarm = json!({"kind": "corrupt_state", "text": "1 个状态文件损坏", "since": 60});
    let todo_held = json!({
        "dir": "/w/c", "key": "k", "todo": true, "paths": [],
        "text": "请修", "reason": "waiting", "since": 40
    });
    let agent = json!({
        "alarms": [dir_summary, repo_alarm],
        "held": [todo_held],
        "dirs": [
            {"dir": "/w/a", "session": "s1", "session_ended": null, "last_hook": 990, "idle": 980, "blocked": 5, "main_conflict": null, "alarms": [], "held": []},
            {"dir": "/w/b", "session": "s2", "session_ended": null, "last_hook": 990, "idle": null, "blocked": 0, "main_conflict": null, "alarms": [dir_alarm], "held": []},
            {"dir": "/w/c", "session": "s3", "session_ended": null, "last_hook": 990, "idle": 980, "blocked": 0, "main_conflict": null, "alarms": [], "held": [todo_held]},
        ]
    });
    raw.plugins.insert("agent".into(), PluginState::Ok(agent));
    let v = build(&raw, 1000);
    let local = v["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["local"] == true)
        .unwrap();
    let dirs = local["dirs"].as_array().unwrap();
    assert_eq!(dirs[0]["state"], "idle", "历史 blocked 不应标成 stuck：{v}");
    assert_eq!(dirs[0]["agent"]["blocked"], 5);
    assert_eq!(dirs[1]["state"], "stuck", "有报警应标成 stuck：{v}");
    assert_eq!(dirs[2]["state"], "stuck", "有要办附注应标成 stuck：{v}");

    let alarms = v["alarms"].as_array().unwrap();
    assert_eq!(
        alarms.len(),
        2,
        "目录警报不重复且仓库级警报不丢：{alarms:?}"
    );
    assert!(
        alarms
            .iter()
            .any(|a| a["kind"] == "session_ended" && a["dir"] == "/w/b")
    );
    assert!(
        alarms
            .iter()
            .any(|a| a["kind"] == "corrupt_state" && a.get("dir").is_none())
    );
}

#[test]
fn dispatched_cards_preserve_wait_in_state_view() {
    let mut raw = raw();
    raw.plugins.insert(
        "card".into(),
        PluginState::Ok(json!({
            "ok": true,
            "installed": true,
            "sent": [{
                "id": "c81f03aa",
                "goal": "等额度续做",
                "state": "waiting",
                "reason": null,
                "to": "codex",
                "model": "m1",
                "effort": "high",
                "start": 900,
                "wait": {"reason": "quota", "check_at": 1600, "since": 950}
            }],
            "alarms": [],
            "held": []
        })),
    );
    let v = build(&raw, 1000);
    let card = &v["cards"][0];
    assert_eq!(card["wait"]["reason"], "quota");
    assert_eq!(card["wait"]["check_at"], 1600);
    assert_eq!(card["wait"]["since"], 950);
}
