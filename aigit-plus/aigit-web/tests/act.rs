//! 网页上动手：`docs/plus/web.md` 要测的第 5 条，口令和来源不对时拒绝，命令失败时页面拿到原因。

mod common;

use common::{Lab, Sse, get, get_json};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

const SOON: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(150);

/// 页面拿口令的办法：从发给它的 HTML 里读。
fn page_token(addr: SocketAddr) -> String {
    let (code, html) = get(addr, "/");
    assert_eq!(code, 200);
    let at = html
        .find("name=\"aigit-web-token\" content=\"")
        .expect("页面里有口令");
    let rest = &html[at + "name=\"aigit-web-token\" content=\"".len()..];
    rest[..rest.find('"').unwrap()].to_string()
}

/// 像页面那样发 `POST /api/do`。
fn act(addr: SocketAddr, token: &str, body: &Value) -> (u16, Value) {
    let headers = [
        ("Origin", "http://127.0.0.1"),
        ("Content-Type", "application/json"),
        ("X-Aigit-Web-Token", token),
    ];
    act_with(addr, &headers, body)
}

fn act_with(addr: SocketAddr, headers: &[(&str, &str)], body: &Value) -> (u16, Value) {
    let text = body.to_string();
    let (code, out) =
        aigit_web::http::send(addr, "POST", "/api/do", headers, text.as_bytes(), LONG).unwrap();
    (code, serde_json::from_str(&out).unwrap_or(Value::Null))
}

fn main_tree(lab: &Lab) -> String {
    lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main^{tree}"])
}

fn main_subject(lab: &Lab) -> String {
    lab.git(
        &lab.repo(),
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    )
}

/// 目录 `a` 改了 `f.txt`、加了 `new.txt`，记下一版。给出改动号和那一版。
fn one_change(lab: &Lab) -> (std::path::PathBuf, String, String) {
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "from a\n");
    lab.write(&a, "new.txt", "new\n");
    let change = lab.publish(&a);
    let shown = lab.aigit(&lab.repo(), &["show", &change]);
    let version = shown["version"]["commit"].as_str().unwrap().to_string();
    (a, change, version)
}

fn last_event(lab: &Lab) -> i64 {
    lab.aigit(&lab.repo(), &["plugin", "ls"])["last_event"]
        .as_i64()
        .unwrap()
}

/// 要测的 5：网页上点落地，和命令行 `aigit land` 结果一样：主干的内容、落地提交的说明、
/// 改动落地的次数、内核记下的事件，一样。页面随事件收到落地。
#[test]
fn landing_from_the_page_is_the_same_as_aigit_land() {
    let by_cli = Lab::new("land-cli");
    let (a, change, _) = one_change(&by_cli);
    let (ok, r) = by_cli.try_aigit(&a, &["land"], None);
    assert!(ok, "{r}");
    let cli_kinds = kinds(&by_cli, &change);

    let by_web = Lab::new("land-web");
    let (_, change, version) = one_change(&by_web);
    let addr = by_web.start();
    let token = page_token(addr);
    let mut sse = Sse::open(addr, None);
    sse.until(SOON, |p| p.event == "state");
    let (code, out) = act(
        addr,
        &token,
        &json!({"op": "land", "change": change, "version": version}),
    );
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["entry"]["state"], "landed", "{out}");
    assert_eq!(
        out["answer"]["op"],
        Value::Null,
        "answer 是命令的回答原样：{out}"
    );
    assert_eq!(out["answer"]["entry"], out["entry"]["entry"]);
    let (_, landed) = sse.until(SOON, |p| p.event == "aigit" && p.data["kind"] == "landed");
    assert!(landed.is_some(), "落地随事件推到页面");

    assert_eq!(main_tree(&by_web), main_tree(&by_cli), "主干的内容一样");
    assert_eq!(
        main_subject(&by_web),
        main_subject(&by_cli),
        "落地提交的说明一样"
    );
    let landed_count = |lab: &Lab| {
        lab.aigit(&lab.repo(), &["show", &change_of(lab)])["landed"]
            .as_array()
            .map(Vec::len)
    };
    assert_eq!(landed_count(&by_web), landed_count(&by_cli));
    assert_eq!(kinds(&by_web, &change), cli_kinds, "内核记下的事件一样");
}

fn change_of(lab: &Lab) -> String {
    let all = lab.aigit(&lab.repo(), &["ls", "--all"]);
    all["changes"][0]["id"].as_str().unwrap().to_string()
}

/// 这个改动的事件种类，按顺序；只到落地为止（命令行 land 之后还会 sync 那个目录）。
fn kinds(lab: &Lab, change: &str) -> Vec<String> {
    let all = lab.aigit(&lab.repo(), &["events", "--since", "0"]);
    let mut out = vec![];
    for e in all["events"].as_array().unwrap() {
        if e["change"] == change {
            let kind = e["kind"].as_str().unwrap().to_string();
            let done = kind == "landed";
            out.push(kind);
            if done {
                break;
            }
        }
    }
    out
}

/// 口令或来源不对时拒绝，什么都不做：主干不动、不排队、没有新事件。
#[test]
fn wrong_token_or_origin_is_refused_and_nothing_happens() {
    let lab = Lab::new("guard");
    let (_, change, version) = one_change(&lab);
    let addr = lab.start();
    let token = page_token(addr);
    let (tree, seq) = (main_tree(&lab), last_event(&lab));
    let body = json!({"op": "land", "change": change, "version": version});
    let ct = ("Content-Type", "application/json");
    let origin = ("Origin", "http://127.0.0.1");
    let good = ("X-Aigit-Web-Token", token.as_str());
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("token", vec![origin, ct]),
        ("token", vec![origin, ct, ("X-Aigit-Web-Token", "0123")]),
        ("origin", vec![ct, good]),
        ("origin", vec![("Origin", "http://evil.example"), ct, good]),
        (
            "origin",
            vec![origin, ct, good, ("Sec-Fetch-Site", "cross-site")],
        ),
        (
            "content_type",
            vec![origin, ("Content-Type", "text/plain"), good],
        ),
    ];
    for (want, headers) in cases {
        let (code, out) = act_with(addr, &headers, &body);
        assert_eq!(code, 403, "{headers:?}: {out}");
        assert_eq!(out["error"], want, "{headers:?}: {out}");
    }
    // 别的网站借 DNS 重绑定来：Host 是它的域名。
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    use std::io::{Read, Write};
    let text = body.to_string();
    let raw = format!(
        "POST /api/do HTTP/1.1\r\nHost: evil.example:7171\r\nOrigin: http://evil.example:7171\r\n\
         Content-Type: application/json\r\nX-Aigit-Web-Token: {token}\r\nContent-Length: {}\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(raw.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    // 动手的接口只收 POST；页面不让别的网页嵌进去。
    assert_eq!(get(addr, "/api/do").0, 405);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(main_tree(&lab), tree, "主干没动");
    assert_eq!(last_event(&lab), seq, "没有新事件");
    let queue = get_json(addr, "/api/state")["main"]["queue"].clone();
    assert_eq!(queue, json!([]), "没排队");
    // 口令对了才做。
    let (_, out) = act(addr, &token, &body);
    assert_eq!(out["ok"], true, "{out}");
    assert_ne!(main_tree(&lab), tree);
}

/// 命令失败时，页面拿到原因：落地被退回（和主干冲突）、命令自己报错、请求不对。撤回也走
/// 同一个接口，成了主干退回原来的内容。
#[test]
fn when_a_command_fails_the_page_gets_the_reason() {
    let lab = Lab::new("fail");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let tree = main_tree(&lab);
    lab.write(&a, "f.txt", "from a\n");
    let ca = lab.publish(&a);
    lab.write(&b, "f.txt", "from b\n");
    let cb = lab.publish(&b);
    let addr = lab.start();
    let token = page_token(addr);

    let (_, out) = act(addr, &token, &json!({"op": "land", "change": ca}));
    assert_eq!(out["ok"], true, "没给版本就落最新的一版：{out}");
    let landing = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let (code, out) = act(addr, &token, &json!({"op": "land", "change": cb}));
    assert_eq!(code, 200);
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(out["error"], "rejected");
    assert_eq!(out["entry"]["reason"], "conflict", "{out}");
    assert!(out["message"].as_str().unwrap().contains("冲突"), "{out}");
    let rejected = out["entry"]["entry"].clone();

    let (_, out) = act(addr, &token, &json!({"op": "retry", "entry": 999}));
    assert_eq!(
        (out["ok"].clone(), out["error"].clone()),
        (json!(false), json!("not_found")),
        "{out}"
    );
    assert!(
        out["message"].as_str().unwrap().contains("999"),
        "命令的原话：{out}"
    );
    assert_eq!(out["command"], "aigit queue retry 999");
    let (_, out) = act(addr, &token, &json!({"op": "cancel", "entry": 999}));
    assert_eq!(out["ok"], false, "{out}");
    // 已经退回的请求取消不了：命令退出码 1、不带话，页面照样拿到原因。
    let (_, out) = act(addr, &token, &json!({"op": "cancel", "entry": rejected}));
    assert_eq!(out["ok"], false, "{out}");
    assert!(
        out["message"].as_str().unwrap().contains("rejected"),
        "{out}"
    );

    for bad in [
        json!({"op": "land", "change": "--to=HEAD"}),
        json!({"op": "explode"}),
        json!({"op": "tell", "dir": "/nowhere", "text": "hi"}),
        json!({"op": "tell", "dir": a.to_string_lossy(), "text": "  "}),
    ] {
        let (code, out) = act(addr, &token, &bad);
        assert_eq!(code, 400, "{bad}: {out}");
        assert_eq!(out["error"], "usage");
        assert!(out["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    // 撤回落地：成了，主干的内容回到原来。
    let (_, out) = act(addr, &token, &json!({"op": "revert", "landing": landing}));
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["entry"]["state"], "landed", "{out}");
    assert_eq!(main_tree(&lab), tree);
}

/// 给某个目录挂一句话：调 `aigit -C <目录> agent tell`，每句话一个新键；没装 aigit-agent
/// 时报出原因。
#[test]
fn a_note_for_a_dir_goes_through_agent_tell() {
    let lab = Lab::new("tell");
    let a = lab.connect("a");
    let addr = lab.start();
    let token = page_token(addr);
    let body = json!({"op": "tell", "dir": a.to_string_lossy(), "text": "先别动 f.txt", "paths": ["f.txt"]});
    let (_, out) = act(addr, &token, &body);
    assert_eq!(out["ok"], false, "没装 aigit-agent：{out}");
    assert!(
        out["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{out}"
    );

    let log = fake_agent(&lab);
    let (_, out) = act(addr, &token, &body);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["answer"]["waiting"], true);
    let args = std::fs::read_to_string(&log).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args[0], "tell");
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--key" && w[1].starts_with("web-")),
        "{args:?}"
    );
    assert!(
        args.contains(&"--todo") && args.windows(2).any(|w| w == ["--paths-from", "-"]),
        "{args:?}"
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--text", "aigit-web：先别动 f.txt"]),
        "{args:?}"
    );
    let stdin = std::fs::read_to_string(log.with_extension("stdin")).unwrap();
    assert_eq!(stdin, "f.txt\n");
    let cwd = std::fs::read_to_string(log.with_extension("cwd")).unwrap();
    assert_eq!(
        Path::new(cwd.trim()).canonicalize().unwrap(),
        a.canonicalize().unwrap()
    );
}

/// 一个假的 `aigit-agent`：`tell` 把参数、标准输入和所在目录记下来，回答成了；`status` 说没装。
fn fake_agent(lab: &Lab) -> std::path::PathBuf {
    let log = lab.root.join("agent-args.txt");
    let path = lab.root.join("bin").join("aigit-agent");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\ntell) printf '%s\\n' \"$@\" > '{log}'; cat > '{stdin}'; pwd > '{cwd}'; \
         echo '{{\"ok\":true,\"waiting\":true}}' ;;\n*) echo '{{\"ok\":true,\"installed\":false}}' ;;\nesac\n",
        log = log.display(),
        stdin = log.with_extension("stdin").display(),
        cwd = log.with_extension("cwd").display()
    );
    lab.write_exec(&path, &script);
    log
}

/// 回归 #33：`aigit web start` 之后，再把插件装进不在 `PATH` 里的目录：
/// 未配 `aigit.pluginPath` 时网页落地和挂话都报“没有找到程序”并提示配 `aigit.pluginPath`（不再要求重启）；
/// 配好 `git config --add aigit.pluginPath <目录>` 后无需重启服务，落地能成、`aigit-gate` 跑过，挂话与插件状态探测立即可用。
#[test]
fn plugin_installed_after_start_hints_and_works_with_plugin_path() {
    let lab = Lab::new("late-plugin");
    let (a, change, version) = one_change(&lab);
    let addr = lab.start();
    let token = page_token(addr);

    let extra_gate = lab.root.join("extra-gate");
    let extra_agent = lab.root.join("extra-agent");
    let ran_flag = lab.root.join("gate-ran.txt");
    lab.write_exec(
        extra_gate.join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; echo ok > '{}'; echo '{{\"decision\":\"allow\"}}' ;;\nstatus|--json) echo '{{\"ok\":true,\"installed\":true,\"alarms\":[],\"held\":[]}}' ;;\n*) cat > /dev/null ;;\nesac\n",
            ran_flag.display()
        ),
    );
    lab.write_exec(
        extra_agent.join("aigit-agent"),
        "#!/bin/sh\ncase \"$1\" in\ntell) echo '{\"ok\":true,\"waiting\":true}' ;;\n*) echo '{\"ok\":true,\"installed\":false}' ;;\nesac\n",
    );
    lab.aigit(&lab.repo(), &["plugin", "add", "gate", "--pre-land"]);

    // 未配 `aigit.pluginPath`：找不到 `aigit-gate` 与 `aigit-agent`，报错指向 `aigit.pluginPath`，不再要求重启。
    let (code, out) = act(
        addr,
        &token,
        &json!({"op": "land", "change": change, "version": version}),
    );
    assert_eq!(
        (code, out["ok"].clone(), out["error"].clone()),
        (200, json!(false), json!("rejected")),
        "{out}"
    );
    let msg = out["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("没有找到程序")
            && msg.contains("git config --add aigit.pluginPath")
            && !msg.contains("aigit-web.path")
            && !msg.contains("aigit web stop"),
        "应保留原话并提示配 aigit.pluginPath 且不要求重启：{out}"
    );
    assert!(!ran_flag.exists(), "没找到程序时插件不该跑过");

    let tell_body = json!({"op": "tell", "dir": a.to_string_lossy(), "text": "hello"});
    let (_, tell_out) = act(addr, &token, &tell_body);
    let tell_msg = tell_out["message"].as_str().unwrap_or("");
    assert_eq!(tell_out["ok"], false, "{tell_out}");
    assert!(
        tell_msg.contains("没有找到程序")
            && tell_msg.contains("git config --add aigit.pluginPath")
            && !tell_msg.contains("aigit-web.path")
            && !tell_msg.contains("aigit web stop"),
        "挂话找不到插件时也应提示配 aigit.pluginPath 且不要求重启：{tell_out}"
    );

    // 配上多值 `aigit.pluginPath` 后，不重启服务（哪怕 watch 里先起的 `aigit events` 醒来抢先踢处理程序），
    // 落地也能成、`aigit-gate` 跑过，挂话与插件状态探测立即可用。
    for dir in [&extra_gate, &extra_agent] {
        lab.git(
            &lab.repo(),
            &["config", "--add", "aigit.pluginPath", dir.to_str().unwrap()],
        );
    }
    let (code, out) = act(
        addr,
        &token,
        &json!({"op": "land", "change": change, "version": version}),
    );
    assert_eq!(
        (code, out["ok"].clone(), out["entry"]["state"].clone()),
        (200, json!(true), json!("landed")),
        "{out}"
    );
    assert!(ran_flag.exists(), "aigit-gate 应实际被 pre-land 调起");

    let (_, tell_out) = act(addr, &token, &tell_body);
    assert_eq!(
        tell_out["ok"], true,
        "多值 aigit.pluginPath 应找到 aigit-agent：{tell_out}"
    );

    let state = get_json(addr, "/api/state");
    let gate_row = state["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "gate")
        .unwrap_or_else(|| panic!("plugins 里应有 gate：{state}"));
    assert_eq!(gate_row["state"], "ok", "{gate_row}");
}

/// 处理程序由一个 `PATH` 里没有插件目录的普通 `aigit` 命令踢起来，照样经 `aigit.pluginPath` 找到插件。
#[test]
fn runner_kicked_by_ordinary_aigit_command_finds_plugin_via_plugin_path() {
    let lab = Lab::new("kick-ordinary-plugin-path");
    let repo = lab.repo();
    let (a, _change, _version) = one_change(&lab);

    let extra_gate = lab.root.join("extra-gate");
    let ran_flag = lab.root.join("ordinary-gate-ran.txt");
    lab.write_exec(
        extra_gate.join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; echo ok > '{}'; echo '{{\"decision\":\"allow\"}}' ;;\n*) cat > /dev/null ;;\nesac\n",
            ran_flag.display()
        ),
    );
    lab.aigit(&repo, &["plugin", "add", "gate", "--pre-land"]);
    lab.git(
        &repo,
        &[
            "config",
            "--add",
            "aigit.pluginPath",
            extra_gate.to_str().unwrap(),
        ],
    );

    // 用 `AIGIT_NO_RUNNER=1` 入队但不启动处理程序。
    let no_runner = [("AIGIT_NO_RUNNER", "1")];
    let enq = lab.exec(
        &lab.aigit,
        &a,
        &["land", "--no-wait", "--json"],
        &no_runner,
        None,
    );
    assert_eq!(enq.code, 0, "入队失败：{} {}", enq.out, enq.err);
    let entry_id = enq.json["entry"]["entry"]
        .as_i64()
        .unwrap_or_else(|| panic!("缺 entry id：{}", enq.out));
    assert!(!ran_flag.exists(), "未启动处理程序前 aigit-gate 不应跑过");

    // 由一个 `PATH` 里没有 `extra_gate` 的普通 `aigit ls` 踢起后台处理程序。
    let kicked = lab.aigit(&repo, &["ls"]);
    assert!(kicked["changes"].is_array(), "{kicked}");

    let ask = json!({"protocol": 2, "op": "queue", "entry": entry_id}).to_string();
    let final_entry = aigit_plugin_kit::testing::wait_for_ok(
        "普通 aigit 命令踢起的处理程序通过 aigit.pluginPath 完成落地",
        || {
            let res = lab.exec(
                &lab.aigit,
                &repo,
                &["request", "--json"],
                &no_runner,
                Some(ask.as_bytes()),
            );
            let entry = res.json["entries"][0].clone();
            let st = entry["state"].as_str().unwrap_or("");
            if st == "queued" {
                Err(format!("state={st} {}", res.json))
            } else {
                Ok(entry)
            }
        },
    );
    assert_eq!(
        final_entry["state"], "landed",
        "普通命令踢起的处理程序应经 aigit.pluginPath 找到 aigit-gate：{final_entry}"
    );
    assert!(ran_flag.exists(), "aigit-gate 应实际跑过");
}

/// 等与不等两条路径回给页面的 `entry` 都是同一种命令行形状（字段键完全相同，含 `main_at`、`updated`、`detail`）。
#[test]
fn waited_and_immediate_action_entries_share_the_same_cli_keys() {
    let keys = |v: &Value| -> std::collections::BTreeSet<String> {
        v.as_object()
            .unwrap_or_else(|| panic!("entry 应是对象：{v}"))
            .keys()
            .cloned()
            .collect()
    };

    let lab = Lab::new("entry-shape");
    let (a, c1, v1) = one_change(&lab);
    let addr = lab.start();
    let token = page_token(addr);

    // 1. 不等路径：无 pre-land，enqueue 当场落地，entry 仍经命令行读成命令行形状。
    let (code, imm) = act(
        addr,
        &token,
        &json!({"op": "land", "change": c1, "version": v1}),
    );
    assert_eq!((code, imm["ok"].clone()), (200, json!(true)), "{imm}");
    assert_eq!(imm["answer"]["state"], "landed", "{imm}");
    assert_eq!(imm["entry"]["state"], "landed", "{imm}");
    let imm_keys = keys(&imm["entry"]);
    for want in ["main_at", "updated", "detail"] {
        assert!(imm_keys.contains(want), "缺命令行字段 {want}：{imm}");
    }
    assert!(!imm_keys.contains("ok"), "entry 不应混入 ok：{imm}");

    // 2. 不等路径的 revert：同样与上面键完全相同。
    let landing1 = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let (code, rev_imm) = act(addr, &token, &json!({"op": "revert", "landing": landing1}));
    assert_eq!(
        (code, rev_imm["ok"].clone()),
        (200, json!(true)),
        "{rev_imm}"
    );
    assert_eq!(rev_imm["entry"]["state"], "landed", "{rev_imm}");
    assert_eq!(keys(&rev_imm["entry"]), imm_keys, "revert 不等路径键应一致");

    // 3. 装一个可切换结论的 pre-land，让 land 进入 queued 并走 queue wait 等路径。
    let mode_file = lab.root.join("gate-mode.txt");
    std::fs::write(&mode_file, "allow").unwrap();
    lab.write_exec(
        lab.root.join("bin").join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; m=$(cat '{}'); \
             if [ \"$m\" = \"pending\" ]; then echo '{{\"decision\":\"pending\",\"reason\":\"等人工确认\"}}'; \
             else echo '{{\"decision\":\"allow\"}}'; fi ;;\n\
             *) echo '{{\"ok\":true,\"installed\":false}}' ;;\nesac\n",
            mode_file.display()
        ),
    );
    lab.aigit(&lab.repo(), &["plugin", "add", "gate", "--pre-land"]);

    // 3a. 等路径落地：answer 是 queued，经 queue wait 等到 landed。
    lab.write(&a, "f.txt", "waited-allow\n");
    let c2 = lab.publish(&a);
    let (code, waited) = act(addr, &token, &json!({"op": "land", "change": c2}));
    assert_eq!((code, waited["ok"].clone()), (200, json!(true)), "{waited}");
    assert_eq!(waited["answer"]["state"], "queued", "{waited}");
    assert_eq!(waited["entry"]["state"], "landed", "{waited}");
    assert_eq!(
        keys(&waited["entry"]),
        imm_keys,
        "等与不等路径 entry 键必须相同"
    );

    // 3b. 等路径返回 waiting：detail.message 由命令行填好，retry 后再落地键同样一致。
    std::fs::write(&mode_file, "pending").unwrap();
    lab.write(&a, "f.txt", "waited-pending\n");
    let c3 = lab.publish(&a);
    let (code, waiting) = act(addr, &token, &json!({"op": "land", "change": c3}));
    assert_eq!(
        (code, waiting["ok"].clone()),
        (200, json!(true)),
        "{waiting}"
    );
    assert_eq!(waiting["entry"]["state"], "waiting", "{waiting}");
    assert!(
        waiting["entry"]["detail"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("等人工确认")),
        "waiting 的 detail.message 应已由命令行填好：{waiting}"
    );
    assert!(
        waiting["message"]
            .as_str()
            .is_some_and(|m| m.contains("等人工确认")),
        "{waiting}"
    );
    assert_eq!(
        keys(&waiting["entry"]),
        imm_keys,
        "waiting 路径 entry 键必须相同"
    );

    let wait_id = waiting["entry"]["entry"].as_i64().unwrap();
    std::fs::write(&mode_file, "allow").unwrap();
    let (code, retried) = act(addr, &token, &json!({"op": "retry", "entry": wait_id}));
    assert_eq!(
        (code, retried["ok"].clone()),
        (200, json!(true)),
        "{retried}"
    );
    assert_eq!(retried["entry"]["state"], "landed", "{retried}");
    assert_eq!(
        keys(&retried["entry"]),
        imm_keys,
        "retry 路径 entry 键必须相同"
    );
}
