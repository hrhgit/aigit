//! `serve` 改用 `aigit request --stream`：
//! - 整条会话转发几十条读写与报错请求只起 1 个 `aigit request --stream` 进程，且原样保留
//!   `error` 与 `data`（如 `not_found`、`stale` 的 `data.latest`）；
//! - `aigit request --stream` 子进程中途被杀（空闲时被杀，或处理带 `request_id` 的写请求做到
//!   一半被杀），自动重开新流，不丢请求、不重复排队。

mod common;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;

fn runner(w: &World, cwd: &Path) -> Runner {
    let mut r = Runner::new(cwd);
    r.envs = w.env.clone();
    r.exe = Some(aigit_bin().into());
    r
}

fn rpc(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    req: Value,
) -> Value {
    let call = req["call"].clone();
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "serve 提前退出");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v.get("push").is_some() {
            continue;
        }
        assert_eq!(v["re"], call, "{v}");
        return v;
    }
}

#[test]
fn serve_forwards_many_requests_over_single_stream_and_preserves_error_data() {
    let w = World::new("stream-single");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    // 再造一个本地未推送的提交 v2（故意用错误的 previous 测 stale 的 data.latest 原样透传）。
    let v2 = w.edit(&a, "f0.txt", 2, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.git(
        &a.repo,
        &[
            "push",
            "-q",
            "origin",
            &format!("{v2}:refs/aigit/v/{change}/{v2}"),
        ],
    );

    let log = w.root.join("aigit-calls.log");
    let wrap = w.root.join("aigit-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            aigit_bin().display()
        ),
    );

    let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
    cmd.args(["serve", w.server.to_str().unwrap()])
        .env("AIGIT_EXE", &wrap)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let h = rpc(
        &mut stdin,
        &mut stdout,
        json!({"call": 1, "op": "hello", "machine": "m-stream", "since": null, "site": "s:/x"}),
    );
    assert_eq!(h["ok"], true, "{h}");

    // 连续发 30 条读写请求，外加两条会报业务错的请求（not_found 与带 data.latest 的 stale）。
    let mut call = 2;
    for i in 0..30 {
        let req = match i % 5 {
            0 => json!({"call": call, "op": "show", "id": change}),
            1 => json!({"call": call, "op": "latest", "ids": [change]}),
            2 => json!({"call": call, "op": "events", "since": 0, "limit": 50}),
            3 => json!({"call": call, "op": "changes", "all": false}),
            _ => json!({"call": call, "op": "main"}),
        };
        let ans = rpc(&mut stdin, &mut stdout, req);
        assert_eq!(ans["ok"], true, "{ans}");
        call += 1;
    }
    let missing = rpc(
        &mut stdin,
        &mut stdout,
        json!({"call": call, "op": "show", "id": "00000000000000000000000000000000"}),
    );
    assert_eq!(missing["ok"], false, "{missing}");
    assert_eq!(missing["error"], "not_found", "{missing}");
    call += 1;

    let stale = rpc(
        &mut stdin,
        &mut stdout,
        json!({
            "call": call,
            "op": "publish",
            "change": change,
            "commit": v2,
            "previous": "1111111111111111111111111111111111111111",
            "request_id": "stream/stale-check",
        }),
    );
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(stale["error"], "stale", "{stale}");
    assert_eq!(
        stale["data"]["latest"],
        v1.as_str(),
        "流式转发必须原样保留 data.latest：{stale}"
    );

    // 业务报错不能打断流：后面紧接着的正常请求照样在同一条流上成功。
    let ok_after = rpc(
        &mut stdin,
        &mut stdout,
        json!({"call": call + 1, "op": "main"}),
    );
    assert_eq!(ok_after["ok"], true, "{ok_after}");

    drop(stdin);
    let _ = child.wait();

    let calls: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("request"))
        .map(String::from)
        .collect();
    assert_eq!(
        calls,
        vec!["request --stream".to_string()],
        "整条会话转发 30+ 条请求只应起 1 次 aigit request --stream：{calls:?}"
    );
}

#[test]
fn serve_reopens_stream_when_stream_child_is_killed_mid_session() {
    let w = World::new("stream-reopen");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);

    // 1. 直接杀掉 Server 持有的 `aigit request --stream` 子进程：下一次请求自动重开新流并成功。
    let srv = Server::open_with(&w.server, runner(&w, &w.server)).unwrap();
    let pid1 = srv.stream_pid().expect("Server::open 后应持有流子进程");
    aigit_upstream::platform::kill_pid(pid1);
    // 等待被杀子进程真正退出。
    std::thread::sleep(std::time::Duration::from_millis(50));

    let mut sess = ConnSession::default();
    let ans = srv.handle_in_session(&mut sess, &json!({"op": "show", "id": change}));
    assert_eq!(ans["ok"], true, "流断后读请求应自动重开流：{ans}");
    let pid2 = srv.stream_pid().expect("重开后应有新流子进程");
    assert_ne!(pid1, pid2, "应起了新的流子进程");

    // 2. 带 `request_id` 的写请求送到一半（真实写入后、回写标准输出前）流子进程崩溃：
    //    自动重开新流重发同 `request_id`，命中内核幂等缓存，只排 1 条记录且返回 ok: true。
    let killed_once = w.root.join("killed-once");
    let flaky_aigit = w.root.join("aigit-flaky-stream");
    write_exec(
        &flaky_aigit,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ] && [ ! -f '{flag}' ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"enqueue\"'*)\n\
                     touch '{flag}'\n\
                     # 真的执行完写库后立刻死掉，不把回答写回 stdout，模拟落盘后回包前被杀。\n\
                     printf '%s\\n' \"$line\" | '{real}' request >/dev/null\n\
                     exit 137\n\
                     ;;\n\
                   *)\n\
                     printf '%s\\n' \"$line\" | '{real}' request\n\
                     ;;\n\
                 esac\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            flag = killed_once.display(),
            real = aigit_bin().display(),
        ),
    );
    let mut flaky_run = runner(&w, &w.server);
    flaky_run.exe = Some(flaky_aigit.into_os_string());
    let srv2 = Server::open_with(&w.server, flaky_run).unwrap();
    let mut sess2 = ConnSession::default();
    let h2 = srv2.handle_in_session(
        &mut sess2,
        &json!({"op": "hello", "machine": "m-reopen", "since": null, "site": "h:/reopen"}),
    );
    assert_eq!(h2["ok"], true, "{h2}");
    let enq = srv2.handle_in_session(
        &mut sess2,
        &json!({
            "op": "enqueue",
            "change": change,
            "version": v1,
            "request_id": "stream/crash-mid-write",
        }),
    );
    assert!(killed_once.exists(), "必须确实触发中途断流故障");
    assert_eq!(
        enq["ok"], true,
        "带 request_id 的写中途断流应重开流并幂等返回：{enq}"
    );
    let q = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(
        q["entries"].as_array().map(Vec::len),
        Some(1),
        "重开重发不得重复排队：{q}"
    );
}

/// 回归 S2、M4、L2：
/// - `aigit request --stream` 吐出非 JSON 后写满 256 KiB stdout 时，`serve` 关流绝不死锁；
/// - `serve` 在收到 stdin EOF 退出前显式关闭并回收 `aigit request --stream` 子进程；
/// - 流子进程崩溃时保留 stderr 诊断信息在 JSON 错误 `message` 里。
#[test]
fn serve_closes_stream_before_exit_survives_flood_and_keeps_stderr() {
    let w = World::new("stream-s2-m4-l2");

    // 1. M4：`aigit request --stream` 在 EOF 后延迟 150ms 写标记文件，`serve` 退出时标记文件必须已存在。
    let marker = w.root.join("stream-exited");
    let slow_exit = w.root.join("aigit-slow-exit");
    write_exec(
        &slow_exit,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 printf '%s\\n' \"$line\" | '{real}' request\n\
               done\n\
               sleep 0.1\n\
               touch '{marker}'\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            real = aigit_bin().display(),
            marker = marker.display(),
        ),
    );
    let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
    cmd.args(["serve", w.server.to_str().unwrap()])
        .env("AIGIT_EXE", &slow_exit)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let ans = rpc(&mut stdin, &mut stdout, json!({"call": 1, "op": "main"}));
    assert_eq!(ans["ok"], true, "{ans}");
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(
        marker.exists(),
        "M4：serve 退出前必须已关闭并回收 aigit request --stream 子进程"
    );

    // 2. S2 + L2：第 2 条请求吐非 JSON + 256 KiB flood + stderr 诊断；serve 不挂死且把 stderr 带回 message。
    let flood_flag = w.root.join("flood-once");
    let flood_aigit = w.root.join("aigit-flood");
    write_exec(
        &flood_aigit,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"publish\"'*)\n\
                     touch '{flag}'\n\
                     echo 'FATAL: simulated stream boom' >&2\n\
                     printf 'NOT_JSON\\n'\n\
                     dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\\0' 'X'\n\
                     sleep 30\n\
                     exit 1\n\
                     ;;\n\
                   *)\n\
                     printf '%s\\n' \"$line\" | '{real}' request\n\
                     ;;\n\
                 esac\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            flag = flood_flag.display(),
            real = aigit_bin().display(),
        ),
    );
    let mut flood_run = runner(&w, &w.server);
    flood_run.exe = Some(flood_aigit.into_os_string());
    let srv = Server::open_with(&w.server, flood_run).unwrap();
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m-flood", "since": null, "site": "h:/flood"}),
    );
    assert_eq!(h["ok"], true, "{h}");
    let t0 = std::time::Instant::now();
    // 不带 request_id 的写请求发出后断流不盲重试，直接返回错误并安全 drop 旧流。
    let err = srv.handle_in_session(
        &mut sess,
        &json!({"op": "publish", "change": "0000", "commit": "1111"}),
    );
    assert!(flood_flag.exists());
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(3),
        "S2：stdout 写满后 Drop 不得死锁：{:?}",
        t0.elapsed()
    );
    assert_eq!(err["ok"], false, "{err}");
    let msg = err["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("FATAL: simulated stream boom"),
        "L2：流崩溃错误应保留 stderr 诊断：{err}"
    );
}

/// 回归 L6、L8：带 `--json` 的命令行参数错输出规范 JSON；`Runner::aigit_out` 找不到程序报 `"aigit"`。
#[test]
fn cli_usage_errors_emit_json_and_runner_reports_aigit_code() {
    let w = World::new("cli-l6-l8");

    let bad_show = w.aigit(&w.server, &["upstream", "mail", "show", "abc", "--json"]);
    assert_eq!(bad_show.code, 2, "{} {}", bad_show.out, bad_show.err);
    assert_eq!(bad_show.json["ok"], false, "{}", bad_show.out);
    assert_eq!(bad_show.json["error"], "usage", "{}", bad_show.out);

    let bad_at = w.aigit(
        &w.server,
        &["upstream", "at", "deadbeef", "--stdin", "--json"],
    );
    assert_eq!(bad_at.code, 2, "{} {}", bad_at.out, bad_at.err);
    assert_eq!(bad_at.json["ok"], false, "{}", bad_at.out);
    assert_eq!(bad_at.json["error"], "usage", "{}", bad_at.out);

    let mut bad_run = Runner::new(&w.server);
    bad_run.exe = Some("/no/such/aigit-binary-l8".into());
    let err = bad_run
        .aigit_out(&["status"], None)
        .err()
        .expect("缺失的 aigit 应返回错误");
    assert_eq!(err.code, "aigit", "L8：错误码应为 aigit 而非 git：{err:?}");
    assert!(
        err.message.contains("/no/such/aigit-binary-l8"),
        "L8：报错应指出实际程序名：{err:?}"
    );

    // `-C serve --json --bad`：目录名恰好叫 serve，不得被误当成 serve 子命令而吞掉 JSON usage 报错。
    let serve_dir = w.root.join("serve");
    std::fs::create_dir_all(&serve_dir).unwrap();
    let bad_c_serve = std::process::Command::new(env!("CARGO_BIN_EXE_aigit-upstream"))
        .current_dir(&w.root)
        .args(["-C", "serve", "--json", "--no-such-flag"])
        .output()
        .unwrap();
    assert_eq!(bad_c_serve.status.code(), Some(2));
    let parsed: serde_json::Value =
        serde_json::from_slice(&bad_c_serve.stdout).expect("-C serve --json 参数错应输出 JSON");
    assert_eq!(parsed["ok"], false, "{parsed}");
    assert_eq!(parsed["error"], "usage", "{parsed}");

    // 错误码原样透传：未知错误码不得再折成 "server"。
    let passthrough = aigit_upstream::machine::checked(serde_json::json!({
        "ok": false,
        "error": "custom_upstream_code",
        "message": "custom detail",
    }))
    .unwrap_err();
    assert_eq!(passthrough.code, "custom_upstream_code");
}

#[test]
fn stream_retries_idempotent_cancel_if_request_and_close_unless_queued() {
    let w = World::new("stream-idempotent-retry");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);

    let crash_on = |name: &str, op: &str, flag: &Path| {
        let script = w.root.join(name);
        write_exec(
            &script,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ] && [ ! -f '{f}' ]; then\n\
                   while IFS= read -r line; do\n\
                     case \"$line\" in\n\
                       *'\"op\":\"{op}\"'*)\n\
                         touch '{f}'\n\
                         printf '%s\\n' \"$line\" | '{real}' request >/dev/null\n\
                         exit 137\n\
                         ;;\n\
                       *) printf '%s\\n' \"$line\" | '{real}' request ;;\n\
                     esac\n\
                   done\n\
                   exit 0\n\
                 fi\n\
                 exec '{real}' \"$@\"\n",
                f = flag.display(),
                real = aigit_bin().display(),
            ),
        );
        script
    };

    // 1. 服务器侧：只带 if_request 的 cancel 写库后回包前崩 -> 应重开重发成功。
    let rid = "up/m-cancel/1/land/test";
    let cancel_flag = w.root.join("cancel-crashed-once");
    let mut srv_run = runner(&w, &w.server);
    srv_run.exe = Some(crash_on("aigit-flaky-cancel", "cancel", &cancel_flag).into_os_string());
    let srv = Server::open_with(&w.server, srv_run).unwrap();
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m-cancel", "since": null, "site": "h:/c", "instance": "i-c"}),
    );
    assert_eq!(h["ok"], true, "{h}");
    let enq = srv.handle_in_session(
        &mut sess,
        &json!({"op": "enqueue", "change": change, "version": v1, "request_id": rid}),
    );
    assert_eq!(enq["ok"], true, "{enq}");
    let canceled = srv.handle_in_session(&mut sess, &json!({"op": "cancel", "if_request": rid}));
    assert!(cancel_flag.exists(), "应触发 cancel 中途断流");
    assert_eq!(
        canceled["ok"], true,
        "cancel(if_request) 断流应重发：{canceled}"
    );

    // 2. 本机侧：只带 unless_queued: true 的 close 写库后回包前崩 -> 应重开重发成功。
    let close_flag = w.root.join("close-crashed-once");
    let mut local_run = runner(&w, &a.repo);
    local_run.exe = Some(crash_on("aigit-flaky-close", "close", &close_flag).into_os_string());
    let mut m = aigit_upstream::machine::Machine::open(&a.repo).unwrap();
    m.run = local_run;
    let closed = m.local_raw(&json!({
        "op": "close",
        "change": change,
        "reason": "closed",
        "unless_queued": true,
    }));
    assert!(close_flag.exists(), "应触发 close 中途断流");
    assert_eq!(
        closed["ok"], true,
        "close(unless_queued) 断流应重发：{closed}"
    );
}

#[test]
fn status_reuses_single_stream_skips_main_rev_parse_and_reopens_on_break() {
    let w = World::new("stream-status-reuse");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "s1");
    w.sync(&a);
    let expected_client_main = w.main_of(&a.repo);
    let expected_server_main = w.main_of(&w.server);

    let bin_dir = w.root.join("wrap-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let git_log = w.root.join("git-calls.log");
    let aigit_log = w.root.join("aigit-calls.log");
    let real_git =
        aigit_plugin_kit::platform::resolve_program(aigit_plugin_kit::platform::git_program())
            .expect("PATH 上应找到 git");
    write_exec(
        bin_dir.join("git"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            git_log.display(),
            real_git.display(),
        ),
    );
    let break_flag = w.root.join("status-break-once");
    write_exec(
        bin_dir.join("aigit-wrap"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{alog}'\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ] && [ -f '{bflag}' ]; then\n\
               rm -f '{bflag}'\n\
               if IFS= read -r line; then printf '%s\\n' \"$line\" | '{real}' request; fi\n\
               exit 137\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            alog = aigit_log.display(),
            bflag = break_flag.display(),
            real = aigit_bin().display(),
        ),
    );

    let base_path = std::env::var("PATH").unwrap_or_default();
    let wrapped_path = format!("{}:{base_path}", bin_dir.display());
    let run_status = |dir: &Path| {
        let out = w
            .cmd(Path::new(common::UPSTREAM), dir)
            .args(["status", "--json"])
            .env("PATH", &wrapped_path)
            .env("AIGIT_EXE", bin_dir.join("aigit-wrap"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };

    for (label, dir, expected_main) in [
        ("client", a.repo.as_path(), expected_client_main.as_str()),
        ("server", w.server.as_path(), expected_server_main.as_str()),
    ] {
        let _ = std::fs::remove_file(&git_log);
        let _ = std::fs::remove_file(&aigit_log);
        let st = run_status(dir);
        assert_eq!(st["main"].as_str(), Some(expected_main), "{label}: {st}");
        let aigit_calls: Vec<String> = std::fs::read_to_string(&aigit_log)
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(
            aigit_calls,
            vec!["request --stream".to_string()],
            "{label} status 应只开 1 条 request --stream：{aigit_calls:?}"
        );
        let git_calls = std::fs::read_to_string(&git_log).unwrap_or_default();
        assert!(
            !git_calls.contains("refs/aigit/main"),
            "{label} status 不应再起 git rev-parse refs/aigit/main：{git_calls}"
        );
    }

    let _ = std::fs::remove_file(&aigit_log);
    std::fs::write(&break_flag, "").unwrap();
    let st = run_status(&w.server);
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(st["main"].as_str(), Some(expected_server_main.as_str()));
    let aigit_calls: Vec<String> = std::fs::read_to_string(&aigit_log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        aigit_calls,
        vec![
            "request --stream".to_string(),
            "request --stream".to_string()
        ],
        "op:main 后流断时 status 应重开流完成 queue：{aigit_calls:?}"
    );
}
