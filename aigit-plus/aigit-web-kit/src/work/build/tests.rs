//! 请求、改动和落地怎么对到一起。

use super::super::{Change, Changes, Commits, Input, Landing, build};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

struct Case {
    local_machine: Option<&'static str>,
    changes: Changes,
    machines: Vec<Value>,
    turns: Option<Value>,
    reported: Option<Value>,
    cards: Vec<Value>,
}

impl Case {
    fn new(changes: impl IntoIterator<Item = (String, Change)>) -> Self {
        Self {
            local_machine: Some("me"),
            changes: Changes {
                all: changes.into_iter().collect(),
            },
            machines: vec![],
            turns: Some(json!([])),
            reported: None,
            cards: vec![],
        }
    }

    fn view(&self) -> Value {
        build(&Input {
            now: 1000,
            since: 0,
            local_machine: self.local_machine,
            repo: &Value::Null,
            decisions: &json!([]),
            machines: &self.machines,
            machine_names: BTreeMap::new(),
            shared: None,
            turns: self.turns.clone(),
            reported: self.reported.clone(),
            cards: self.cards.clone(),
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

fn landed(
    change: &str,
    made: i64,
    time: i64,
    commit: &str,
    agent: Option<&str>,
) -> (String, Change) {
    let agent = agent.map(str::to_owned);
    (
        change.to_owned(),
        Change {
            title: change.to_owned(),
            machine: Some("me".into()),
            agent: agent.clone(),
            start: made,
            last: time,
            versions: HashMap::from([("v".into(), made)]),
            landings: vec![Landing {
                commit: commit.to_owned(),
                time,
                made,
                agent,
            }],
            ..Change::default()
        },
    )
}

/// 版本在第一次请求里记下，落地拖到了第二次请求开始以后：算第一次请求的。
#[test]
fn a_landing_belongs_to_the_request_that_made_the_version() {
    let mut case = Case::new([
        landed("c1", 150, 320, "m1", Some("codex/s1")),
        landed("c2", 160, 310, "m0", Some("codex/s1")),
    ]);
    case.turns = Some(json!([turn(300, Some(400)), turn(100, Some(200))]));
    let v = case.view();
    let s = &v["sessions"][0];
    assert_eq!(s["title"], "会话标题");
    assert_eq!(s["turns"][0]["start"], 100);
    let landings = &s["turns"][0]["landings"];
    assert_eq!(landings[0]["commit"], "m0", "按落地时间排");
    assert_eq!(landings[1]["commit"], "m1");
    assert_eq!(landings[1]["shared"], true);
    assert_eq!(s["turns"][1]["landings"], json!([]));
    assert_eq!(s["changes"], json!([]), "已经对上的改动不再单列");
    let text = s["turns"][0]["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), 400, "总表只带开头");
}

/// 没有请求记录时的改动、不知道是谁的改动都还列得出来，不硬塞给某次请求。
#[test]
fn work_without_a_known_request_is_listed_on_its_own() {
    let mut case = Case::new([
        landed("c1", 50, 60, "m2", Some("codex/s1")),
        landed("c2", 500, 510, "m3", None),
    ]);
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
    let mut case = Case::new([(
        "c".into(),
        Change {
            title: "t".into(),
            machine: Some("me".into()),
            agent: Some("codex/s1".into()),
            start: 110,
            last: 120,
            open: true,
            conflict: Some(vec!["a".into()]),
            conflicts: 1,
            versions: HashMap::from([("v".into(), 120)]),
            ..Change::default()
        },
    )]);
    case.turns = Some(json!([turn(100, Some(200)), turn(300, None)]));
    let c = case.view()["sessions"][0]["changes"][0].clone();
    assert_eq!((&c["turn"], &c["end"]), (&json!(100), &json!(120)));
    assert_eq!((&c["open"], &c["conflict"]), (&json!(true), &json!(["a"])));
}

/// 别的机器：没报过请求和报了但一次没有分得开，注销的不列，过了期的请求不列。
#[test]
fn other_machines_say_whether_they_report_requests() {
    let mut case = Case::new([]);
    let row = |id: &str, gone: bool| json!({"machine": id, "name": id, "site": "x", "written": 9, "main": null, "forgotten": gone});
    case.machines = vec![
        row("old", false),
        row("new", false),
        row("me", false),
        row("gone", true),
    ];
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
    let mut case = Case::new([]);
    case.turns = None;
    let v = case.view();
    assert_eq!(v["recording"], false);
    assert_eq!(v["machines"][0]["local"], true);
}

#[test]
fn without_a_local_machine_all_reports_are_remote() {
    let mut case = Case::new([]);
    case.local_machine = None;
    case.turns = None;
    case.machines = vec![
        json!({"machine": "one", "self": true}),
        json!({"machine": "two"}),
    ];
    case.reported = Some(json!([
        {"machine": "one", "local": true, "turns": [turn(10, Some(20))]},
        {"machine": "two", "turns": [turn(30, Some(40))]},
    ]));
    let v = case.view();
    let machines = v["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2);
    assert!(
        machines
            .iter()
            .all(|m| m["local"] == false && m["turns"] == true)
    );
    assert_eq!(v["sessions"][0]["machine"], "one");
    assert_eq!(v["sessions"][1]["machine"], "two");
}

#[test]
fn cards_follow_machine_session_or_unique_directory() {
    let mut case = Case::new([]);
    case.turns = Some(json!([turn(10, None)]));
    case.reported = Some(json!([{"machine":"peer","turns":[turn(10,None)]}]));
    case.cards = vec![
        json!({"id":"later","agent":"codex/s1","start":20,"auto":false}),
        json!({"id":"earlier","agent":null,"dir":"/w/a","start":10,"auto":false}),
        json!({"id":"other","machine":"peer","agent":"codex/s1","start":11,"auto":false}),
        json!({"id":"auto","agent":"codex/s1","start":30,"auto":true}),
        json!({"id":"missing","machine":"unknown","dir":"/w/a","start":1,"auto":false}),
    ];
    let view = case.view();
    let sessions = view["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["cards"][0]["id"], "earlier");
    assert_eq!(sessions[0]["cards"][1]["id"], "later");
    assert_eq!(sessions[0]["cards"].as_array().unwrap().len(), 2);
    assert_eq!(sessions[1]["cards"][0]["id"], "other");
}

#[test]
fn tasks_include_cards_and_waiting_and_exclude_pure_qa_turns() {
    let mut case = Case::new([
        landed("c1", 150, 180, "m1", Some("codex/s1")),
        landed("c2", 520, 530, "m2", Some("codex/orphan")),
    ]);
    case.turns = Some(json!([
        turn(100, Some(200)),
        {"agent": "codex", "session": "qa", "dir": "/w/qa", "start": 300, "end": 350,
         "state": "done", "text": "只问个问题", "reply": "纯回答", "last_seen": 350}
    ]));
    case.cards = vec![
        json!({
            "id": "card1", "auto": false, "state": "closed", "reason": "done", "agent": "codex/s1", "dir": "/w/a",
            "goal": "修模块 A", "start": 90, "end": 210, "last": 210,
            "files": ["src/a/"], "actual": ["src/a/lib.rs"], "actual_total": 1,
            "landed": ["m1"], "pending": []
        }),
        json!({
            "id": "cardq", "auto": false, "state": "waiting", "agent": null, "dir": "",
            "goal": "排队任务", "start": 400, "published": 400, "last": 400,
            "to": "codex", "files": ["docs/"], "actual": [], "actual_total": 0,
            "landed": [], "pending": []
        }),
        json!({
            "id": "cardauto", "auto": true, "state": "active", "agent": "codex/s2", "dir": "/w/b",
            "goal": "自动建卡", "start": 450, "last": 460,
            "files": ["src/b.rs"], "actual": ["src/b.rs"], "actual_total": 1,
            "landed": [], "pending": []
        }),
    ];
    let view = case.view();
    let tasks = view["tasks"].as_array().unwrap();
    let ids: Vec<&str> = tasks.iter().map(|t| t["id"].as_str().unwrap()).collect();
    // 还没结束的排在前，已完成的在后；纯问答会话 qa 不进入 tasks。
    assert_eq!(ids, vec!["cardauto", "cardq", "chg-c2", "card1"], "{view}");
    let c1 = tasks.iter().find(|t| t["id"] == "card1").unwrap();
    assert_eq!(c1["turns"].as_array().unwrap().len(), 1);
    assert_eq!(c1["landings"][0]["commit"], "m1");
    assert_eq!(c1["actual"], json!(["src/a/lib.rs"]));
    assert_eq!(c1["files"], json!(["src/a/"]));
    let cq = tasks.iter().find(|t| t["id"] == "cardq").unwrap();
    assert_eq!(cq["state"], "waiting");
    assert_eq!(c1["state"], "closed");
    assert_eq!(c1["reason"], "done");
    assert_eq!(cq["agent"], "codex");
}
