//! 只在临时仓库之间搬字节。自定义 SSH 命令把两端各延迟 100ms，可停服、漏包。
use crate::common::{Cluster, Machine, collect_git_trace, residual_cluster_processes, wait_for_ok};
use aigit_plugin_kit::platform;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const RELAY: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, shlex, subprocess, sys, threading, time
root = pathlib.Path(__file__).parent
args = shlex.split(sys.argv[-1])
if args[0] != 'aigit-multi':
    if args[0] == 'git-upload-pack' and (root / 'offline').exists():
        sys.exit(1)
    assert args[0] in ['git-upload-pack', 'git-receive-pack']
    os.execvp(args[0], args)
if (root / 'offline').exists() and not (root / 'restart').exists():
    sys.exit(1)
server = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
(root / 'pid').write_text(str(server.pid))
out = sys.stdout.buffer
hello = server.stdout.readline()
time.sleep(.1)
out.write(hello)
out.flush()
request = sys.stdin.buffer.readline()
time.sleep(.1)
server.stdin.write(request)
server.stdin.flush()
with (root / 'requests').open('ab') as log:
    log.write(request)
def forward():
    for line in sys.stdin.buffer:
        server.stdin.write(line)
        server.stdin.flush()
    server.stdin.close()
threading.Thread(target=forward, daemon=True).start()
while True:
    line = server.stdout.readline()
    if not line:
        sys.exit(server.wait())
    header = json.loads(line)
    data = server.stdout.read(header['pack_bytes'])
    if 'refs/heads/main' in header['changes'] and (root / 'hold').exists():
        (root / 'held').touch()
        while (root / 'hold').exists():
            time.sleep(.01)
    if data and (root / 'omit').exists():
        data = b''
        header['pack_bytes'] = 0
        line = (json.dumps(header) + '\n').encode()
    if 'refs/heads/main' in header['changes'] and (root / 'wrong-machine').exists():
        have = json.loads(request)['have']
        sheet = next(oid for name, oid in have.items() if name.startswith('refs/aigit/machines/'))
        header['changes']['refs/aigit/machines/wrong'] = {'old': None, 'new': sheet}
        line = (json.dumps(header) + '\n').encode()
    time.sleep(.1)
    out.write(line)
    out.flush()
    while data and (root / 'stall').exists():
        time.sleep(.01)
    out.write(data)
    out.flush()
    if (root / 'record').exists() and 'refs/heads/main' in header['changes']:
        (root / header['changes']['refs/heads/main']['new']).touch()
"#;

fn connected(tag: &str) -> Cluster {
    let mut c = Cluster::new(tag, &["alpha", "beta"]);
    for m in &c.machines {
        m.install_origin();
    }
    let b = &mut c.machines[1];
    let relay = c.root.join("ssh");
    let trace = c.root.join("trace");
    fs::create_dir(&trace).unwrap();
    b.inner.write_exec(&relay, RELAY);
    b.inner
        .set_env("GIT_SSH_COMMAND", format!("'{}'", relay.display()));
    b.inner.set_env("GIT_SSH_VARIANT", "ssh");
    b.inner.set_env("GIT_TRACE2_EVENT", trace.to_str().unwrap());
    b.set_remote_url(&format!("user@local:{}", c.remote.display()));
    b.config("aigit-multi.notify", "true");
    b.config(
        "aigit-multi.pollInterval",
        if tag == "restart" { "1" } else { "180" },
    );
    b.start_sync();
    wait_mode(b, "listening");
    c
}

fn wait_mode(b: &Machine, mode: &str) {
    wait_for_ok(mode, || {
        let s = b.status_json();
        if s["subscriptions"]["origin"]["mode"] == mode && s["current_round"].is_null() {
            Ok(())
        } else {
            Err(s.to_string())
        }
    });
}

fn server_pid(root: &Path) -> u32 {
    fs::read_to_string(root.join("pid"))
        .unwrap()
        .parse()
        .unwrap()
}

fn stop(c: Cluster) {
    let pid = server_pid(&c.root);
    c.machines[1].stop_sync();
    wait_for_ok("subscription processes stop before fixture cleanup", || {
        let left = residual_cluster_processes(&c.all_roots(), &c.all_multi_locks());
        if !platform::is_process_alive(pid) && left.is_empty() {
            Ok(())
        } else {
            Err(format!("{pid}: {left:?}"))
        }
    });
    c.stop_and_assert_clean();
}

fn push_main(c: &Cluster) -> String {
    let a = &c.machines[0];
    let main = a.manual_commit_on_main("change", "one\n", "change");
    a.inner.git(a.repo(), &["push", "origin", "main"]);
    main
}

fn wait_main(b: &Machine, target: &str) {
    wait_for_ok("new trunk applied", || {
        let current = b.main_commit();
        if current == target {
            Ok(())
        } else {
            Err(current)
        }
    });
}

#[test]
fn push_to_applied_with_200ms_round_trip_needs_no_remote_reads() {
    let c = connected("latency");
    let (a, b) = (&c.machines[0], &c.machines[1]);
    let target = push_main(&c);
    let start = Instant::now();
    wait_main(b, &target);
    let elapsed = start.elapsed();
    eprintln!("push to applied, RTT 200ms: {elapsed:?}");
    assert!(elapsed <= Duration::from_secs(2));
    a.run_once_ok();
    let work = a.connect("work");
    a.write(&work, "draft", "draft");
    let id = a.publish_id(&work);
    a.run_once_ok();
    let start = Instant::now();
    wait_for_ok("draft applied", || {
        if b.open_changes().iter().any(|v| v["id"] == id) {
            Ok(())
        } else {
            Err(id.clone())
        }
    });
    eprintln!("draft after sender round: {:?}", start.elapsed());
    wait_mode(b, "listening");
    let trace = collect_git_trace(&c.root.join("trace"));
    assert!(
        trace
            .iter()
            .any(|s| matches!(s.as_str(), "index-pack" | "unpack-objects")),
        "{trace:?}"
    );
    assert!(
        !trace
            .iter()
            .any(|s| matches!(s.as_str(), "ls-remote" | "fetch")),
        "{trace:?}"
    );
    stop(c);
}

#[test]
fn queued_updates_each_reach_the_trunk_after_the_round_lock_is_released() {
    let c = connected("queued");
    let (a, b) = (&c.machines[0], &c.machines[1]);
    let repo = aigit_multi::Repo::discover(b.repo()).unwrap();
    fs::write(c.root.join("record"), "").unwrap();
    let lock = aigit_multi::acquire_round_lock(&repo).unwrap();
    let base = b.main_commit();
    let tracking = "refs/remotes/origin/main";
    let mut sent = Vec::new();
    for text in ["first", "second"] {
        let oid = a.manual_commit_on_main("batch", text, text);
        a.inner.git(a.repo(), &["push", "origin", "main"]);
        crate::common::wait_for("distinct batch on the wire", || c.root.join(&oid).exists());
        sent.push(oid);
    }
    assert_eq!(b.local_refs(tracking)[tracking], base);
    assert_eq!(b.main_commit(), base);
    drop(lock);
    wait_main(b, &sent[1]);
    assert_eq!(b.local_refs(tracking)[tracking], sent[1]);
    let applied: Vec<_> = b
        .events("main_advanced")
        .into_iter()
        .filter_map(|e| e["data"]["to"].as_str().map(str::to_owned))
        .filter(|oid| sent.contains(oid))
        .collect();
    assert_eq!(applied, sent);
    for (oid, text) in sent.iter().zip(["first", "second"]) {
        assert_eq!(
            b.inner.git(b.repo(), &["show", &format!("{oid}:batch")]),
            text
        );
    }
    stop(c);
}

#[test]
fn manual_sync_past_a_held_batch_keeps_the_newer_tracking_ref() {
    let c = connected("manual");
    let (a, b) = (&c.machines[0], &c.machines[1]);
    let hold = c.root.join("hold");
    fs::write(&hold, "").unwrap();
    let older = push_main(&c);
    crate::common::wait_for("first update held", || c.root.join("held").exists());
    let latest = a.manual_commit_on_main("change", "two", "second");
    a.inner.git(a.repo(), &["push", "origin", "main"]);
    b.run_once_ok();
    assert_eq!(b.main_commit(), latest);
    fs::remove_file(hold).unwrap();
    wait_mode(b, "unavailable");
    assert_eq!(
        b.status_json()["subscriptions"]["origin"]["invalid_batch"],
        true
    );
    let tracking = "refs/remotes/origin/main";
    assert_eq!(b.local_refs(tracking)[tracking], latest);
    assert_eq!(b.main_commit(), latest);
    let events = b.events("main_advanced");
    assert!(!events.iter().any(|e| e["data"]["to"] == older));
    assert_eq!(
        events.iter().filter(|e| e["data"]["to"] == latest).count(),
        1
    );
    stop(c);
}

#[test]
fn delayed_echo_of_two_local_pushes_keeps_the_subscription() {
    let c = connected("echo");
    let b = &c.machines[1];
    let hold = c.root.join("hold");
    fs::write(&hold, "").unwrap();
    b.manual_commit_on_main("first", "one", "first");
    crate::common::wait_for("first push on the wire", || c.root.join("held").exists());
    let second = b.manual_commit_on_main("second", "two", "second");
    crate::common::wait_for("second push completed", || {
        c.remote_refs()["refs/heads/main"] == second
    });
    fs::remove_file(hold).unwrap();
    let a = &c.machines[0];
    a.run_once_ok();
    let target = push_main(&c);
    wait_for_ok("next server change after delayed echoes", || {
        let status = b.status_json();
        assert_eq!(status["notification"], "listening", "{status}");
        if b.main_commit() == target {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    let trace = collect_git_trace(&c.root.join("trace"));
    assert!(
        !trace
            .iter()
            .any(|cmd| matches!(cmd.as_str(), "ls-remote" | "fetch")),
        "{trace:?}"
    );
    stop(c);
}

#[test]
fn missing_objects_discard_the_batch_and_pull() {
    let c = connected("omit");
    fs::write(c.root.join("omit"), "").unwrap();
    let target = push_main(&c);
    let b = &c.machines[1];
    wait_main(b, &target);
    wait_mode(b, "unavailable");
    assert_eq!(
        b.status_json()["subscriptions"]["origin"]["invalid_batch"],
        true
    );
    assert!(b.status_json()["subscriptions"]["origin"]["error"].is_string());
    let trace = collect_git_trace(&c.root.join("trace"));
    for cmd in ["ls-remote", "fetch"] {
        assert!(trace.iter().any(|s| s == cmd), "{trace:?}");
    }
    stop(c);
}

#[test]
fn an_existing_sheet_under_another_machine_discards_the_whole_batch() {
    let c = connected("wrong-machine-ref");
    fs::write(c.root.join("wrong-machine"), "").unwrap();
    let target = push_main(&c);
    let b = &c.machines[1];
    wait_main(b, &target);
    assert!(
        b.local_refs("refs/aigit/remote/origin/seen/machines/wrong")
            .is_empty()
    );
    assert!(
        b.local_refs("refs/aigit/remote/origin/machines/wrong")
            .is_empty()
    );
    wait_mode(b, "unavailable");
    assert_eq!(
        b.status_json()["subscriptions"]["origin"]["invalid_batch"],
        true
    );
    assert!(b.status_json()["subscriptions"]["origin"]["error"].is_string());
    // 包体已经过 Git 核验。普通查询重新确认主干引用后，只需采用在库的对象。
    let trace = collect_git_trace(&c.root.join("trace"));
    assert!(trace.iter().any(|cmd| cmd == "ls-remote"), "{trace:?}");
    assert!(!trace.iter().any(|cmd| cmd == "fetch"), "{trace:?}");
    stop(c);
}

#[test]
fn a_long_transfer_is_reported_while_it_is_still_arriving() {
    let c = connected("stall");
    let b = &c.machines[1];
    let since = || b.status_json()["subscriptions"]["origin"]["receiving_since"].clone();
    fs::write(c.root.join("stall"), "").unwrap();
    let target = push_main(&c);
    wait_for_ok("the pending transfer shows up", || {
        if since().is_i64() {
            Ok(())
        } else {
            Err(b.status_json().to_string())
        }
    });
    assert_ne!(b.main_commit(), target);
    fs::remove_file(c.root.join("stall")).unwrap();
    wait_main(b, &target);
    wait_mode(b, "listening");
    assert!(since().is_null());
    stop(c);
}

#[test]
fn server_restart_catches_up_from_commits_even_when_git_is_offline() {
    let c = connected("restart");
    let b = &c.machines[1];
    let first = server_pid(&c.root);
    fs::write(c.root.join("offline"), "").unwrap();
    assert!(platform::kill_pid(first));
    wait_mode(b, "unavailable");
    let target = push_main(&c);
    assert_ne!(b.main_commit(), target);
    fs::write(c.root.join("restart"), "").unwrap();
    wait_main(b, &target);
    wait_mode(b, "listening");
    assert_ne!(server_pid(&c.root), first);
    assert!(!platform::is_process_alive(first));
    let requests = fs::read_to_string(c.root.join("requests")).unwrap();
    let request: serde_json::Value =
        serde_json::from_str(requests.lines().last().unwrap()).unwrap();
    assert!(request["have"]["refs/heads/main"].is_string());
    assert_eq!(
        b.events("main_advanced")
            .iter()
            .filter(|e| e["data"]["to"] == target)
            .count(),
        1
    );
    stop(c);
}

#[test]
fn a_git_only_transport_polls_without_a_subscription() {
    let mut c = Cluster::new("git-only", &["alpha", "beta"]);
    let b = &mut c.machines[1];
    b.install_origin();
    // 临时 Git 传输只提供 upload-pack / receive-pack，整个测试只访问本地裸仓库。
    b.inner.write_exec(
        b.inner.bin_dir.join("git-remote-plain"),
        r#"#!/bin/sh
exec git remote-ext "$1" "%S $LOCAL_BARE"
"#,
    );
    let bare = c
        .remote
        .to_str()
        .unwrap()
        .replace('%', "%%")
        .replace(' ', "% ");
    b.inner.set_env("LOCAL_BARE", bare);
    b.set_remote_url("plain://local");
    b.config("aigit-multi.notify", "true");
    b.start_sync();
    wait_mode(b, "poll");
    let status = b.status_json();
    assert_eq!(status["last_round"]["ok"], true, "{status}");
    let target = push_main(&c);
    let b = &c.machines[1];
    wait_main(b, &target);
    assert_eq!(b.status_json()["notification"], "poll");
    c.stop_and_assert_clean();
}

#[test]
fn incompatible_subscription_is_explicit_and_polling_still_works() {
    let c = Cluster::new("old-server", &["alpha", "beta"]);
    let b = &c.machines[1];
    b.install_origin();
    b.config(
        "aigit-multi.waitCommand",
        r#"echo '{"protocol":1,"event":"ready"}'"#,
    );
    b.start_sync();
    wait_mode(b, "unavailable");
    assert_eq!(
        b.status_json()["subscriptions"]["origin"]["incompatible_protocol"],
        1
    );
    let target = push_main(&c);
    wait_main(b, &target);
    b.config("aigit-multi.notify", "false");
    wait_for_ok("explicit switch disables the custom command", || {
        let status = b.status_json();
        if status["notification"] == "poll" {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    c.stop_and_assert_clean();
}

#[test]
fn push_timeout_ends_only_the_borrowing_ssh_process() {
    let c = Cluster::new("ssh-borrow", &["client"]);
    let m = &c.machines[0];
    m.install_origin();
    m.inner.write_exec(
        m.inner.bin_dir.join("ssh"),
        r#"#!/bin/sh
set -eu
socket=
for arg do
    if test "${last-}" = -S; then socket="$arg"; fi
    last="$arg"
done
case "$last" in
    'aigit-multi wait '*)
        echo "$$ $socket" >> "$HOME/listeners"
        exec sh -c "exec $last" ;;
    'git-receive-pack '*)
        echo "$$ $socket" >> "$HOME/pushes"
        if test -f "$HOME/hang"; then exec sleep 60; fi ;;
esac
exec sh -c "exec $last"
"#,
    );
    m.set_remote_url(&format!("ssh://local{}", c.remote.display()));
    m.config("aigit-multi.notify", "true");
    m.config("aigit-multi.remoteTimeout", "1");
    m.start_sync();
    wait_mode(m, "listening");
    let listener = fs::read_to_string(m.inner.root.join("listeners")).unwrap();
    let (pid, socket) = listener.trim().split_once(' ').unwrap();
    let pid = pid.parse().unwrap();
    assert!(!socket.is_empty());
    let hang = m.inner.root.join("hang");
    fs::write(&hang, "").unwrap();
    let target = m.manual_commit_on_main("change", "hello", "trigger push");
    wait_for_ok("push timed out", || {
        let status = m.status_json();
        if status["last_round"]["error_code"] == "timeout" {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    let pushes = fs::read_to_string(m.inner.root.join("pushes")).unwrap();
    let (borrower, borrowed) = pushes.lines().next().unwrap().split_once(' ').unwrap();
    assert_eq!(borrowed, socket);
    assert!(!platform::is_process_alive(borrower.parse().unwrap()));
    assert!(platform::is_process_alive(pid));
    fs::remove_file(hang).unwrap();
    wait_for_ok("retry pushes on the same connection", || {
        let refs = c.remote_refs();
        if refs["refs/heads/main"] == target {
            Ok(())
        } else {
            Err(format!("{refs:?}"))
        }
    });
    assert_eq!(
        fs::read_to_string(m.inner.root.join("listeners")).unwrap(),
        listener
    );
    m.stop_sync();
    wait_for_ok("master stopped", || {
        if platform::is_process_alive(pid) {
            Err(pid)
        } else {
            Ok(())
        }
    });
    c.stop_and_assert_clean();
}
