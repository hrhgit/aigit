//! Section 4 (F-08) 事件正向白名单、订阅与监听清理回归测试：
//! - `install` 登记 `--on-event` 时一并按正向清单写入 `aigit.upstream.events` 订阅；
//! - `serve` 和守护进程调 `aigit events` 传 `--kind` 正向清单（不再无过滤拉全量事件）；
//! - `down::scan` / `up::scan` 传 `kinds` 正向清单而非 `exclude`；
//! - `serve` 退出时收掉 `aigit events` 子进程并等后台线程结束，不留孤儿；
//! - `daemon::watch` 收到普通本机 `version` 事件时不额外调用 `op:"main"`。

mod common;

use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn install_registers_on_event_kind_subscriptions() {
    let w = World::new("wire-ev-sub");
    let a = w.machine("alpha");
    let raw = w.git(
        &a.repo,
        &["config", "--local", "--get-all", "aigit.upstream.events"],
    );
    let kinds: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for want in [
        "version",
        "closed",
        "reverted",
        "main_advanced",
        "waiting",
        "enqueued",
        "canceled",
        "rejected",
    ] {
        assert!(
            kinds.contains(&want),
            "install 登记 --on-event 时应订阅 {want}：{kinds:?}"
        );
    }
    for unwanted in ["opened", "conflict_found", "branch_apart"] {
        assert!(
            !kinds.contains(&unwanted),
            "不应订阅无关事件 {unwanted}：{kinds:?}"
        );
    }
}

#[test]
fn serve_passes_kind_to_aigit_events_and_reaps_child_before_exit() {
    let w = World::new("wire-ev-serve");
    let ev_log = w.root.join("serve-events.log");
    let pid_file = w.root.join("events.pid");
    let wrap = w.root.join("aigit-serve-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"events\" ]; then\n\
               printf '%s\\n' \"$*\" >> '{log}'\n\
               echo $$ > '{pid}'\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            log = ev_log.display(),
            pid = pid_file.display(),
            real = aigit_bin().display(),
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

    writeln!(
        stdin,
        "{}",
        json!({"call": 1, "op": "hello", "machine": "m-ev", "since": null, "site": "h:/ev"})
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    assert!(stdout.read_line(&mut line).unwrap() > 0);
    let ans: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ans["ok"], true, "{ans}");

    // 等 watch_events 真正拉起 aigit events。
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ev_log.is_file() {
        assert!(
            Instant::now() < deadline,
            "watch_events 应拉起 aigit events"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let logged = std::fs::read_to_string(&ev_log).unwrap();
    assert!(
        logged.contains("--kind"),
        "serve 调 aigit events 必须带 --kind 正向清单：{logged}"
    );
    assert!(
        !logged.contains("opened") && !logged.contains("branch_apart"),
        "serve 的 --kind 不得含 opened 或 branch_apart：{logged}"
    );

    // 关掉 stdin 让 serve 退出：退出时必须杀掉并回收 aigit events 子进程，不留孤儿。
    let ev_pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let t0 = Instant::now();
    drop(stdin);
    let st = child.wait().unwrap();
    assert!(st.success(), "{st}");
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "serve 关停不应卡住：{:?}",
        t0.elapsed()
    );
    assert!(
        !aigit_plugin_kit::platform::is_process_alive(ev_pid),
        "serve 退出后 aigit events 子进程 {ev_pid} 必须已收掉，不得留孤儿"
    );
}

#[test]
fn daemon_watch_passes_kind_and_skips_op_main_on_normal_local_version_event() {
    let w = World::new("wire-ev-daemon");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.1"]);
    w.sync(&a);

    let log = w.root.join("daemon-aigit.log");
    let wrap = w.root.join("aigit-daemon-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"events\" ] || [ \"$1\" = \"request\" ]; then\n\
               printf '%s\\n' \"$*\" >> '{log}'\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            log = log.display(),
            real = aigit_bin().display(),
        ),
    );

    let mut daemon = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("AIGIT_EXE", &wrap)
        .args(["_daemon"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // 等守护进程启动并跑完首次监听。
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.lines().any(|l| l.starts_with("events ")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "守护进程未启动 aigit events：{text}"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    let before_plain_req = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "request")
        .count();

    // 产生一次普通本机 version 事件并等它同步上服务器。
    w.edit(&a, "f0.txt", 1, "local-v-only");
    let ca = w.change(&a);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if w.aigit(&w.server, &["show", &ca, "--json"]).code == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "守护进程未及时同步本机改动");
        std::thread::sleep(Duration::from_millis(40));
    }
    let _ = daemon.kill();
    let _ = daemon.wait();

    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let ev_lines: Vec<&str> = text.lines().filter(|l| l.starts_with("events ")).collect();
    assert!(
        !ev_lines.is_empty() && ev_lines.iter().all(|l| l.contains("--kind")),
        "daemon watch_local 调 aigit events 必须带 --kind：{ev_lines:?}"
    );
    let after_plain_req = text.lines().filter(|l| *l == "request").count();
    assert_eq!(
        after_plain_req, before_plain_req,
        "普通本机 version 事件不应触发 watch_local 再起单次 aigit request (op:main)：\n{text}"
    );
}

#[test]
fn serve_waits_for_hello_on_channel_and_exits_cleanly_on_immediate_eof() {
    let w = World::new("wire-ev-eof");
    let ev_log = w.root.join("serve-before-hello.log");
    let wrap = w.root.join("aigit-eof-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"events\" ]; then\n\
               printf '%s\\n' \"$*\" >> '{log}'\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            log = ev_log.display(),
            real = aigit_bin().display(),
        ),
    );
    let mut child = w
        .cmd(Path::new(common::UPSTREAM), &w.server)
        .args(["serve", w.server.to_str().unwrap()])
        .env("AIGIT_EXE", &wrap)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    // 没发 hello，等 120ms 再关 stdin：期间不得起 aigit events，关流后应立刻退出（不卡 50ms/250ms 睡等）。
    std::thread::sleep(Duration::from_millis(120));
    let t0 = Instant::now();
    drop(stdin);
    let st = child.wait().unwrap();
    assert!(st.success(), "{st}");
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "未发 hello 直接 EOF 应立刻退出：{:?}",
        t0.elapsed()
    );
    assert!(
        !ev_log.is_file(),
        "未收到 hello 前不得提前派生 aigit events：{}",
        std::fs::read_to_string(&ev_log).unwrap_or_default()
    );
}
