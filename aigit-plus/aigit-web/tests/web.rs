//! 网页总览：`docs/plus/web.md` 的“要测的”1–4（第 5 条是第二版的）。

mod common;

use common::{Lab, Sse, get, get_json};
use serde_json::{Value, json};
use std::time::Duration;

const SOON: Duration = Duration::from_secs(10);

fn dirs(state: &Value) -> Vec<Value> {
    let machines = state["machines"].as_array().cloned().unwrap_or_default();
    machines
        .iter()
        .flat_map(|m| m["dirs"].as_array().cloned().unwrap_or_default())
        .collect()
}

fn dir_of<'a>(list: &'a [Value], path: &std::path::Path) -> &'a Value {
    let path = path.to_string_lossy();
    list.iter()
        .find(|d| d["dir"] == path.as_ref())
        .unwrap_or(&Value::Null)
}

/// 在 `dir` 里提交一次再退回去，给出那个提交：当作别的机器上的一版。
fn foreign_commit(lab: &Lab, dir: &std::path::Path) -> (String, String) {
    let base = lab.git(dir, &["rev-parse", "HEAD"]);
    lab.write(dir, "far.txt", "far\n");
    lab.git(dir, &["add", "far.txt"]);
    let trailer = format!("Aigit-Change: {}", "f".repeat(32));
    lab.git(dir, &["commit", "-q", "-m", "far", "-m", &trailer]);
    let commit = lab.git(dir, &["rev-parse", "HEAD"]);
    lab.git(dir, &["reset", "-q", "--hard", &base]);
    (base, commit)
}

/// 要测的 1：几个目录同时改，JSON 接口给出每个目录在改什么、谁和谁撞了；别的机器上的改动
/// 单独列一台机器。
#[test]
fn state_lists_each_dir_its_files_and_who_collides() {
    let lab = Lab::new("state");
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    lab.write(&a, "f.txt", "from a\n");
    lab.write(&b, "f.txt", "from b\n");
    lab.write(&c, "g.txt", "from c\n");
    for d in [&a, &b, &c] {
        lab.publish(d);
    }
    // 别的机器上的一个改动：经请求接口记进来，目录在那台机器上。
    let (_, commit) = foreign_commit(&lab, &c);
    let req = json!({"op": "publish", "change": "f".repeat(32), "commit": commit, "title": "far away",
        "dir": {"machine": "far-machine", "path": "/far/w", "git_dir": "worktrees/w", "id": "e".repeat(32)}});
    let (ok, r) = lab.try_aigit(&lab.repo(), &["request"], Some(&req.to_string()));
    assert!(ok, "{r}");

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    assert_eq!(state["ok"], true);
    let list = dirs(&state);
    assert_eq!(dir_of(&list, &a)["files"], json!(["f.txt"]), "{state}");
    assert_eq!(dir_of(&list, &c)["files"], json!(["g.txt"]));
    assert_eq!(dir_of(&list, &a)["conflicts"], 1);
    let conflicts = state["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "a 和 b 撞了，只列一次：{state}");
    assert_eq!(conflicts[0]["paths"], json!(["f.txt"]));
    let pair = [
        conflicts[0]["a"]["dir"].clone(),
        conflicts[0]["b"]["dir"].clone(),
    ];
    assert!(
        pair.contains(&json!(a.to_string_lossy())) && pair.contains(&json!(b.to_string_lossy()))
    );
    let far = state["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == "far-machine");
    let far = far.unwrap_or_else(|| panic!("别的机器单独一台：{state}"));
    assert_eq!(far["local"], false);
    assert_eq!(far["dirs"][0]["dir"], "/far/w");
    assert_eq!(far["dirs"][0]["files"], json!(["far.txt"]));
    assert!(
        state["main"]["landings"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
    );
    assert_eq!(state["errors"], json!([]), "{state}");

    // 页面和脚本都编在程序里。
    let (code, html) = get(addr, "/");
    assert_eq!(code, 200);
    assert!(html.contains("谁在改什么") && html.contains("/app.js"));
    assert_eq!(get(addr, "/app.js").0, 200);
    assert_eq!(get(addr, "/app.css").0, 200);
    assert_eq!(get(addr, "/nothing").0, 404);
}

/// 事件到了，页面一两秒内收到推送：事件本身，和整理过的新总览。
#[test]
fn an_event_is_pushed_to_the_page_without_polling() {
    let lab = Lab::new("push");
    lab.git(&lab.repo(), &["config", "aigit-web.refresh", "0"]); // 只靠事件
    let a = lab.connect("a");
    let addr = lab.start();
    assert_eq!(
        lab.web(&["status"])["installed"],
        true,
        "start 顺带登记 aigit.onEvent"
    );
    let mut sse = Sse::open(addr, None);
    let (_, hello) = sse.until(SOON, |p| p.event == "hello");
    let hello = hello.expect("hello");
    let (_, first) = sse.until(SOON, |p| p.event == "state");
    assert!(first.is_some());

    lab.write(&a, "f.txt", "changed\n");
    let change = lab.publish(&a);
    let (_, ev) = sse.until(SOON, |p| p.event == "aigit" && p.data["kind"] == "version");
    let ev = ev.expect("推送了 version 事件");
    assert_eq!(ev.data["change"], change.as_str());
    assert!(ev.id.unwrap() > hello.id.unwrap());
    let (_, st) = sse.until(SOON, |p| {
        p.event == "state" && dir_of(&dirs(&p.data), &a)["files"] == json!(["f.txt"])
    });
    assert!(st.is_some(), "新的总览里有 a 在改的文件");
}

/// 要测的 2 和 4：没装的插件那一块是 `null`，别的照常；坏了的插件报在 `errors` 里；插件的
/// 状态变了（主干测坏、修好），页面跟着变。
#[test]
fn missing_plugin_hides_its_block_and_plugin_changes_reach_the_page() {
    let lab = Lab::new("plugins");
    let failing = json!({"ok": true, "installed": true, "configured": true, "last_tested": "m1", "last_passed": null,
        "running": null, "untested": {"count": 0}, "alarms": [{"kind": "failing", "text": "测试坏了", "since": 1}], "held": [],
        "failures": [{"block": "all", "state": "failing", "culprit": null, "subsequent_failures": 2, "updated_at": 1}]});
    let status = lab.fake_plugin("test", &failing.to_string());
    lab.fake_plugin(
        "crosscheck",
        "{\"ok\":false,\"error\":\"boom\",\"message\":\"坏了\"}",
    );
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "x\n");
    lab.publish(&a);

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let plugin = |name: &str| {
        state["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .cloned()
    };
    assert_eq!(plugin("agent").unwrap()["state"], "missing");
    assert_eq!(plugin("test").unwrap()["state"], "ok");
    assert_eq!(plugin("crosscheck").unwrap()["state"], "failed");
    assert_eq!(state["crosscheck"], Value::Null, "没成的插件那一块也不显示");
    assert!(
        dirs(&state).iter().all(|d| d["state"].is_null()),
        "没装 aigit-agent，没有忙闲"
    );
    assert_eq!(
        dir_of(&dirs(&state), &a)["files"],
        json!(["f.txt"]),
        "别的照常"
    );
    assert_eq!(state["main"]["tests"]["state"], "fail");
    assert_eq!(state["alarms"][0]["plugin"], "test");
    assert_eq!(state["decisions"][0]["kind"], "tests_failing");
    let errors = state["errors"].as_array().unwrap();
    assert!(
        errors.iter().any(|e| e["what"] == "crosscheck status"),
        "{state}"
    );

    // 修好了：插件的状态变了，没有事件，服务重看时推给页面。
    let mut sse = Sse::open(addr, None);
    let mut passing = failing.clone();
    passing["last_passed"] = json!("m1");
    passing["failures"] = json!([]);
    passing["alarms"] = json!([]);
    std::fs::write(&status, passing.to_string()).unwrap();
    let (_, st) = sse.until(SOON, |p| {
        p.event == "state" && p.data["main"]["tests"]["state"] == "pass"
    });
    assert!(st.is_some(), "主干测试修好推到了页面");
}

/// 要测的 3：服务停掉再起来，页面带着最后的序号重连，补上中间的事件，不丢不重。
#[test]
fn after_restart_the_page_gets_the_missed_events_exactly_once() {
    let lab = Lab::new("restart");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let addr = lab.start();
    let mut sse = Sse::open(addr, None);
    let (_, hello) = sse.until(SOON, |p| p.event == "hello");
    let last = hello.unwrap().id.unwrap();
    drop(sse);
    assert_eq!(lab.web(&["stop"])["stopped"], true);
    assert_eq!(lab.web(&["status"])["running"], false);

    // 服务停着的时候发生的事。
    lab.write(&a, "f.txt", "a\n");
    lab.publish(&a);
    lab.write(&b, "f.txt", "b\n");
    lab.publish(&b);
    let all = lab.aigit(&lab.repo(), &["events", "--since", &last.to_string()]);
    let missed: Vec<i64> = all["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert!(missed.len() >= 4, "{all}");

    let addr = lab.start();
    let mut sse = Sse::open(addr, Some(last));
    let (seen, hello) = sse.until(SOON, |p| p.event == "hello");
    assert!(hello.is_some());
    let got: Vec<i64> = seen
        .iter()
        .filter(|p| p.event == "aigit")
        .map(|p| p.id.unwrap())
        .collect();
    assert_eq!(got, missed, "补上的正好是中间的那些，按顺序，不重");
    let (_, st) = sse.until(SOON, |p| p.event == "state");
    assert_eq!(
        st.unwrap().data["conflicts"].as_array().map(Vec::len),
        Some(1)
    );
    // 之后来的照常推，不把补过的再推一遍。
    lab.write(&a, "g.txt", "a\n");
    lab.publish(&a);
    let (between, ev) = sse.until(SOON, |p| p.event == "aigit");
    assert!(between.iter().all(|p| p.event != "aigit"));
    assert!(ev.unwrap().id.unwrap() > *missed.last().unwrap());
}

/// 只答本机的名字；`stop` 要口令；不是本机的地址不让听。
#[test]
fn only_local_names_and_addresses_are_served() {
    let lab = Lab::new("local");
    let addr = lab.start();
    let again = lab.web(&["start"]);
    assert_eq!(again["started"], false, "一个仓库一个服务：{again}");
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    use std::io::{Read, Write};
    stream
        .write_all(b"GET /api/state HTTP/1.1\r\nHost: evil.example\r\n\r\n")
        .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 403"), "{text}");
    let (code, _) = aigit_web::http::call(addr, "POST", "/api/stop", &[], SOON).unwrap();
    assert_eq!(code, 403);
    assert_eq!(lab.web(&["status"])["running"], true);
    assert_eq!(lab.web(&["stop"])["stopped"], true);

    lab.git(&lab.repo(), &["config", "aigit-web.listen", "0.0.0.0:7171"]);
    let (ok, r) = lab.try_aigit(&lab.repo(), &["web", "start"], None);
    assert!(!ok);
    assert_eq!(r["error"], "not_local", "{r}");
}
