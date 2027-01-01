//! 同步程序生命周期：事件拉起、两把锁（`daemon.lock` 与 `round.lock`）、`run --once` 不跳过、
//! 常驻模式拒收 `--json`、`idleExit` 自动退出、`on-event` 零 git 进程、暂停后强杀恢复。

use crate::common::{
    Cluster, PausedRun, WAIT_LIMIT, collect_git_trace, multi_bin, spawn_daemon, wait_for_ok,
};
use std::fs;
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
        multi_bin(),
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
        m.config_unset("aigit-multi.paused");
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
fn daemon_uses_final_config_after_waiting_for_round_lock() {
    let cluster = Cluster::new("config-switch-race", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    let work = a.connect("draft");
    a.write(&work, "draft.txt", "must stay local\n");
    a.publish(&work);

    let next_remote = cluster.root.join("main-only.git");
    let init = a.inner.git_try(
        &cluster.root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            next_remote.to_str().unwrap(),
        ],
    );
    assert_eq!(init.code, 0, "{} {}", init.out, init.err);
    a.inner.git(
        a.repo(),
        &["remote", "add", "main-only", next_remote.to_str().unwrap()],
    );
    a.inner.git(a.repo(), &["push", "-q", "main-only", "main"]);

    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pushInterval", "0");

    // The daemon reads the new remote with the old versions setting, then
    // waits here while the final main-only setting is written.
    let round_lock = aigit_plugin_kit::fsutil::try_lock_exclusive(
        &a.data_dir().join("multi").join("round.lock"),
    )
    .unwrap()
    .expect("hold round.lock");
    a.config("aigit-multi.remote", "main-only");
    let child = spawn_daemon(a, &[]);
    crate::common::wait_until(
        "daemon is started and waiting for round.lock",
        WAIT_LIMIT,
        || a.status_json()["running"] == true,
    );
    a.config("aigit-multi.versions", "false");
    drop(round_lock);

    wait_for_ok("daemon completes the main-only round", || {
        let status = a.status_json();
        if status["remote"] == "main-only"
            && status["versions"] == false
            && status["last_round"]["ok"] == true
        {
            Ok(())
        } else {
            Err(format!("status={status}"))
        }
    });

    let refs = a
        .inner
        .git(&next_remote, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        !refs.lines().any(|name| name.starts_with("refs/aigit/")),
        "main-only remote must receive no aigit draft or machine refs: {refs}"
    );
    a.stop_sync();
    let output = child.wait_output("main-only config switch", WAIT_LIMIT);
    assert!(
        output.status.success(),
        "daemon failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn daemon_exits_automatically_after_idle_exit() {
    let cluster = Cluster::new("idle-exit", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "3");

    let child = spawn_daemon(a, &[]);

    // 等锁被拿住，或者若极高负载下已跑完退出也接受（通过 wait_output 验证正常退出 0）。
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if a.status_json()["running"] == true {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let out = child.wait_output("daemon idleExit", WAIT_LIMIT);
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

    let mut paused = PausedRun::spawn(
        a,
        &["run", "--once", "--json"],
        "before_push:1",
        cluster.root.join("pause"),
        &[],
    );
    paused.wait_ready("pause point reached");
    paused.kill_and_wait();

    let ver_ref = format!("refs/aigit/v/{cid}/{ver}");
    assert!(!cluster.remote_refs().contains_key(&ver_ref));

    a.run_once_ok();
    assert!(
        cluster.remote_refs().contains_key(&ver_ref),
        "recovery round must push missing version ref"
    );
}

#[test]
fn idle_daemon_compacts_repeated_subscription_packs() {
    use aigit_plugin_kit::git::{cat_file_batch, command, output};
    let c = Cluster::new("pack-maintenance", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    b.install_origin();
    b.config_unset("aigit-multi.paused");
    b.config("aigit-multi.idleExit", "180");
    let trace = c.root.join("pack-trace");
    fs::create_dir(&trace).unwrap();
    let mut daemon = spawn_daemon(b, &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())]);
    let packs = b.repo().join(".git/objects/pack");
    let count = || {
        fs::read_dir(&packs)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "pack"))
            .count()
    };
    let mut received = Vec::new();
    for wave in 0..3 {
        // Exercise the packed receive path with tiny inputs. The objects
        // model batches arriving without a local landing or queue check.
        for batch in 0..40 {
            let bytes = format!("subscription batch {wave}/{batch}\n");
            let oid = output(
                command(a.repo()).args(["hash-object", "-w", "--stdin"]),
                Some(bytes.as_bytes()),
            )
            .unwrap()
            .checked(|| "hash object".into())
            .unwrap()
            .text();
            let pack = output(
                command(a.repo()).args(["pack-objects", "--stdout"]),
                Some(format!("{oid}\n").as_bytes()),
            )
            .unwrap()
            .checked(|| "write pack".into())
            .unwrap()
            .stdout;
            output(
                command(b.repo()).args(["index-pack", "--stdin", "--fix-thin", "--strict"]),
                Some(&pack),
            )
            .unwrap()
            .checked(|| "receive pack".into())
            .unwrap();
            received.push((oid, bytes));
        }
        wait_for_ok("idle daemon merges accumulated packs", || {
            let current = count();
            if current < 32 {
                Ok(())
            } else {
                Err(format!("{current} packs after wave {wave}"))
            }
        });
    }
    let ids: Vec<_> = received.iter().map(|(oid, _)| oid.as_str()).collect();
    let objects = cat_file_batch(b.repo(), &ids).unwrap();
    for ((oid, bytes), object) in received.into_iter().zip(objects) {
        assert_eq!(object.as_deref(), Some(bytes.as_bytes()), "{oid}");
    }
    let messages = collect_git_trace(&trace);
    assert!(messages.iter().any(|s| s == "repack"), "{messages:?}");
    daemon.kill_and_wait();
    c.stop_and_assert_clean();
}

/// 首次读取与订阅登记之间发布。之后让一次旧读晚于最后一次发布才返回，
/// 并断掉只读流。两次发布都关闭事件投递，远端轮询间隔长于测试等待上限。
/// 最后扣住新一次等待，确认停用无需等到轮询到期。
#[cfg(unix)]
#[test]
fn last_publish_survives_registration_gap_stale_reply_and_stream_restart() {
    let cluster = Cluster::new("daemon-last-event", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let work = a.connect("draft");
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "180");
    a.config("aigit-multi.idleExit", "0");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.notify", "true");
    let relay = cluster.root.join("center-probe");
    a.inner.write_exec(
        &relay,
        r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, time
root = pathlib.Path(__file__).parent
args = [os.environ['REAL_CENTER'], *sys.argv[1:]]
if args[1:] != ['request', '--stream'] or not os.environ.get('AIGIT_NO_RUNNER'):
    os.execv(args[0], args)
with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    for line in sys.stdin.buffer:
        request = json.loads(line)
        waiting = request.get('op') == 'events' and request.get('wait_ms', 0) > 0
        idle = waiting and request['wait_ms'] > 120000 and (root / 'idle').exists()
        seen = root / 'idle-read'
        if waiting and seen.exists() and not idle:
            prior = json.loads(seen.read_bytes())
            if request['since'] == prior['since']:
                (root / 'reopened').touch()
            elif request['since'] > prior['since']:
                (root / 'stopping').touch()
                sys.stdin.buffer.read()
                break
        # 先从真实中心取到旧回答，再让测试发布最后一笔。
        if idle:
            request['wait_ms'] = 0
            child.stdin.write(json.dumps(request).encode() + b'\n')
        else:
            child.stdin.write(line)
        child.stdin.flush()
        reply = child.stdout.readline()
        if not reply:
            break
        if request.get('on_disk'):
            for phase in ['startup', 'idle']:
                gate = root / phase
                if gate.exists() and (phase == 'startup' or idle):
                    temp = root / (phase + '-tmp')
                    temp.write_bytes(line)
                    temp.rename(root / (phase + '-read'))
                    while gate.exists():
                        time.sleep(.01)
                    if phase == 'idle':
                        sys.stdout.buffer.write(reply)
                        sys.stdout.buffer.flush()
                        sys.exit(0)
                    break
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
"#,
    );
    fs::write(cluster.root.join("startup"), "").unwrap();
    let mut daemon = spawn_daemon(
        a,
        &[
            ("AIGIT_EXE", relay.to_str().unwrap()),
            ("REAL_CENTER", a.inner.aigit.to_str().unwrap()),
        ],
    );
    for phase in ["startup", "idle"] {
        let path = cluster.root.join(format!("{phase}-read"));
        daemon.wait_for_result("polling stream holds an old result", || path.exists());
        if phase == "idle" {
            let request: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(request["op"], "events");
            assert_eq!(request["on_disk"], true);
            assert_eq!(request["limit"], 1);
            assert!(request["wait_ms"].as_u64().unwrap() > WAIT_LIMIT.as_millis() as u64);
        }
        a.write(&work, "message", phase);
        let published = a.publish(&work);
        let id = published["status"]["change"]["id"].as_str().unwrap();
        let commit = published["status"]["version"]["commit"].as_str().unwrap();
        let version = format!("refs/aigit/v/{id}/{commit}");
        fs::remove_file(cluster.root.join(phase)).unwrap();
        daemon.wait_for_result("exact version arrives without on-event", || {
            cluster.remote_refs().get(&version).map(String::as_str) == Some(commit)
        });
        if phase == "startup" {
            let state = a.data_dir().join("multi/state.json");
            let mode = || {
                let bytes = fs::read(&state).unwrap();
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["notification"].clone()
            };
            daemon.wait_for_result("subscription established", || mode() == "listening");
            fs::write(cluster.root.join("idle"), "").unwrap();
            a.config("aigit-multi.notify", "false");
            daemon.wait_for_result("configuration switched to polling", || mode() == "poll");
        }
    }
    assert!(cluster.root.join("reopened").exists());
    daemon.wait_for_result("next wait is in flight", || {
        cluster.root.join("stopping").exists()
    });
    a.stop_sync();
    assert!(
        daemon
            .wait_output("daemon stops", WAIT_LIMIT)
            .status
            .success()
    );
}
