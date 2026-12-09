//! `serve` 改用 `aigit request --stream`：
//! - 整条会话转发几十条读写与报错请求只起 1 个 `aigit request --stream` 进程，且原样保留
//!   `error` 与 `data`（如 `not_found`、`stale` 的 `data.latest`）；
//! - `aigit request --stream` 子进程中途被杀（空闲时被杀，或处理带 `request_id` 的写请求做到
//!   一半被杀），自动重开新流，不丢请求、不重复排队。

mod common;
use aigit_upstream::run::Runner;
use aigit_upstream::server::Server;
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
        .stderr(Stdio::piped());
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

    let ans = srv.handle(&json!({"op": "show", "id": change}));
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
    let enq = srv2.handle(&json!({
        "op": "enqueue",
        "change": change,
        "version": v1,
        "request_id": "stream/crash-mid-write",
    }));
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
