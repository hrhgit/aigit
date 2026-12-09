//! Section 2 (F-04 + F-07 #4) 长连接、会话把关、管道与本机流复用回归测试：
//! - 会话只在服务器入口把关：无会话写请求与旧会话 `client_alarms` 一律 `stale_session`；
//! - 客户端分叉警报（`client_apart:<m>`）与服务器 `apart:<m>` 互不覆盖，且本地有未推提交时仍能清 `apart:<m>`；
//! - 慢信跨越 `watch_mail` 250ms 周期后不触发 0ms 冗余重跑 `pass()`；
//! - `PipeLink` 遇到非 JSON 行或 `re: null`/错号立刻报 `protocol` 并带 stderr，不干等超时；
//! - 复用 `--stream` 的 `serve` 能看到外部直接推到 `refs/heads/main` 的提交；
//! - 客户端一轮同步只开一条 `aigit request --stream`，不再逐条派生 `aigit request`。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::config::Config;
use aigit_upstream::link::Link;
use aigit_upstream::pipe::PipeLink;
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::time::{Duration, Instant};

struct ServeProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    call: i64,
}

impl ServeProc {
    fn spawn(w: &World, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
        cmd.args(["serve", w.server.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            call: 1,
        }
    }

    fn rpc(&mut self, mut req: Value) -> Value {
        let id = self.call;
        self.call += 1;
        req["call"] = json!(id);
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "serve 提前退出"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("push").is_some() {
                continue;
            }
            assert_eq!(v["re"], json!(id), "{v}");
            return v;
        }
    }
}

impl Drop for ServeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn server_session_guard_rejects_missing_and_stale_sessions_for_all_writes() {
    let w = World::new("wire-sess-guard");

    // 1. 未发 hello 的连接直接发写请求（client_alarms / mail_done / publish），一律拒为 stale_session。
    let mut unauth = ServeProc::spawn(&w, &[]);
    for req in [
        json!({"op": "client_alarms", "machine": "m1", "client_alarms": []}),
        json!({"op": "mail_done", "mail": 1, "state": "done", "result": ""}),
        json!({"op": "publish", "change": "0000", "commit": "1111"}),
    ] {
        let ans = unauth.rpc(req.clone());
        assert_eq!(ans["ok"], false, "未 hello 的写请求应被拒：{req} -> {ans}");
        assert_eq!(
            ans["error"], "stale_session",
            "未 hello 的写请求应报 stale_session：{req} -> {ans}"
        );
    }

    // 2. 两条连接先后 hello，旧连接发 client_alarms 同样被拒为 stale_session。
    let mut c1 = ServeProc::spawn(&w, &[]);
    let h1 = c1.rpc(json!({"op": "hello", "machine": "m1", "since": null, "site": "h:/r"}));
    assert_eq!(h1["ok"], true, "{h1}");
    let mut c2 = ServeProc::spawn(&w, &[]);
    let h2 = c2.rpc(json!({"op": "hello", "machine": "m1", "since": null, "site": "h:/r"}));
    assert_eq!(h2["ok"], true, "{h2}");

    let stale = c1.rpc(json!({
        "op": "client_alarms",
        "machine": "m1",
        "site": "h:/r",
        "client_alarms": ["rewound"],
    }));
    assert_eq!(stale["ok"], false, "旧会话 client_alarms 应被拒：{stale}");
    assert_eq!(stale["error"], "stale_session", "{stale}");

    // 旧会话发 op:"mail" 同样按“要会话”拒绝，不在表里的操作仍回 usage。
    let stale_mail = c1.rpc(json!({"op": "mail", "machine": "m1"}));
    assert_eq!(stale_mail["ok"], false, "旧会话 mail 应被拒：{stale_mail}");
    assert_eq!(stale_mail["error"], "stale_session", "{stale_mail}");

    let unknown = c2.rpc(json!({"op": "no_such_server_op"}));
    assert_eq!(unknown["ok"], false, "{unknown}");
    assert_eq!(unknown["error"], "usage", "{unknown}");
}

#[test]
fn client_alarms_and_server_apart_coexist_and_clear_with_unpushed_local_commit() {
    let w = World::new("wire-sess-apart");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.sync(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 在服务器制造冲突提交，并在 alpha 的 main 上做冲突提交，触发 main_in(conflict) + client_alarms(main_conflict)。
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_str().unwrap()]);
    std::fs::write(srv_wt.join("f1.txt"), "server-side\n").unwrap();
    w.ok(&srv_wt, &["publish"]);
    w.ok(&srv_wt, &["land", "--no-wait"]);
    w.server_queue_run();

    std::fs::write(a.repo.join("f1.txt"), "alpha-side\n").unwrap();
    w.git(&a.repo, &["add", "f1.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "alpha-conflict"]);
    w.sync(&a);

    // 服务器 status 应同时保留服务器的 apart:<id> 和客户端报的 client_apart:<id>，互不覆盖。
    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let alarms = st["alarms"].as_array().unwrap();
    let srv_apart = alarms
        .iter()
        .find(|x| x["kind"] == format!("apart:{alpha_id}"))
        .unwrap_or_else(|| panic!("应保留服务器 apart:{alpha_id}：{st}"));
    assert!(
        srv_apart["text"]
            .as_str()
            .is_some_and(|t| t.contains("conflict")),
        "服务器 apart:<id> 不应被客户端泛化文案覆盖：{srv_apart}"
    );
    assert!(
        alarms
            .iter()
            .any(|x| x["kind"] == format!("client_apart:{alpha_id}")),
        "客户端上报的分叉警报应独立记在 client_apart:{alpha_id}：{st}"
    );

    // 客户端解决后本地又做了一个尚未推上服务器的提交，直接 hello(client_alarms: [])：
    // 服务器不应用本地尚未推送的 local_main 判祖先，必须清除 apart 和 client_apart（F-07 #4）。
    assert_eq!(w.aigit(&a.repo, &["upstream", "reset", "--json"]).code, 0);
    std::fs::write(a.repo.join("f2.txt"), "unpushed-local\n").unwrap();
    w.git(&a.repo, &["add", "f2.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "unpushed"]);
    let unpushed_sha = w.git(&a.repo, &["rev-parse", "HEAD"]);
    let site = aigit_upstream::identity::client_site(&Git::discover(&a.repo, false).unwrap());

    let mut srv = ServeProc::spawn(&w, &[]);
    let h = srv.rpc(json!({
        "op": "hello",
        "machine": alpha_id,
        "since": null,
        "site": site,
        "local_main": unpushed_sha,
        "client_alarms": [],
    }));
    assert_eq!(h["ok"], true, "{h}");

    let st_after = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let kinds_after: Vec<&str> = st_after["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(
        !kinds_after.contains(&format!("apart:{alpha_id}").as_str())
            && !kinds_after.contains(&format!("client_apart:{alpha_id}").as_str()),
        "客户端报无分叉后（即使 local_main 未推上服务器），apart 与 client_apart 都应清除：{st_after}"
    );
}

#[test]
fn pipe_fails_fast_with_protocol_and_stderr_on_non_json_and_null_re() {
    let w = World::new("wire-pipe-proto");
    let a = w.machine("alpha");
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );

    // 1. 对端输出 stderr + 非 JSON 行：PipeLink::call 立刻失败（<3s），报 Protocol 且带 stderr。
    let fake_nonjson = w.root.join("fake-ssh-nonjson");
    write_exec(
        &fake_nonjson,
        "#!/bin/sh\necho 'SSH_BANNER_ERR: permission denied' >&2\necho 'NOT_JSON_LINE'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &[
            "config",
            "aigit-upstream.ssh",
            fake_nonjson.to_str().unwrap(),
        ],
    );
    let git = Git::discover(&a.repo, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect(&git, &cfg).unwrap();
    link.timeout = Duration::from_secs(10);
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "非 JSON 行不得干等超时：{:?}",
        t0.elapsed()
    );
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(
        err_obj.code, "protocol",
        "非 JSON 行应报 protocol，实际：{err_obj:?}"
    );
    assert!(
        err_obj.message.contains("SSH_BANNER_ERR"),
        "协议错应带上捕获到的 stderr：{}",
        err_obj.message
    );
    drop(link);

    // 2. 对端返回 re: null 的错误帧：同样立刻报 Protocol，不等超时。
    let fake_null_re = w.root.join("fake-ssh-nullre");
    write_exec(
        &fake_null_re,
        "#!/bin/sh\nread -r _line\necho 'ERR_DETAIL: bad frame' >&2\necho '{\"ok\":false,\"error\":\"usage\",\"message\":\"bad\",\"re\":null}'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &[
            "config",
            "aigit-upstream.ssh",
            fake_null_re.to_str().unwrap(),
        ],
    );
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect(&git, &cfg).unwrap();
    link.timeout = Duration::from_secs(10);
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "re: null 不得干等超时：{:?}",
        t0.elapsed()
    );
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(
        err_obj.code, "protocol",
        "re: null 应报 protocol，实际：{err_obj:?}"
    );
}

#[test]
fn reused_serve_stream_observes_external_push_to_refs_heads_main() {
    let w = World::new("wire-stream-ext-main");
    let mut srv = ServeProc::spawn(&w, &[]);
    let h1 = srv.rpc(json!({"op": "hello", "machine": "m1", "since": null, "site": "h:/r"}));
    assert_eq!(h1["ok"], true, "{h1}");
    let m0 = h1["main"].as_str().unwrap().to_string();

    // 外部直接向服务器裸仓 refs/heads/main 推一个新提交（不重启 serve，也不动 refs/aigit/main）。
    let ext = w.root.join("ext-clone");
    w.git(
        &w.root,
        &["clone", "-q", w.server.to_str().unwrap(), "ext-clone"],
    );
    std::fs::write(ext.join("ext.txt"), "pushed-outside\n").unwrap();
    w.git(&ext, &["add", "ext.txt"]);
    w.git(&ext, &["commit", "-q", "-m", "external push"]);
    let m1 = w.git(&ext, &["rev-parse", "HEAD"]);
    w.git(&ext, &["push", "-q", "origin", "main:refs/heads/main"]);

    // 同一条复用流上的下一次 hello 必须立刻看到新主干 m1。
    let h2 = srv.rpc(json!({"op": "hello", "machine": "m1", "since": 0, "site": "h:/r"}));
    assert_eq!(h2["ok"], true, "{h2}");
    assert_ne!(m0, m1);
    assert_eq!(
        h2["main"].as_str(),
        Some(m1.as_str()),
        "复用 --stream 时外部推到 refs/heads/main 的提交应在下一次 hello 立刻可见：{h2}"
    );
}

#[test]
fn slow_mail_does_not_trigger_zero_ms_redundant_pass() {
    let w = World::new("wire-no-0ms-rerun");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    // 慢信（450ms，跨越 watch_mail 250ms 周期）+ 包装 serve 记录收到的 hello 次数。
    let bin = w.root.join("slow-bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_exec(
        bin.join("aigit-slowmail"),
        "#!/bin/sh\nsleep 0.45\necho ok\n",
    );
    let rpc_log = w.root.join("rpc.log");
    let serve_wrap = w.root.join("ssh-wrap");
    write_exec(
        &serve_wrap,
        &format!(
            "#!/bin/sh\nshift\ntee -a '{}' | '{}' serve '{}'\n",
            rpc_log.display(),
            common::UPSTREAM,
            w.server.display()
        ),
    );
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", serve_wrap.to_str().unwrap()],
    );

    let queued = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "slowmail"],
    );
    assert_eq!(queued.code, 0, "{} {}", queued.out, queued.err);
    let mail_id = queued.json["mail"].as_i64().unwrap();

    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let joined_path = format!("{}:{base_path}", bin.display());
    let mut daemon = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("PATH", &joined_path)
        .args(["_daemon"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // 等信跑完并再多等 600ms 观察是否立即触发冗余第二轮 hello/pass。
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = w.aigit(
            &w.server,
            &["upstream", "mail", "show", &mail_id.to_string(), "--json"],
        );
        if shown.json["state"] == "done" {
            break;
        }
        assert!(Instant::now() < deadline, "等待慢信超时：{}", shown.out);
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(600));
    let _ = daemon.kill();
    let _ = daemon.wait();

    let log_text = std::fs::read_to_string(&rpc_log).unwrap_or_default();
    let hello_count = log_text
        .lines()
        .filter(|l| l.contains("\"op\":\"hello\""))
        .count();
    assert_eq!(
        hello_count, 1,
        "慢信跑完后不得被残留的 mail 推送 0ms 立刻重跑第二轮 pass()，实际 hello={hello_count}：\n{log_text}"
    );
}

#[test]
fn machine_pass_reuses_single_local_request_stream() {
    let w = World::new("wire-local-stream");
    let a = w.machine("alpha");
    w.sync(&a);

    // 制造 3 个本机改动。
    for i in 1..=3 {
        let wt = w.root.join(format!("alpha-s{i}"));
        w.ok(&a.repo, &["connect", wt.to_str().unwrap()]);
        std::fs::write(wt.join(format!("s{i}.txt")), format!("line {i}\n")).unwrap();
        w.ok(&wt, &["publish"]);
    }

    let log = w.root.join("local-aigit.log");
    let wrap = w.root.join("aigit-local-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            aigit_bin().display()
        ),
    );
    let out = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("AIGIT_EXE", &wrap)
        .args(["--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let plain_req = lines.iter().filter(|l| *l == "request").count();
    let stream_req = lines.iter().filter(|l| *l == "request --stream").count();
    assert_eq!(
        plain_req, 0,
        "一轮同步的本机中心调用不应再逐条起单次 aigit request：{lines:?}"
    );
    assert!(
        stream_req <= 2,
        "一轮同步（本机 + 本地 serve 各最多 1 条）应复用 request --stream：{lines:?}"
    );
}

#[test]
fn main_in_stream_reopen_rechecks_session_and_rejects_stale_session() {
    let w = World::new("wire-mainin-retry-sess");
    let a = w.machine("alpha");
    w.sync(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 在 alpha main 分支做提交并推到服务器 refs/aigit/upstream/in/<alpha_id>。
    std::fs::write(a.repo.join("m1.txt"), "hello\n").unwrap();
    w.git(&a.repo, &["add", "m1.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "m1"]);
    let commit = w.git(&a.repo, &["rev-parse", "HEAD"]);
    let base = w.main_of(&w.server);
    w.git(
        &a.repo,
        &[
            "push",
            "-q",
            "origin",
            &format!("+{commit}:refs/aigit/upstream/in/{alpha_id}"),
        ],
    );

    // 造一个流包装脚本：收到 sync_rewound 的 events 时触碰 marker 并等测试线程直接推进会话代数
    // （真实 concurrent hello 会等每机写锁，不会与 main_in 交错；这里模拟库中会话被推进或注销后
    // 断流重开的场景，验证 request_checked 重开流前仍会复检会话并拒为 stale_session）。
    let site = aigit_upstream::identity::client_site(&Git::discover(&a.repo, false).unwrap());
    let marker = w.root.join("bumped-once");
    let go = w.root.join("bumped-go");
    let wrap = w.root.join("aigit-bump-on-events");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ] && [ ! -f '{marker}' ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"events\"'*)\n\
                     touch '{marker}'\n\
                     while [ ! -f '{go}' ]; do sleep 0.01; done\n\
                     printf '%s\\n' \"$line\" | '{real}' request\n\
                     exit 0\n\
                     ;;\n\
                   *)\n\
                     printf '%s\\n' \"$line\" | '{real}' request\n\
                     ;;\n\
                 esac\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            marker = marker.display(),
            go = go.display(),
            real = aigit_bin().display(),
        ),
    );
    let mut run = aigit_upstream::run::Runner::new(&w.server);
    run.envs = w.env.clone();
    run.exe = Some(wrap.into_os_string());
    let srv = aigit_upstream::server::Server::open_with(&w.server, run).unwrap();
    let mut sess1 = aigit_upstream::server::ConnSession::default();
    let h1 = srv.handle_in_session(
        &mut sess1,
        &json!({"op": "hello", "machine": alpha_id, "since": null, "site": site}),
    );
    assert_eq!(h1["ok"], true, "{h1}");

    let marker_bg = marker.clone();
    let go_bg = go.clone();
    let srv_data = w.server.join("aigit");
    let mid_bg = alpha_id.clone();
    let bumper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker_bg.exists() {
            assert!(Instant::now() < deadline, "events 未命中包装脚本");
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = aigit_upstream::server_state::ServerState::open(&srv_data).unwrap();
        st.next_session(&mid_bg, "").unwrap();
        std::fs::write(&go_bg, "").unwrap();
    });

    // main_in 入口校验通过 -> sync_rewound 读 events 后流死且会话代数推进 ->
    // advance 遇 BeforeSend 重开流前复检会话，必须返回 stale_session 且不推主干！
    let rejected = srv.handle_in_session(
        &mut sess1,
        &json!({"op": "main_in", "commit": commit, "machine": alpha_id, "base": base}),
    );
    bumper.join().unwrap();
    assert!(marker.exists(), "应确实命中 main_in 途中流死与代数递增窗口");
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert_eq!(rejected["error"], "stale_session", "{rejected}");
    assert_eq!(
        w.main_of(&w.server),
        base,
        "旧会话 main_in 断流重试不得推进主干"
    );
}

#[test]
fn pipe_drop_survives_stdout_flood_without_deadlock() {
    let w = World::new("wire-pipe-flood");
    let a = w.machine("alpha");
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    let flood = w.root.join("fake-ssh-flood");
    write_exec(
        &flood,
        "#!/bin/sh\necho 'FLOOD_ERR' >&2\nprintf 'NOT_JSON\\n'\ndd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\\0' 'X'\nsleep 30\n",
    );
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", flood.to_str().unwrap()],
    );
    let git = Git::discover(&a.repo, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    let mut link = PipeLink::connect_with_timeout(&git, &cfg, Duration::from_secs(3)).unwrap();
    let t0 = Instant::now();
    let err = link.call(json!({"op": "main"})).unwrap_err();
    let err_obj: aigit_upstream::Error = err.into();
    assert_eq!(err_obj.code, "protocol", "{err_obj:?}");
    drop(link);
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "stdout flood 下 PipeLink::drop 不得死锁：{:?}",
        t0.elapsed()
    );
}
