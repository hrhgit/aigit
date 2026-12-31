//! 服务生命周期与缓存边界：重启窗口旧 `server.json`（#24）与 `Cache.shows` 陈旧刷新。

use crate::common::{self, Lab, Sse, get_json};
use aigit_test_kit::wait_for;
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn lock_held(lock_path: &Path) -> bool {
    let Ok(f) = File::options().write(true).open(lock_path) else {
        return false;
    };
    matches!(f.try_lock(), Err(TryLockError::WouldBlock))
}

fn slow_test_plugin(lab: &Lab, delay_secs: &str) {
    let plugin = lab.root.join("bin").join("aigit-test");
    let script =
        format!("#!/bin/sh\nsleep {delay_secs}\necho '{{\"ok\":true,\"installed\":false}}'\n");
    fs::write(&plugin, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&plugin, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn startup_request_is_reaped_before_ready() {
    let lab = Lab::new("startup-stream");
    let center = lab.root.join("watch-center");
    lab.write_exec(
        &center,
        &format!(
            r#"#!/bin/sh
if [ "$*" = 'request --stream' ]; then
    '{real}' "$@" || exit $?
    touch "$0.closed"
else
    exec '{real}' "$@"
fi
"#,
            real = common::aigit_bin().display(),
        ),
    );
    let start = lab.exec(
        common::web_bin(),
        &lab.repo(),
        &["start", "--json"],
        &[("AIGIT_EXE", center.to_str().unwrap())],
        None,
    );
    assert_eq!(start.json["running"], true, "{start:?}");
    assert!(center.with_extension("closed").is_file());
    assert_eq!(lab.web(&["status"])["pid"], start.json["pid"]);
    lab.web(&["stop"]);
}

/// #24：崩溃遗留旧 `server.json` 后立刻重启，新 `_serve` 持锁运行 `Hub::new` 期间：
/// 1. `status` 不能报旧 PID 的假 `unreachable` 警报，应识别为启动中；
/// 2. `stop` 必须停掉新服务而不是误杀旧 PID 后报 `stuck`。
#[test]
fn restart_window_with_stale_server_json_status_and_stop_do_not_use_dead_pid() {
    let lab = Lab::new("restart-window");
    let center = lab.root.join("slow-center.sh");
    lab.write_exec(
        &center,
        &format!(
            "#!/bin/sh\nsleep 2\nexec '{}' \"$@\"\n",
            common::aigit_bin().display()
        ),
    );
    let web_dir = lab.repo().join(".git").join("aigit").join("web");
    fs::create_dir_all(&web_dir).unwrap();
    let stale_pid: u64 = 999_999_999;
    let stale = json!({
        "nonce": "stale-nonce",
        "pid": stale_pid,
        "addr": "127.0.0.1:1",
        "url": "http://127.0.0.1:1/",
        "token": "dead-token",
        "started": 1,
    });
    fs::write(web_dir.join("server.json"), stale.to_string()).unwrap();

    // 直接拉起 `_serve`，模拟崩溃后刚拿到 `server.lock`、正在跑耗时 `Hub::new` 的启动窗口。
    let repo_str = lab.repo().to_string_lossy().into_owned();
    let mut child = Command::new(common::web_bin())
        .current_dir(lab.repo())
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", &center)
        .env("PATH", {
            let mut p = vec![lab.root.join("bin")];
            if let Some(old) = std::env::var_os("PATH") {
                p.extend(std::env::split_paths(&old));
            }
            std::env::join_paths(p).unwrap()
        })
        .args(["-C", &repo_str, "_serve", "--nonce", "fresh-nonce"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let real_pid = u64::from(child.id());

    // 等新 `_serve` 拿到 server.lock（仍处于 2 秒的 Hub::new 窗口中）。
    let lock_path = web_dir.join("server.lock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock_held(&lock_path) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(lock_held(&lock_path), "_serve 应已持有 server.lock");
    // 给 write_json 极短时间落盘（如果有的话），仍在 2 秒窗口内。
    std::thread::sleep(Duration::from_millis(50));

    let st = lab.web(&["status"]);
    assert_eq!(st["running"], true, "{st}");
    assert_eq!(
        st["alarms"],
        json!([]),
        "启动窗口内不能把旧 server.json 当成 unreachable 警报：{st}"
    );
    assert_eq!(
        st["pid"],
        json!(real_pid),
        "启动窗口内应报告新服务 PID，而非旧 PID {stale_pid}：{st}"
    );
    assert_eq!(st["starting"], true, "应显式标明启动中：{st}");

    // 停掉启动中的新服务：不能因尝试杀旧 PID 而报 stuck。
    let (ok, stopped) = lab.try_aigit(&lab.repo(), &["web", "stop"], None);
    let _ = child.wait();
    assert!(ok, "启动窗口内 stop 应成功停掉新服务：{stopped}");
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(!lock_held(&lock_path), "stop 返回后锁应已释放");
}

/// #24：崩溃遗留旧 `server.json` 后重启期间，并发的第二个 `aigit web start` 必须等新服务就绪并
/// 返回真实的 url/pid，而不是旧 `server.json` 里的死地址。
#[test]
fn refresh_restarts_a_killed_server_but_respects_stop() {
    let lab = Lab::new("resume");
    lab.web(&["install"]);
    lab.web(&["_tick"]);
    assert_eq!(lab.web(&["status"])["running"], false);
    let pid = lab.web(&["start"])["pid"].as_u64().unwrap() as u32;
    assert!(aigit_plugin_kit::platform::kill_pid(pid));
    aigit_test_kit::wait_for("server lock released", || {
        !lock_held(&lab.data_dir().join("web/server.lock"))
    });
    lab.web(&["_tick"]);
    let status = lab.web(&["status"]);
    assert_eq!(status["running"], true, "{status}");
    assert_ne!(status["pid"], pid);
    lab.web(&["stop"]);
    lab.web(&["_tick"]);
    assert_eq!(lab.web(&["status"])["running"], false);
}

#[test]
fn concurrent_start_during_restart_window_returns_new_ready_url() {
    let lab = Lab::new("concurrent-start");
    slow_test_plugin(&lab, "1");
    let web_dir = lab.repo().join(".git").join("aigit").join("web");
    fs::create_dir_all(&web_dir).unwrap();
    let stale = json!({
        "nonce": "stale-nonce",
        "pid": 999_999_998,
        "addr": "127.0.0.1:1",
        "url": "http://127.0.0.1:1/",
        "token": "dead-token",
        "started": 1,
    });
    fs::write(web_dir.join("server.json"), stale.to_string()).unwrap();

    let repo_str = lab.repo().to_string_lossy().into_owned();
    let mut child = Command::new(common::web_bin())
        .current_dir(lab.repo())
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", common::aigit_bin())
        .env("PATH", {
            let mut p = vec![lab.root.join("bin")];
            if let Some(old) = std::env::var_os("PATH") {
                p.extend(std::env::split_paths(&old));
            }
            std::env::join_paths(p).unwrap()
        })
        .args(["-C", &repo_str, "_serve", "--nonce", "fresh-nonce"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let real_pid = u64::from(child.id());

    let lock_path = web_dir.join("server.lock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock_held(&lock_path) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(lock_held(&lock_path));

    let started = lab.web(&["start"]);
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(started["running"], true, "{started}");
    assert_eq!(started["started"], false, "{started}");
    assert_eq!(started["pid"], json!(real_pid), "{started}");
    assert_ne!(started["url"], "http://127.0.0.1:1/", "{started}");

    let addr: std::net::SocketAddr = started["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    assert_eq!(get_json(addr, "/api/health")["pid"], json!(real_pid));

    let _ = lab.web(&["stop"]);
    let _ = child.wait();
}

/// 确定性覆盖 `try_lock()` 之后、`write_json("starting")` 完成之前的极窄空档：
/// 即使 `server.lock` 已被新进程占住而旧 `server.json` 尚未被覆写，
/// `status` 不得报旧 PID 的假 `unreachable` 警报，`start` 也不得直接返回旧 PID/死地址。
#[test]
fn start_and_status_ignore_stale_server_json_before_starting_is_written() {
    let lab = Lab::new("pre-starting-window");
    let web_dir = lab.repo().join(".git").join("aigit").join("web");
    fs::create_dir_all(&web_dir).unwrap();
    let stale_pid: u64 = 999_999_998;
    let stale = json!({
        "nonce": "stale-nonce",
        "pid": stale_pid,
        "addr": "127.0.0.1:1",
        "url": "http://127.0.0.1:1/",
        "token": "dead-token",
        "started": 1,
    });
    fs::write(web_dir.join("server.json"), stale.to_string()).unwrap();

    // 模拟 `_serve` 刚拿到 `server.lock`、尚未完成 `write_json("starting")` 的空档。
    let lock_file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(web_dir.join("server.lock"))
        .unwrap();
    lock_file.try_lock().unwrap();

    let st = lab.web(&["status"]);
    assert_eq!(st["running"], true, "{st}");
    assert_eq!(st["starting"], true, "{st}");
    assert_eq!(st["pid"], Value::Null, "不应暴露旧 PID：{st}");
    assert_eq!(
        st["alarms"],
        json!([]),
        "不应报旧 PID 的假 unreachable：{st}"
    );

    // `start` 进入 `wait_ready` 时锁仍被占且 `server.json` 仍是旧文件，必须等待而不是返回 999999998。
    let root = lab.root.clone();
    let handle = std::thread::spawn(move || {
        let out = Command::new(common::web_bin())
            .current_dir(root.join("repo"))
            .env("HOME", &root)
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("AIGIT_EXE", common::aigit_bin())
            .args(["--json", "-C", root.join("repo").to_str().unwrap(), "start"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "start failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    });
    std::thread::sleep(Duration::from_millis(200));
    drop(lock_file);

    let started = handle.join().unwrap();
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(started["running"], true, "{started}");
    assert_ne!(started["pid"], json!(stale_pid), "{started}");
    assert_ne!(started["url"], "http://127.0.0.1:1/", "{started}");
    let addr: std::net::SocketAddr = started["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    assert_eq!(get_json(addr, "/api/health")["pid"], started["pid"]);
}

/// #24：开放改动的工作目录被删后，`ls` 字段没变、也没有新事件，但刷新后 `Cache.shows`
/// 不能永久停留在 `gone: false`，必须识别出 `dir_gone` 决策卡。
#[test]
fn deleted_worktree_refreshes_stale_show_cache_and_emits_dir_gone_decision() {
    let lab = Lab::new("stale-show");
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "changed\n");
    let change = lab.publish(&a);

    // 挂一个返回 pending 的 pre-land 钩子，让改动因排队保持 open（即使目录被删也不自动关）。
    let hook = lab.root.join("bin").join("aigit-hold");
    fs::write(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"pending\",\"reason\":\"wait\"}'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    lab.aigit(&lab.repo(), &["plugin", "add", "hold", "--pre-land"]);
    let ver = lab.aigit(&lab.repo(), &["show", &change])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let enq = json!({"protocol": 2, "op": "enqueue", "change": change, "version": ver, "message": "hold"});
    assert!(
        lab.try_aigit(&lab.repo(), &["request"], Some(&enq.to_string()))
            .0
    );
    let _ = lab.aigit(&lab.repo(), &["queue", "run"]);

    let addr = lab.start();
    let before = get_json(addr, "/api/state");
    assert!(
        before["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["kind"] != "dir_gone"),
        "删除目录前不应有 dir_gone：{before}"
    );

    // 删掉工作目录：无新内核事件，ls 的 versions/conflicts/landed/state 全都不变。
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", a.to_str().unwrap()],
    );
    assert!(!a.exists());

    // 等超过 refresh=1s 后查 /api/state（触发一次按需刷新）。
    std::thread::sleep(Duration::from_millis(1200));
    let mut after = Value::Null;
    aigit_test_kit::wait_for("后台更新发现目录已删", || {
        after = get_json(addr, "/api/state");
        after["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["kind"] == "dir_gone")
    });
    let gone_dir: Option<&Value> = after["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["dirs"].as_array().into_iter().flatten())
        .find(|d| d["change"] == change.as_str());
    assert_eq!(gone_dir.unwrap()["gone"], true, "{after}");
}

/// 本机有没有替这个服务等新事件的进程。
#[cfg(unix)]
fn listening(lab: &Lab) -> bool {
    let pid = lab.web(&["status"])["pid"].as_u64().unwrap();
    let out = Command::new("ps")
        .args(["-A", "-o", "ppid=,args="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let line = line.trim_start();
        line.starts_with(&format!("{pid} ")) && line.contains("events") && line.contains("--wait")
    })
}

/// 没有页面连着时不监听事件。页面连上来先补齐错过的，再接着收新的。
#[cfg(unix)]
#[test]
fn listens_only_while_a_page_is_open() {
    let lab = Lab::new("idle-listen");
    let repo = lab.repo();
    // 关掉定时重看，新事件只能靠监听得知。
    lab.git(&repo, &["config", "aigit-web.refresh", "0"]);
    let addr = lab.start();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!listening(&lab), "没人看时不该监听");

    let a = lab.connect("a");
    lab.write(&a, "missed.txt", "没人看时的改动\n");
    lab.publish(&a);
    let mut page = Sse::open(addr, Some(0));
    let within = Duration::from_secs(30);
    let (seen, found) = page.until(within, |p| p.data.to_string().contains("missed.txt"));
    assert!(found.is_some(), "没补上没人看时的改动：{seen:?}");
    wait_for("开始监听", || listening(&lab));
    lab.write(&a, "live.txt", "有人看时的改动\n");
    lab.publish(&a);
    let (seen, found) = page.until(within, |p| p.data.to_string().contains("live.txt"));
    assert!(found.is_some(), "没收到新的改动：{seen:?}");
}

/// #25：`stop` 立刻终止 `aigit events --wait 30` 而不是干等 30 秒。
#[test]
fn stop_exits_promptly_without_waiting_on_events() {
    let lab = Lab::new("events-wait");
    let addr = lab.start();
    let _page = Sse::open(addr, None);
    #[cfg(unix)]
    wait_for("有页面连着，开始监听", || listening(&lab));

    let t0 = Instant::now();
    let stopped = lab.web(&["stop"]);
    let elapsed = t0.elapsed();
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(
        elapsed < Duration::from_secs(5),
        "stop 不应等待 events --wait 30 超时，实际耗时 {elapsed:?}"
    );
}

#[test]
fn install_uninstall_and_status_installed_field() {
    let lab = Lab::new("web-install");

    let before = lab.web(&["status"]);
    assert_eq!(before["ok"], true, "{before}");
    assert_eq!(before["installed"], false, "{before}");
    assert_eq!(before["running"], false, "{before}");
    assert_eq!(before["daemon_outdated"], false);

    let i1 = lab.web(&["install"]);
    assert_eq!(i1["ok"], true, "{i1}");
    assert_eq!(i1["installed"], true, "{i1}");
    assert_eq!(i1["changed"], true, "{i1}");

    let i2 = lab.web(&["install"]);
    assert_eq!(i2["ok"], true, "{i2}");
    assert_eq!(i2["installed"], true, "{i2}");
    assert_eq!(i2["changed"], false, "{i2}");

    let st = lab.web(&["status"]);
    assert_eq!(st["installed"], true, "{st}");
    assert_eq!(st["running"], false, "{st}");

    // 启动服务后 uninstall：必须先停掉服务，再撤掉 aigit.status 登记。
    let _addr = lab.start();
    let running = lab.web(&["status"]);
    assert_eq!(running["running"], true);
    assert_eq!(running["daemon_outdated"], false);

    let u1 = lab.web(&["uninstall"]);
    assert_eq!(u1["ok"], true, "{u1}");
    assert_eq!(u1["installed"], false, "{u1}");
    assert_eq!(u1["changed"], true, "{u1}");
    assert_eq!(u1["stopped"], true, "{u1}");

    let after = lab.web(&["status"]);
    assert_eq!(after["installed"], false, "{after}");
    assert_eq!(after["running"], false, "{after}");
    assert_eq!(
        after["registration"]["missing"],
        serde_json::json!(["aigit.status"]),
        "{after}"
    );
    let after_txt = lab.exec(common::web_bin(), &lab.repo(), &["status"], &[], None);
    assert_eq!(after_txt.code, 0, "{} {}", after_txt.out, after_txt.err);
    assert!(
        after_txt.out.contains("aigit.status") && after_txt.out.contains("aigit web install"),
        "未登记时文字 status 必须报缺 aigit.status 并给补齐命令：\n{}",
        after_txt.out
    );

    let u2 = lab.web(&["uninstall"]);
    assert_eq!(u2["ok"], true, "{u2}");
    assert_eq!(u2["installed"], false, "{u2}");
    assert_eq!(u2["changed"], false, "{u2}");
    assert_eq!(u2["stopped"], false, "{u2}");
}

#[test]
fn status_without_data_dir_is_readonly() {
    let repo = common::TestRepo::new("aigit-web-it", "status-ro", common::web_bin());
    repo.write(&repo.repo, "f.txt", "one\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    let r = repo.exec(
        common::web_bin(),
        &repo.repo,
        &["status", "--json"],
        &[],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["installed"], false, "{}", r.out);
    assert_eq!(r.json["running"], false, "{}", r.out);
    assert!(
        !repo.data_dir().exists(),
        "readonly status must not create .git/aigit/"
    );
}

#[test]
fn help_matches_install_config() {
    let lab = Lab::new("help-reg");
    let added = aigit_test_kit::assert_help_matches_install_config(
        &lab,
        common::web_bin(),
        Some("web"),
        &["aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/web.md",
        &["aigit web install", "aigit web uninstall"],
        &added,
        &["aigit."],
    );
}
