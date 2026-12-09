//! 本机服务：`docs/plus/upstream/README.md` “要测的情况”11（服务器来的信一两秒内到目录），
//! 断了按退避重连、连不上久了记警报，被告诉事件时自己拉起。

mod common;
use common::{Mach, WAIT_LIMIT, World, wait_for_ok};
use std::time::Duration;

/// 测完（包括失败时）把本机服务停掉。
struct Running<'a>(&'a World, Mach);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = self.0.aigit(&self.1.repo, &["upstream", "stop"]);
    }
}

fn wait_for(what: &str, _limit: Duration, done: impl FnMut() -> bool) -> Duration {
    aigit_plugin_kit::testing::wait_until(what, WAIT_LIMIT, done)
}

fn wait_running_pid(w: &World, m: &Mach) -> serde_json::Value {
    wait_for_ok("本机服务上报运行中 PID", || {
        let st = status(w, m);
        if st["running"].is_u64() {
            Ok(st["running"].clone())
        } else {
            Err(st)
        }
    })
}

fn status(w: &World, m: &Mach) -> serde_json::Value {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json
}

// 11. 本机服务在跑：服务器放进信箱的话一两秒内在那个目录里说出来。
#[test]
fn mail_reaches_the_directory_within_seconds() {
    let w = World::new("daemon-mail");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let r = w.aigit(&a.repo, &["upstream", "start", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let _guard = Running(&w, a.clone());
    assert!(status(&w, &a)["running"].is_u64());
    let change = w.change(&a);
    let r = w.aigit(
        &w.server,
        &["upstream", "at", &change, "--", "count", "now"],
    );
    assert_eq!(r.code, 0, "{}", r.err);
    let took = wait_for("信在目录里跑了", Duration::from_secs(10), || {
        !w.count_log().is_empty()
    });
    eprintln!("信从放进信箱到跑完用了 {took:?}");
    assert!(took < Duration::from_secs(8), "一两秒内到：{took:?}");
    // 别的机器上的改动也很快拿进来。
    let b = w.machine("beta");
    w.edit(&b, "f1.txt", 1, "b");
    w.sync(&b);
    let cb = w.change(&b);
    wait_for(
        "beta 的改动到了 alpha",
        Duration::from_secs(10),
        || w.aigit(&a.repo, &["show", &cb, "--json"]).code == 0,
    );
    let r = w.aigit(&a.repo, &["upstream", "stop", "--json"]);
    assert_eq!(r.json["stopped"], true, "{}", r.out);
    assert!(status(&w, &a)["running"].is_null());
}

// 连不上：本机服务一直重连，超过 alarmAfter 记警报；连上之后接着送和拿。
#[test]
fn reconnects_after_the_server_comes_back() {
    let w = World::new("daemon-reconnect");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let url = w.server.to_string_lossy().into_owned();
    let gone = w.root.join("gone.git").to_string_lossy().into_owned();
    w.git(&a.repo, &["remote", "set-url", "origin", &gone]);
    w.git(&a.repo, &["config", "aigit-upstream.alarmAfter", "0"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    wait_for("记了连不上的警报", Duration::from_secs(10), || {
        status(&w, &a)["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "offline"))
    });
    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    w.edit(&a, "f0.txt", 2, "after");
    let change = w.change(&a);
    let want = w.ok(&a.wt, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for(
        "重连后新版本送上去了",
        Duration::from_secs(40),
        || {
            let s = w.aigit(&w.server, &["show", &change, "--json"]).json;
            s["version"]["commit"] == want.as_str()
        },
    );
    wait_for("警报撤了", Duration::from_secs(10), || {
        status(&w, &a)["alarms"] == serde_json::json!([])
    });
}

// 配了上游、被告诉事件时，本机服务自己起来；已经在跑就不再起一个。
#[test]
fn an_event_starts_the_service_once() {
    let mut w = World::new("daemon-auto");
    w.env.retain(|(k, _)| k != "AIGIT_UPSTREAM_NO_DAEMON");
    let a = w.machine("alpha");
    let _guard = Running(&w, a.clone());
    w.edit(&a, "f0.txt", 1, "a");
    w.ok(&a.repo, &["plugin", "run"]);
    wait_for("本机服务起来了", Duration::from_secs(10), || {
        status(&w, &a)["running"].is_u64()
    });
    let pid = status(&w, &a)["running"].clone();
    w.edit(&a, "f0.txt", 2, "b");
    w.ok(&a.repo, &["plugin", "run"]);
    assert_eq!(status(&w, &a)["running"], pid, "还是那一个");
    // 版本由它送上去。
    let change = w.change(&a);
    wait_for("送上去了", Duration::from_secs(10), || {
        w.aigit(&w.server, &["show", &change, "--json"]).code == 0
    });
}

// 回归 #41：PID 直接写在 daemon.lock 里，不建 daemon.pid；未启动时 status 不建锁文件；停服后清掉锁内 PID。
#[test]
fn daemon_stores_pid_in_lock_file_without_separate_pid_file() {
    let w = World::new("daemon-lock-pid");
    let a = w.machine("alpha");
    let up = a.repo.join(".git/aigit/upstream");
    assert!(status(&w, &a)["running"].is_null());
    assert!(
        !up.join("daemon.lock").exists(),
        "只读 status 不应创建 daemon.lock"
    );

    let r = w.aigit(&a.repo, &["upstream", "start", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let _guard = Running(&w, a.clone());
    let pid = r.json["pid"].as_u64().unwrap();
    assert!(pid > 0);
    assert!(!up.join("daemon.pid").exists(), "不应再写独立的 daemon.pid");
    let in_lock = std::fs::read_to_string(up.join("daemon.lock")).unwrap();
    assert_eq!(in_lock.trim().parse::<u64>().ok(), Some(pid));

    let stop = w.aigit(&a.repo, &["upstream", "stop", "--json"]);
    assert_eq!(stop.json["stopped"], true, "{}", stop.out);
    let after = std::fs::read_to_string(up.join("daemon.lock")).unwrap_or_default();
    assert!(
        after.trim().is_empty(),
        "停服后应清空 daemon.lock：{after:?}"
    );
}

// 回归 #41：连着时改 remote.<name>.url，本机服务热检重连到新服务器，无需重启服务。
#[test]
fn daemon_hot_reloads_remote_url_while_connected() {
    let w = World::new("daemon-hot-url");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    let pid = wait_running_pid(&w, &a);

    // 建第二个服务器（与原服务器同起点），在线切换 remote.origin.url。
    let server2 = w.root.join("server2.git");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            "--bare",
            w.server.to_str().unwrap(),
            server2.to_str().unwrap(),
        ],
    );
    w.ok(&server2, &["init"]);
    w.git(
        &a.repo,
        &["remote", "set-url", "origin", server2.to_str().unwrap()],
    );

    w.edit(&a, "f0.txt", 1, "to-server2");
    let change = w.change(&a);
    wait_for(
        "改动热切换到新服务器",
        Duration::from_secs(15),
        || w.aigit(&server2, &["show", &change, "--json"]).code == 0,
    );
    assert_eq!(
        status(&w, &a)["running"],
        pid,
        "热切换远端地址不应换掉守护进程"
    );
}

// 回归 #41：配置临时写错时本机服务不退出、记 config 警报并退避重试；修好后自动清警并恢复同步。
#[test]
fn daemon_survives_transient_config_error_and_alarms() {
    let w = World::new("daemon-bad-cfg");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    let pid = wait_running_pid(&w, &a);

    w.git(&a.repo, &["config", "aigit-upstream.interval", "not-a-num"]);
    wait_for("记了 config 警报", Duration::from_secs(10), || {
        status(&w, &a)["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "config"))
    });
    assert_eq!(
        status(&w, &a)["running"],
        pid,
        "配置出错时守护进程必须活着继续退避重试"
    );

    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    w.edit(&a, "f0.txt", 1, "after-cfg-fix");
    let change = w.change(&a);
    wait_for(
        "修好配置后恢复同步",
        Duration::from_secs(20),
        || w.aigit(&w.server, &["show", &change, "--json"]).code == 0,
    );
    wait_for("config 警报清除", Duration::from_secs(10), || {
        !status(&w, &a)["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "config"))
    });
    assert_eq!(status(&w, &a)["running"], pid);
}

// 回归 #41：长连接推送仅发轻量提示（不双传 events 载荷），且对端导入和本机上传均无自回声重跑。
#[test]
fn long_connection_eliminates_self_echo_and_sends_lightweight_pushes() {
    let w = World::new("daemon-no-echo");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let up_log = w.root.join("up.jsonl");
    let down_log = w.root.join("down.jsonl");
    let wrap = w.root.join("bin").join("wrap-ssh");
    common::write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\nwhile [ $# -gt 2 ]; do shift; done\nif echo \"$2\" | grep -q \"aigit-upstream serve\"; then\n  tee -a '{}' | sh -c \"$2\" | tee -a '{}'\nelse\n  exec sh -c \"$2\"\nfi\n",
            up_log.display(),
            down_log.display()
        ),
    );
    let url = format!("srv:{}", w.server.display());
    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", wrap.to_str().unwrap()],
    );
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);

    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    let count_matching = |path: &std::path::Path, pat: &str| -> usize {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(pat))
            .count()
    };
    wait_for("首次连接完成", Duration::from_secs(10), || {
        count_matching(&up_log, "\"op\":\"hello\"") >= 1
    });
    std::thread::sleep(Duration::from_millis(600));
    let h0 = count_matching(&up_log, "\"op\":\"hello\"");
    let p0 = count_matching(&down_log, "\"push\":");
    assert_eq!(h0, 1, "首次连接只同步一次，不应自回声");

    // 1. beta 发一个改动 -> alpha 只多同步 1 次（down::import 不自回声），推送是轻量提示。
    w.edit(&b, "f1.txt", 1, "beta-change");
    let cb = w.change(&b);
    w.sync(&b);
    wait_for("alpha 拿到 beta 改动", Duration::from_secs(10), || {
        w.aigit(&a.repo, &["show", &cb, "--json"]).code == 0
    });
    std::thread::sleep(Duration::from_millis(1200));
    let h1 = count_matching(&up_log, "\"op\":\"hello\"");
    let p1 = count_matching(&down_log, "\"push\":");
    assert_eq!(h1 - h0, 1, "导入远端改动不应触发自回声同步");
    assert_eq!(p1 - p0, 1, "服务器应只推一次轻量提示");
    let push_line = std::fs::read_to_string(&down_log)
        .unwrap()
        .lines()
        .find(|l| l.contains("\"push\":"))
        .unwrap()
        .to_string();
    let push_val: serde_json::Value = serde_json::from_str(&push_line).unwrap();
    assert_eq!(push_val["push"], "events");
    assert!(
        push_val.get("events").is_none(),
        "推送不能双传完整 events：{push_line}"
    );
    assert!(push_line.len() < 80, "轻量推送应很短：{push_line}");

    // 2. alpha 本机发一个改动 -> alpha 只多同步 1 次，且服务器不把 alpha 自己的事件推回来。
    w.edit(&a, "f0.txt", 1, "alpha-change");
    let ca = w.change(&a);
    wait_for(
        "服务器收到 alpha 改动",
        Duration::from_secs(10),
        || w.aigit(&w.server, &["show", &ca, "--json"]).code == 0,
    );
    std::thread::sleep(Duration::from_millis(1200));
    let h2 = count_matching(&up_log, "\"op\":\"hello\"");
    let p2 = count_matching(&down_log, "\"push\":");
    assert_eq!(h2 - h1, 1, "本机上传改动后不应触发服务器自回声同步");
    assert_eq!(p2 - p1, 0, "服务器不应把本机自己的 publish 事件推回来");
}

// 回归 M14：守护进程长连接期间本机中心机器号变化时，watch_local 每轮核对最新机器号、
// 立即触发重连并用新机器号发 hello 与上传改动，不僵死在旧号上。
#[test]
fn daemon_reconnects_when_local_machine_id_changes() {
    let w = World::new("daemon-machine-change");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    wait_for("首次同步完成", Duration::from_secs(10), || {
        status(&w, &a)["last_ok"].is_i64()
    });

    // 把本机中心的 machine_id 改成新值，再发一个改动：watch_local 必须立刻认出新号并重连同步。
    let new_id = "abcdef0123456789abcdef0123456789";
    let db = rusqlite::Connection::open(a.repo.join(".git/aigit/state.db")).unwrap();
    db.execute(
        "INSERT INTO meta(key, value) VALUES('machine', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [new_id],
    )
    .unwrap();
    drop(db);

    w.edit(&a, "f0.txt", 1, "after-id-change");
    let change = w.change(&a);
    wait_for(
        "换号后改动应被守护进程立刻送上服务器",
        Duration::from_secs(10),
        || {
            let s = w.aigit(&w.server, &["show", &change, "--json"]);
            s.code == 0 && s.json["dir"]["machine"] == new_id
        },
    );
    assert_eq!(status(&w, &a)["machine"], new_id);
}

// 回归 #2：`pre-land` 尊重内核传入的 `GIT_DIR`，且从 `pre-land` 拉起的守护进程不继承 `AIGIT_HOOK`。
#[test]
fn pre_land_honors_git_dir_and_spawned_daemon_clears_aigit_hook() {
    let w = World::new("preland-env");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    w.edit(&a, "f0.txt", 1, "from-preland");
    let change = w.change(&a);
    let ver = w.ok(&a.repo, &["show", &change])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let outside = w.root.join("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    let payload = serde_json::json!({
        "stage": "land",
        "entry": 42,
        "change": {"id": change},
        "version": ver,
    });
    let mut cmd = w.cmd(std::path::Path::new(common::UPSTREAM), &outside);
    cmd.arg("pre-land")
        .env("GIT_DIR", a.repo.join(".git"))
        .env("AIGIT_HOOK", "pre-land")
        .env("AIGIT_UPSTREAM_NO_DAEMON", "0")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    aigit_plugin_kit::testing::write_stdin(
        child.stdin.take().unwrap(),
        payload.to_string().as_bytes(),
    );
    let out = child.wait_with_output().unwrap();
    let _guard = Running(&w, a.clone());
    assert!(
        out.status.success(),
        "pre-land 应经 GIT_DIR 发现仓库并成功：stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("pre-land json decision");
    assert_eq!(said["decision"], "pending", "{said}");

    wait_for(
        "pre-land 拉起的守护进程运行中",
        Duration::from_secs(10),
        || status(&w, &a)["running"].is_u64(),
    );
    let pid = status(&w, &a)["running"].as_u64().unwrap();
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read(format!("/proc/{pid}/environ")) {
            let vars: Vec<String> = raw
                .split(|&b| b == 0)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            assert!(
                !vars.iter().any(|v| v.starts_with("AIGIT_HOOK=")),
                "守护进程不应继承 AIGIT_HOOK：{vars:?}"
            );
            assert!(
                !vars.iter().any(|v| v.starts_with("GIT_DIR=")),
                "守护进程不应继承 GIT_DIR：{vars:?}"
            );
        }
    }
    let _ = pid;
}
