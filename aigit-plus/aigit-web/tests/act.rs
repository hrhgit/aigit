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

/// 远端机器上的改动挂话：传 `change` 自动经 `aigit upstream at <change> --stdin --json -- agent tell …` 放进信箱。
#[test]
fn a_note_for_a_remote_change_goes_through_upstream_at() {
    let lab = Lab::new("tell-remote");
    let w = lab.connect("w");
    let main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    lab.write(&w, "f.txt", "remote\n");
    lab.git(&w, &["add", "-A"]);
    let tree = lab.git(&w, &["write-tree"]);
    let far_change = "0123456789abcdef0123456789abcdef";
    let msg = format!("remote change\n\nAigit-Change: {far_change}\n");
    let commit = lab.git(&w, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let pub_req = json!({
        "op": "publish",
        "change": far_change,
        "commit": commit,
        "dir": {"machine": "other-machine", "path": "/far/w", "git_dir": "worktrees/w", "id": "rid"}
    })
    .to_string();
    let (ok, pub_out) = lab.try_aigit(&lab.repo(), &["request"], Some(pub_req.as_bytes()));
    assert!(ok, "{pub_out}");

    let up_log = lab.root.join("upstream-args.txt");
    let up_stdin = lab.root.join("upstream-stdin.txt");
    write_exec(
        &lab.root.join("bin").join("aigit-upstream"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\nat) printf '%s\\n' \"$@\" > '{}'; cat > '{}'; \
             echo '{{\"ok\":true,\"ran\":false,\"mail\":7,\"machine\":\"other-machine\",\"dir\":\"/far/w\"}}' ;;\n\
             *) echo '{{\"ok\":true,\"installed\":true,\"alarms\":[],\"held\":[]}}' ;;\nesac\n",
            up_log.display(),
            up_stdin.display()
        ),
    );

    let addr = lab.start();
    let token = page_token(addr);
    let body =
        json!({"op": "tell", "change": far_change, "text": "远端请修 f.txt", "paths": ["f.txt"]});
    let (code, out) = act(addr, &token, &body);
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["answer"]["mail"], 7, "{out}");
    let args: Vec<String> = std::fs::read_to_string(&up_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        &args[..6],
        ["at", far_change, "--stdin", "--json", "--", "agent"]
    );
    assert!(
        args.windows(2).any(|w| w == ["--paths-from", "-"]),
        "{args:?}"
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--text", "aigit-web：远端请修 f.txt"]),
        "{args:?}"
    );
    assert_eq!(std::fs::read_to_string(&up_stdin).unwrap(), "f.txt\n");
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
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    log
}

fn write_exec(path: &Path, script: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// 等上一次 `aigit queue run` 放开队列与运行锁并退出，避免旧 PATH 的 runner 顺手接走下一条请求。
fn wait_runner_idle(lab: &Lab) {
    let data = lab.repo().join(".git").join("aigit");
    let deadline = std::time::Instant::now() + SOON;
    for name in ["queue.lock", "runner.lock"] {
        let path = data.join(name);
        while std::time::Instant::now() < deadline {
            let Ok(f) = std::fs::File::options().write(true).open(&path) else {
                break;
            };
            if f.try_lock().is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// 回归 #33：`aigit web start` 之后，再把插件装进启动时 `PATH` 里没有的目录：
/// 未配 `aigit-web.path` 时网页落地和挂话都报“没有找到程序”并附带可操作提示；配好
/// 多值 `aigit-web.path` 后无需重启服务，网页落地、挂话与插件状态探测立即可用。
#[test]
fn plugin_installed_after_start_hints_and_works_with_web_path() {
    let lab = Lab::new("late-plugin");
    let (a, change, version) = one_change(&lab);
    let addr = lab.start();
    let token = page_token(addr);

    let extra_gate = lab.root.join("extra-gate");
    let extra_agent = lab.root.join("extra-agent");
    let ran_flag = lab.root.join("gate-ran.txt");
    write_exec(
        &extra_gate.join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; echo ok > '{}'; echo '{{\"decision\":\"allow\"}}' ;;\nstatus|--json) echo '{{\"ok\":true,\"installed\":true,\"alarms\":[],\"held\":[]}}' ;;\n*) cat > /dev/null ;;\nesac\n",
            ran_flag.display()
        ),
    );
    write_exec(
        &extra_agent.join("aigit-agent"),
        "#!/bin/sh\ncase \"$1\" in\ntell) echo '{\"ok\":true,\"waiting\":true}' ;;\n*) echo '{\"ok\":true,\"installed\":false}' ;;\nesac\n",
    );
    lab.aigit(&lab.repo(), &["plugin", "add", "gate", "--pre-land"]);

    // 未配 `aigit-web.path`：找不到 `aigit-gate` 与 `aigit-agent`，报错附带可操作提示。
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
            && msg.contains("aigit-web.path")
            && msg.contains("aigit web stop"),
        "应保留原话并提示可配 aigit-web.path 或重启服务：{out}"
    );
    assert!(!ran_flag.exists(), "没找到程序时插件不该跑过");

    let tell_body = json!({"op": "tell", "dir": a.to_string_lossy(), "text": "hello"});
    let (_, tell_out) = act(addr, &token, &tell_body);
    let tell_msg = tell_out["message"].as_str().unwrap_or("");
    assert_eq!(tell_out["ok"], false, "{tell_out}");
    assert!(
        tell_msg.contains("没有找到程序")
            && tell_msg.contains("aigit-web.path")
            && tell_msg.contains("aigit web stop"),
        "挂话找不到插件时也应附带提示：{tell_out}"
    );

    // 配上多值 `aigit-web.path` 后，等上一次用旧 PATH 启动的 `aigit queue run` 退出，
    // 不重启 `aigit-web` 即可落地、挂话并探测到插件状态。
    for dir in [&extra_gate, &extra_agent] {
        lab.git(
            &lab.repo(),
            &["config", "--add", "aigit-web.path", dir.to_str().unwrap()],
        );
    }
    wait_runner_idle(&lab);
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
        "多值 aigit-web.path 应找到 aigit-agent：{tell_out}"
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

/// `aigit-web.path` 写了相对路径时，运行期动手、总览 `errors` 和重新启动服务都显式报 `config` 错。
#[test]
fn relative_web_path_is_rejected_at_runtime_and_start() {
    let lab = Lab::new("bad-web-path");
    let a = lab.connect("a");
    let addr = lab.start();
    let token = page_token(addr);

    lab.git(&lab.repo(), &["config", "--add", "aigit-web.path", "./rel"]);
    let tell_body = json!({"op": "tell", "dir": a.to_string_lossy(), "text": "hello"});
    let (_, bad_act) = act(addr, &token, &tell_body);
    assert_eq!(
        (bad_act["ok"].clone(), bad_act["error"].clone()),
        (json!(false), json!("config")),
        "{bad_act}"
    );

    let state = get_json(addr, "/api/state");
    assert!(
        state["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["what"] == "aigit-web.path"),
        "总览 errors 应显式报出非法的 aigit-web.path：{state}"
    );

    let _ = lab.web(&["stop"]);
    let (started, err_out) = lab.try_aigit(&lab.repo(), &["web", "start"], None);
    assert!(!started, "启动时应拒绝相对路径：{err_out}");
    assert_eq!(err_out["error"], "config", "{err_out}");
}
