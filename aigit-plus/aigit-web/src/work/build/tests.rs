//! 请求、改动和落地怎么对到一起。

use super::super::log::{Changes, Commits};
use super::super::{Input, build};
use crate::fetch::{PluginState, Raw};
use serde_json::{Value, json};
use std::collections::HashMap;

struct Case {
    raw: Raw,
    changes: Changes,
    turns: Option<Value>,
    reported: Option<Value>,
}

impl Case {
    fn new(events: Value) -> Self {
        let mut changes = Changes::default();
        for e in events.as_array().unwrap() {
            changes.apply(e);
        }
        let raw = Raw {
            machine: Some("me".into()),
            ..Raw::default()
        };
        Self {
            raw,
            changes,
            turns: Some(json!([])),
            reported: None,
        }
    }

    fn view(&self) -> Value {
        build::build(&Input {
            now: 1000,
            since: 0,
            raw: &self.raw,
            state: &json!({"errors": [], "decisions": [], "machines": []}),
            turns: self.turns.clone(),
            reported: self.reported.clone(),
            titles: json!([{"agent": "codex", "session": "s1", "title": "会话标题", "dir": "/w"}]),
            changes: &self.changes,
            commits: &Commits::default(),
            unshared: Some(vec!["m2".into()]),
            distance: &HashMap::new(),
            errors: vec![],
        })
    }
}

fn turn(start: i64, end: Option<i64>) -> Value {
    json!({"agent": "codex", "session": "s1", "dir": "/w/a", "start": start, "end": end,
        "state": "done", "text": "字".repeat(500), "reply": null, "last_seen": end})
}

fn landed(change: &str, made: i64, time: i64, commit: &str, agent: Value) -> Vec<Value> {
    let who = json!({"agent": agent, "machine_id": "me"});
    let e = |kind: &str, time: i64, mut data: Value| {
        data["who"] = who.clone();
        json!({"change": change, "kind": kind, "time": time, "data": data})
    };
    vec![
        e("opened", made, json!({"title": change})),
        e("version", made, json!({"version": "v"})),
        e("landed", time, json!({"version": "v", "main": commit})),
        e("closed", time, json!({})),
    ]
}

/// 版本在第一次请求里记下，落地拖到了第二次请求开始以后：算第一次请求的。
#[test]
fn a_landing_belongs_to_the_request_that_made_the_version() {
    let mut case = Case::new(json!(landed("c1", 150, 320, "m1", json!("codex/s1"))));
    case.turns = Some(json!([turn(300, Some(400)), turn(100, Some(200))]));
    let v = case.view();
    let s = &v["sessions"][0];
    assert_eq!(s["title"], "会话标题");
    assert_eq!(s["turns"][0]["start"], 100);
    assert_eq!(s["turns"][0]["landings"][0]["commit"], "m1");
    assert_eq!(s["turns"][0]["landings"][0]["shared"], true);
    assert_eq!(s["turns"][1]["landings"], json!([]));
    assert_eq!(s["changes"], json!([]), "已经对上的改动不再单列");
    let text = s["turns"][0]["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), 400, "总表只带开头");
}

/// 没有请求记录时的改动、不知道是谁的改动都还列得出来，不硬塞给某次请求。
#[test]
fn work_without_a_known_request_is_listed_on_its_own() {
    let mut events = landed("c1", 50, 60, "m2", json!("codex/s1"));
    events.extend(landed("c2", 500, 510, "m3", Value::Null));
    let mut case = Case::new(json!(events));
    case.turns = Some(json!([turn(100, Some(200))]));
    let v = case.view();
    let find = |session: &str| {
        let all = v["sessions"].as_array().unwrap();
        all.iter().find(|s| s["session"] == session).unwrap()
    };
    let known = &find("s1")["changes"][0];
    assert_eq!(
        (&known["change"], &known["turn"]),
        (&json!("c1"), &Value::Null)
    );
    assert_eq!(known["landings"][0]["shared"], false);
    let unknown = find("");
    assert_eq!(unknown["agent"], "");
    assert_eq!(unknown["changes"][0]["change"], "c2");
}

/// 还开着的冲突改动列出来，并说清出自哪次请求。
#[test]
fn an_open_conflict_points_back_at_its_request() {
    let who = json!({"agent": "codex/s1", "machine_id": "me"});
    let mut case = Case::new(json!([
        {"change": "c", "kind": "opened", "time": 110, "data": {"title": "t", "who": who}},
        {"change": "c", "kind": "version", "time": 120, "data": {"version": "v", "who": who}},
        {"change": "c", "kind": "conflict_found", "time": 900, "data": {"with": null, "paths": ["a"]}},
    ]));
    case.turns = Some(json!([turn(100, Some(200)), turn(300, None)]));
    let c = case.view()["sessions"][0]["changes"][0].clone();
    assert_eq!((&c["turn"], &c["end"]), (&json!(100), &json!(120)));
    assert_eq!((&c["open"], &c["conflict"]), (&json!(true), &json!(["a"])));
}

/// 别的机器：没报过请求和报了但一次没有分得开，注销的不列，过了期的请求不列。
#[test]
fn other_machines_say_whether_they_report_requests() {
    let mut case = Case::new(json!([]));
    let row = |id: &str, own: bool, gone: bool| json!({"machine": id, "name": id, "self": own, "site": "x", "written": 9, "main": null, "forgotten": gone});
    let multi = json!({"machines": [row("old", false, false), row("new", false, false), row("me", true, false), row("gone", false, true)]});
    case.raw
        .plugins
        .insert("multi".into(), PluginState::Ok(multi));
    let reported_turn =
        json!({"agent": "codex", "session": "r", "start": 5, "end": 6, "state": "done"});
    case.reported = Some(json!([
        {"machine": "me", "local": true, "turns": [reported_turn], "sessions": []},
        {"machine": "old", "local": false, "turns": null, "sessions_at": 7, "sessions": []},
        {"machine": "new", "local": false, "turns": [reported_turn], "sessions_at": 8,
         "sessions": [{"agent": "codex", "session": "r", "dir": "/r", "title": "远处"}]},
    ]));
    let v = case.view();
    let machines = v["machines"].as_array().unwrap();
    let brief: Vec<_> = machines
        .iter()
        .map(|m| (m["machine"].as_str().unwrap(), m["turns"] == true))
        .collect();
    assert_eq!(brief, [("me", true), ("old", false), ("new", true)]);
    let sessions = v["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "本机的请求只从本机记录来，不重复列：{v}");
    assert_eq!(
        (&sessions[0]["title"], &sessions[0]["dir"]),
        (&json!("远处"), &json!("/r"))
    );
    assert_eq!(sessions[0]["turns"][0]["text"], Value::Null);
}

#[test]
fn without_the_agent_plugin_the_page_is_told_nothing_is_recorded() {
    let mut case = Case::new(json!([]));
    case.turns = None;
    let v = case.view();
    assert_eq!(v["recording"], false);
    assert_eq!(v["machines"][0]["local"], true);
}
