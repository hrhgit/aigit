//! 同步程序生命周期：事件拉起、两把锁（`daemon.lock` 与 `round.lock`）、`run --once` 不跳过、
//! 常驻模式拒收 `--json`、`idleExit` 自动退出、`on-event` 零 git 进程、暂停后强杀恢复。

mod common;
use common::{Cluster, MULTI, WAIT_LIMIT, collect_git_trace, wait_for_ok, wait_until};
use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn on_event_runs_zero_git_processes() {
    let cluster = Cluster::new("onevent-zero", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    // 预先拿住 daemon.lock，测 on-event 探测路径起 0 个 git 进程。
    let _lock = aigit_plugin_kit::fsutil::try_lock_exclusive(
        &a.data_dir().join("multi").join("daemon.lock"),
    )
    .unwrap()
    .expect("acquire daemon.lock");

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
fn event_driven_sync_across_two_machines_and_locks() {
    let cluster = Cluster::new("daemon-auto", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // idleExit 远大于 WAIT_LIMIT，避免高负载下测试还没跑完常驻进程就提前退出（F-30）。
    for m in [a, b] {
        m.config("aigit-multi.pollInterval", "1");
        m.config("aigit-multi.pushInterval", "0");
        m.config("aigit-multi.idleExit", "180");
    }

    let wa = a.connect("wa");
    let wb = b.connect("wb");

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

    let r1 = a.inner.aigit_raw(a.repo(), &["plugin", "run"], &[], None);
    let r2 = b.inner.aigit_raw(b.repo(), &["plugin", "run"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);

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

    // 常驻在跑时：status.running == true；再起第二个 run 直接退出 0；
    // run --once 拿 round.lock 自己做一轮，不跳过！
    assert_eq!(a.status_json()["running"], true);
    let start = Instant::now();
    let dup_run = a.multi(&["run"]);
    assert_eq!(dup_run.code, 0, "{} {}", dup_run.out, dup_run.err);
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "second daemon must exit promptly"
    );

    let once_while_running = a.run_once_ok();
    assert_eq!(once_while_running["ok"], true);
    assert!(once_while_running.get("skipped").is_none());

    // 常驻模式不收 --json。
    let bad_json = a.multi(&["run", "--json"]);
    assert_ne!(bad_json.code, 0);
    assert_eq!(bad_json.json["error"], "usage");
}

#[test]
fn daemon_exits_automatically_after_idle_exit() {
    let cluster = Cluster::new("idle-exit", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "3");

    let mut cmd = a.inner.command(MULTI, a.repo());
    cmd.args(["run"])
        .env("AIGIT_EXE", &a.inner.aigit)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();

    // 等锁被拿住，或者若极高负载下已跑完退出也接受（通过 wait_child_output 验证正常退出 0）。
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if a.status_json()["running"] == true {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let out = aigit_plugin_kit::testing::wait_child_output("daemon idleExit", child, WAIT_LIMIT);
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
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_TEST_PAUSE", &pause_spec)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();

    wait_until("pause point reached", WAIT_LIMIT, || {
        pause_dir.join("reached").exists()
    });
    let _ = child.kill();
    let _ = child.wait();

    let ver_ref = format!("refs/aigit/v/{cid}/{ver}");
    assert!(!cluster.remote_refs().contains_key(&ver_ref));

    a.run_once_ok();
    assert!(
        cluster.remote_refs().contains_key(&ver_ref),
        "recovery round must push missing version ref"
    );
}
