//! 同步程序生命周期：事件拉起（不手动跑 `aigit multi run`）、单实例锁、`idleExit` 自动退出、
//! `on-event` 零 git 进程核对、以及 `AIGIT_TEST_PAUSE` 暂停后强杀恢复。

mod common;
use common::{Cluster, MULTI, collect_git_trace, wait_for_ok, wait_until};
use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn on_event_runs_zero_git_processes() {
    let cluster = Cluster::new("onevent-zero", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    // 预先拿住锁，使 on-event 走完整发现与锁探测路径并直接退出，纯净测量 on-event 自身进程数。
    let _lock =
        aigit_plugin_kit::fsutil::try_lock_exclusive(&a.data_dir().join("multi").join("lock"))
            .unwrap()
            .expect("acquire multi lock");

    let trace_dir = cluster.root.join("trace-onevent");
    fs::create_dir_all(&trace_dir).unwrap();
    let aigit_exe = a.inner.aigit.to_string_lossy().into_owned();
    let data_dir = a.data_dir().to_string_lossy().into_owned();
    let out = a.inner.exec(
        MULTI,
        &a.repo().join(".git"),
        &["on-event"],
        &[
            ("AIGIT_EXE", aigit_exe.as_str()),
            ("AIGIT_DIR", data_dir.as_str()),
            ("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap()),
        ],
        Some(b"{\"seq\":1,\"kind\":\"version\",\"change\":\"deadbeef\"}\n"),
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);

    let gits = collect_git_trace(&trace_dir);
    assert!(
        gits.is_empty(),
        "on-event must run 0 git processes, got: {gits:?}"
    );
}

#[test]
fn event_driven_sync_across_two_machines_and_single_instance_lock() {
    let cluster = Cluster::new("daemon-auto", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "20");
    b.config("aigit-multi.pollInterval", "1");
    b.config("aigit-multi.pushInterval", "0");
    b.config("aigit-multi.idleExit", "20");

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    // 两边只用普通 `aigit publish`（允许后台事件投递），不手动调用任何 `aigit multi run`。
    a.write(&wa, "from_a.txt", "auto from alpha\n");
    let ca = a.publish_live(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    b.write(&wb, "from_b.txt", "auto from beta\n");
    let cb = b.publish_live(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 显式催一次 `aigit plugin run` 确保事件队列立即投递到 on-event（仍不跑任何 multi 命令）。
    let _ = a.inner.aigit_raw(a.repo(), &["plugin", "run"], &[], None);
    let _ = b.inner.aigit_raw(b.repo(), &["plugin", "run"], &[], None);

    // 等两边中心自动互相看见对方的改动。
    wait_for_ok("beta receives alpha's change via daemon", || {
        let open = b.open_changes();
        if open.iter().any(|c| c["id"] == ca) {
            Ok(())
        } else {
            Err(format!("beta open={open:?}, status={}", b.status_json()))
        }
    });
    wait_for_ok("alpha receives beta's change via daemon", || {
        let open = a.open_changes();
        if open.iter().any(|c| c["id"] == cb) {
            Ok(())
        } else {
            Err(format!("alpha open={open:?}, status={}", a.status_json()))
        }
    });

    // 同步程序正在跑时：status.running == true；再起第二个 run 立刻退出 0；run --once 退出 0 并说明。
    assert_eq!(a.status_json()["running"], true);
    let start = Instant::now();
    let dup_run = a.multi(&["run"]);
    assert_eq!(dup_run.code, 0, "{} {}", dup_run.out, dup_run.err);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "second daemon must exit immediately"
    );

    let busy_once = a.run_once();
    assert_eq!(busy_once.code, 0, "{} {}", busy_once.out, busy_once.err);
    assert_eq!(busy_once.json["skipped"], true);
    assert_eq!(busy_once.json["reason"], "running");
}

#[test]
fn daemon_exits_automatically_after_idle_exit() {
    let cluster = Cluster::new("idle-exit", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "2");

    let mut cmd = a.inner.command(MULTI, a.repo());
    cmd.args(["run"])
        .env("AIGIT_EXE", &a.inner.aigit)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();

    // 等锁被拿住，说明同步程序确实启动了。
    wait_until("daemon acquires lock", Duration::from_secs(10), || {
        a.status_json()["running"] == true
    });

    // 过 idleExit（2 秒）后应自动退出 0 并放锁。
    let out = aigit_plugin_kit::testing::wait_child_output(
        "daemon idleExit",
        child,
        Duration::from_secs(15),
    );
    assert!(
        out.status.success(),
        "daemon failed: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(a.status_json()["running"], false);
}

#[test]
fn pause_before_push_then_kill_and_recover() {
    let cluster = Cluster::new("pause-kill", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "p.txt", "pause content\n");
    let pub_out = a.publish(&wa);
    let cid = pub_out["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ver = pub_out["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let pause_dir = cluster.root.join("pause");
    fs::create_dir_all(&pause_dir).unwrap();
    let pause_spec = format!("before_push:1={}", pause_dir.display());

    let mut cmd = a.inner.command(MULTI, a.repo());
    cmd.args(["run", "--once", "--json"])
        .env("AIGIT_EXE", &a.inner.aigit)
        .env("AIGIT_TEST_PAUSE", &pause_spec)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();

    wait_until("pause point reached", Duration::from_secs(15), || {
        pause_dir.join("reached").exists()
    });
    // 在写完本地现状单、尚未 git push 前强杀进程。
    let _ = child.kill();
    let _ = child.wait();

    // 远端还没有这个版本引用。
    let ver_ref = format!("refs/aigit/v/{cid}/{ver}");
    assert!(!cluster.remote_refs().contains_key(&ver_ref));

    // 重跑一轮：完整补齐并推送。
    a.run_once_ok();
    assert!(
        cluster.remote_refs().contains_key(&ver_ref),
        "recovery round must push missing version ref"
    );
}
