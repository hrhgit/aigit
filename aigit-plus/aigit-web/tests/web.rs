//! 网页总览：`docs/plus/web.md` 的“要测的”1–4（第 5 条是第二版的）。

use crate::common::{self, Lab, Sse, get, get_json};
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
    lab.write(&c, "space and tab", "more\n");
    for d in [&a, &b, &c] {
        lab.publish(d);
    }
    // 别的机器上的一个改动：经请求接口记进来，目录在那台机器上。
    let (_, commit) = foreign_commit(&lab, &c);
    let req = json!({"protocol": 2, "op": "publish", "change": "f".repeat(32), "commit": commit, "title": "far away",
        "dir": {"machine": "far-machine", "path": "/far/w", "git_dir": "worktrees/w", "id": "e".repeat(32)}});
    let (ok, r) = lab.try_aigit(&lab.repo(), &["request"], Some(&req.to_string()));
    assert!(ok, "{r}");

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    assert_eq!(state["ok"], true);
    let list = dirs(&state);
    assert_eq!(dir_of(&list, &a)["files"], json!(["f.txt"]), "{state}");
    assert_eq!(
        dir_of(&list, &c)["files"],
        json!(["g.txt", "space and tab"])
    );
    assert_eq!(dir_of(&list, &c)["files_total"], 2);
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
    let (code, html) = get(addr, "/overview");
    assert_eq!(code, 200);
    assert!(html.contains("谁在改什么") && html.contains("/app.js"));
    let (js_code, js) = get(addr, "/app.js");
    assert_eq!(js_code, 200);
    assert!(
        js.contains(r#"rejected: "被拒""#) && !js.contains(r#"rejected: "退回""#),
        "app.js event kind label for rejected must be 被拒"
    );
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
    let plugins = lab.aigit(&lab.repo(), &["plugin", "ls"]);
    assert!(
        plugins["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["name"] != "web"),
        "start 不应再登记 aigit.onEvent：{plugins}"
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
    lab.fake_plugin("check-only", "unexpected status call");
    lab.aigit(&lab.repo(), &["plugin", "add", "check-only", "--pre-land"]);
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
    assert!(plugin("check-only").is_none(), "{state}");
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

#[test]
fn web_reads_the_agent_status_summary() {
    let lab = Lab::new("agent-summary");
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
case "$1 $2" in
  'status --summary')
    echo '{"ok":true,"installed":true,"dirs":[],"alarms":[],"held":[]}' ;;
  'status '*)
    echo '{"ok":false,"error":"usage","message":"需要 --summary"}'
    exit 1 ;;
  *) echo '{"ok":true,"turns":[],"sessions":[]}' ;;
esac
"#,
    );
    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let agent = state["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["name"] == "agent")
        .unwrap();
    assert_eq!(agent["state"], "ok", "{agent}");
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

fn page_token(addr: std::net::SocketAddr) -> String {
    let (code, html) = get(addr, "/overview");
    assert_eq!(code, 200);
    let at = html
        .find("name=\"aigit-web-token\" content=\"")
        .expect("页面里有口令");
    let rest = &html[at + "name=\"aigit-web-token\" content=\"".len()..];
    rest[..rest.find('"').unwrap()].to_string()
}

/// `POST /api/poke` 已移除；`POST /api/stop` 需要口令且防跨站来源（CSRF）。
#[test]
fn stop_requires_token_and_blocks_cross_origin_and_poke_is_removed() {
    let lab = Lab::new("stop-csrf");
    let addr = lab.start();
    let token = page_token(addr);

    let (code, body) = aigit_web::http::call(
        addr,
        "POST",
        "/api/poke",
        &[("X-Aigit-Web-Token", &token)],
        SOON,
    )
    .unwrap();
    assert_eq!(code, 404, "/api/poke 应已移除：{body}");

    let (code, body) = aigit_web::http::call(addr, "POST", "/api/stop", &[], SOON).unwrap();
    assert_eq!(code, 403, "无口令拒绝：{body}");
    let (code, body) = aigit_web::http::call(
        addr,
        "POST",
        "/api/stop",
        &[("X-Aigit-Web-Token", "wrong")],
        SOON,
    )
    .unwrap();
    assert_eq!(code, 403, "错口令拒绝：{body}");
    let (code, body) = aigit_web::http::call(
        addr,
        "POST",
        "/api/stop",
        &[
            ("Origin", "http://evil.example"),
            ("X-Aigit-Web-Token", &token),
        ],
        SOON,
    )
    .unwrap();
    assert_eq!(code, 403, "跨站 Origin 拒绝：{body}");
    let (code, body) = aigit_web::http::call(
        addr,
        "POST",
        "/api/stop",
        &[
            ("Sec-Fetch-Site", "cross-site"),
            ("X-Aigit-Web-Token", &token),
        ],
        SOON,
    )
    .unwrap();
    assert_eq!(code, 403, "cross-site 拒绝：{body}");
    let (code, body) = aigit_web::http::call(
        addr,
        "POST",
        "/api/stop",
        &[("X-Aigit-Web-Token", &token)],
        SOON,
    )
    .unwrap();
    assert_eq!(code, 200, "带正确口令放行：{body}");
}

/// 0 个客户端时暂停周期轮询，有 HTTP/SSE 请求时按需刷新；客户端断开后立刻归零并恢复暂停。
#[test]
fn zero_clients_skips_polling_and_refreshes_on_demand() {
    let lab = Lab::new("zero-poll");
    let count_file = lab.root.join("test-status-calls.log");
    let status_file = lab.root.join("test-status.json");
    let failing = json!({"ok": true, "installed": true, "configured": true, "last_tested": "m1", "last_passed": null,
        "running": null, "untested": {"count": 0}, "alarms": [], "held": [],
        "failures": [{"block": "all", "state": "failing", "culprit": null, "subsequent_failures": 1, "updated_at": 1}]});
    std::fs::write(&status_file, failing.to_string()).unwrap();
    let plugin = lab.root.join("bin").join("aigit-test");
    let script = format!(
        "#!/bin/sh\necho 1 >> '{}'\ncat '{}'\n",
        count_file.display(),
        status_file.display()
    );
    std::fs::write(&plugin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let calls = || {
        std::fs::read_to_string(&count_file)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };

    let addr = lab.start();
    let initial = calls();
    assert_eq!(initial, 1, "启动只抓一次初始快照");
    // 0 客户端等 2.2 秒（refresh=1s）：不应轮询。
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(calls(), initial, "0 客户端期间不得周期轮询");

    // 改插件状态后查 /api/state：按需刷新，读请求可以先返回上次的状态。
    let mut passing = failing.clone();
    passing["last_passed"] = json!("m1");
    passing["failures"] = json!([]);
    std::fs::write(&status_file, passing.to_string()).unwrap();
    aigit_plugin_kit::testing::wait_until("查总览后后台更新测试状态", SOON, || {
        get_json(addr, "/api/state")["main"]["tests"]["state"] == "pass"
    });
    let after_demand = calls();
    assert!(after_demand > initial, "按需刷新应触发拉取");

    // 打开 SSE 客户端：恢复周期轮询；断开后立刻 clients==0 并停止轮询。
    let sse = Sse::open(addr, None);
    let before_sse = calls();
    aigit_plugin_kit::testing::wait_until("有 SSE 客户端时恢复周期轮询", SOON, || {
        calls() > before_sse
    });
    drop(sse);
    // 等服务器检测到连接断开并清理客户端。
    aigit_plugin_kit::testing::wait_until(
        "服务器清理已断开的 SSE 客户端",
        SOON,
        || get_json(addr, "/api/health")["clients"] == 0,
    );
    let after_close = calls();
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(calls(), after_close, "所有客户端断开后应再次暂停周期轮询");
}

#[test]
fn slow_plugin_leaves_http_and_live_stream_readable_from_start_and_during_refresh() {
    let lab = Lab::new("slow-plugin");
    let entered = lab.root.join("entered");
    let release = lab.root.join("release");
    let plugin = lab.bin_dir.join("aigit-test");
    lab.write_exec(
        &plugin,
        &format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\necho '{{\"ok\":false,\"message\":\"test plugin unavailable\"}}'\nexit 1\n",
            entered.display(),
            release.display(),
        ),
    );
    let addr = lab.start_http();
    aigit_plugin_kit::testing::wait_until("等慢插件收到请求", SOON, || entered.exists());
    assert_eq!(get(addr, "/").0, 200);
    assert_eq!(get_json(addr, "/api/work")["loading"], true);
    let mut stream = Sse::open(addr, None);
    let (_, loading) = stream.until(SOON, |p| p.event == "state");
    assert_eq!(loading.unwrap().data["loading"], true);
    std::fs::write(&release, "").unwrap();
    let (_, state) = stream.until(SOON, |p| {
        p.event == "state" && p.data["errors"].as_array().is_some_and(|e| !e.is_empty())
    });
    let state = state.expect("插件错误应单独显示");
    assert!(
        state.data["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["what"] == "test status"),
        "{state:?}"
    );
    let first_work = stream.until(SOON, |p| {
        p.event == "work" && get_json(addr, "/api/work")["loading"] != true
    });
    assert!(first_work.1.is_some(), "工作记录也应继续更新");

    std::fs::remove_file(&entered).unwrap();
    std::fs::remove_file(&release).unwrap();
    aigit_plugin_kit::testing::wait_until("等慢插件下一次刷新", SOON, || entered.exists());
    assert_eq!(get_json(addr, "/api/state"), state.data);
    assert_ne!(get_json(addr, "/api/work")["loading"], true);
    let mut another = Sse::open(addr, None);
    let (_, cached) = another.until(SOON, |p| p.event == "state");
    assert_eq!(cached.unwrap().data, state.data);
    std::fs::write(&release, "").unwrap();
}

/// 从可删除的附属 worktree 里启动 `aigit web start`，删掉该 worktree 后服务仍正常运行。
#[test]
fn started_from_removable_worktree_survives_worktree_removal() {
    let lab = Lab::new("wt-cwd");
    let wt = lab.connect("ephemeral");
    let r = lab.aigit(&wt, &["web", "start"]);
    assert_eq!(r["started"], true, "{r}");
    let addr: std::net::SocketAddr = r["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();

    // 删掉启动时所在的附属 worktree（先等后台 runner 结束）。
    lab.settle();
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    assert!(!wt.exists());

    // 再建一个 worktree 发版，服务不报 ENOENT 且按需刷新看到改动。
    let b = lab.connect("survivor");
    lab.write(&b, "f.txt", "alive\n");
    lab.publish(&b);
    let mut state = Value::Null;
    aigit_plugin_kit::testing::wait_until("启动目录移除后仍能刷新", SOON, || {
        state = get_json(addr, "/api/state");
        dir_of(&dirs(&state), &b)["files"] == json!(["f.txt"])
    });
    assert_eq!(state["ok"], true, "{state}");
    assert_eq!(
        state["errors"],
        json!([]),
        "删掉原 worktree 后不能报错：{state}"
    );
    assert_eq!(dir_of(&dirs(&state), &b)["files"], json!(["f.txt"]));
}

/// 已关闭落地的三段名字与超出 landings 窗口的 culprit 归因。
#[test]
fn closed_landing_who_and_old_culprit_are_shown() {
    let lab = Lab::new("who-culprit");
    lab.git(&lab.repo(), &["config", "aigit.machineName", "workbox"]);
    lab.git(&lab.repo(), &["config", "aigit-web.landings", "1"]);

    // 第一次落地（带 AIGIT_AGENT），落地后改动保持打开（或再发第二版）；另一次落地并关闭。
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "first\n");
    let (_, _) = lab.try_aigit(&a, &["publish"], None);
    let (_, _) = lab.try_aigit(&a, &["land"], None);
    lab.settle();
    let old_landing = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let a_change = lab.aigit(&lab.repo(), &["ls", "--all"])["changes"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // 让 a 的改动保持开着以便充当 fixer（再改一笔重新打开，或者直接看第二笔关闭的落地）。
    let b = lab.connect("b");
    lab.write(&b, "g.txt", "second\n");
    // 用带 AIGIT_AGENT 的子进程发布并落地，然后关闭改动 b。
    let mut cmd = std::process::Command::new(common::aigit_bin());
    cmd.current_dir(&b)
        .args(["land", "--json"])
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("AIGIT_AGENT", "claude/abcd1234")
        .env_remove("AIGIT_DIR");
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    lab.settle();
    let _ = lab.try_aigit(&b, &["close"], None);

    // 假装 aigit-test 指认超出 landings=1 窗口的 old_landing 为 culprit。
    lab.fake_plugin(
        "test",
        &json!({
            "ok": true, "installed": true, "configured": true,
            "last_tested": lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]),
            "last_passed": null, "running": null, "untested": {"count": 0},
            "alarms": [], "held": [],
            "failures": [{
                "block": "unit", "state": "failing",
                "culprit": {"commit": old_landing, "change": a_change, "dir": a.to_string_lossy(), "external": false},
                "subsequent_failures": 3, "updated_at": 20
            }]
        })
        .to_string(),
    );

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    // 1. 已关闭的最近落地保留完整三段名字。
    let latest = &state["main"]["landings"][0];
    assert_eq!(latest["who"]["machine"], "workbox", "{latest}");
    assert_eq!(latest["who"]["agent"], "claude/abcd1234", "{latest}");
    assert_eq!(latest["who_text"], "tester@workbox/claude#abcd", "{latest}");

    // 2. 超出 landings=1 窗口的旧 culprit 也能对上改动。
    let cl = &state["main"]["tests"]["failures"][0]["culprit_landing"];
    assert_eq!(cl["commit"], old_landing, "{cl}");
    assert_eq!(cl["change"]["change"], a_change, "{cl}");
}

/// 0 个本机开放改动时，本机机器仍从内核拿到真实 `machine_id`，且未知机器改动不会被 `None == None` 误标 `local: true`。
#[test]
fn fresh_repo_with_zero_open_changes_reports_local_machine_id_and_separates_unknown() {
    let lab = Lab::new("fresh-machine-id");
    let idle = lab.connect("idle");
    let (_, commit) = foreign_commit(&lab, &idle);
    // 手工经请求接口记进一个无 dir（未知机器）的改动。
    let req = json!({"protocol": 2, "op": "publish", "change": "f".repeat(32), "commit": commit, "title": "orphan"});
    let (ok, r) = lab.try_aigit(&lab.repo(), &["request"], Some(&req.to_string()));
    assert!(ok, "{r}");

    let main_req = lab.try_aigit(
        &lab.repo(),
        &["request"],
        Some(r#"{"protocol":2,"op":"main"}"#),
    );
    assert!(main_req.0, "{}", main_req.1);
    let want_machine = main_req.1["machine"]
        .as_str()
        .expect("内核 main 请求应给出 machine")
        .to_string();

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let machines = state["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2, "本机和未知机器必须分开列：{state}");
    let local = machines.iter().find(|m| m["local"] == true).unwrap();
    assert_eq!(local["machine"], want_machine.as_str(), "{local}");
    assert_eq!(local["dirs"].as_array().unwrap().len(), 1);
    assert_eq!(local["dirs"][0]["dir"], idle.to_string_lossy().as_ref());

    let unknown = machines.iter().find(|m| m["local"] == false).unwrap();
    assert_eq!(unknown["machine"], Value::Null, "{unknown}");
    assert_eq!(unknown["dirs"].as_array().unwrap().len(), 1);
    assert_eq!(unknown["dirs"][0]["change"], "f".repeat(32));
}
