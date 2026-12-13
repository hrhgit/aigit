//! External host protocol IO lifecycle tests: real `aigit` and `aigit-agent`
//! processes over real OS pipes in isolated temporary repositories.
mod common;
#[allow(dead_code)]
#[path = "host_extensions/fixture.rs"]
mod fixture;

use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::{isolate_test_env, wait_until};
use common::{Scene, tell, undelivered, wait_for};
use fixture::adapter;
use serde_json::{Value, json};
use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Single `IO_TIMEOUT` (5 s) plus generous scheduling headroom, still strictly
/// below double timeout (10 s).
const SINGLE_TIMEOUT_BOUND: Duration = Duration::from_secs(8);
const PROMPT_BOUND: Duration = Duration::from_secs(3);

struct Host<'a> {
    scene: &'a Scene,
    dir: &'a str,
    id: &'a str,
    program: PathBuf,
}

impl<'a> Host<'a> {
    fn new(scene: &'a Scene, dir: &'a str, id: &'a str) -> Self {
        let program = adapter(&scene.root, id);
        Self::with_program(scene, dir, id, program)
    }

    fn with_program(scene: &'a Scene, dir: &'a str, id: &'a str, program: PathBuf) -> Self {
        scene.config(
            &format!("aigit-agent.host.{id}.path"),
            program.to_str().unwrap(),
        );
        Self {
            scene,
            dir,
            id,
            program,
        }
    }

    fn request(&self, moment: &str) -> Value {
        let mut input = json!({
            "version": 1,
            "event": {"host": self.id, "moment": moment, "session": "shared"},
            "wake": {"can_wake": true, "checks_idle": true},
            "replies": {"context": true, "continue": true}
        });
        if moment == "turn_end" {
            input["event"]["turn_end"] =
                json!({"outcome": "normal", "background": false, "can_continue": true});
        }
        if moment == "session_start" {
            input["wake_witness"] =
                json!({"kind": "address", "address": format!("endpoint/{}", self.id)});
        }
        input
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        self.scene.env(&mut cmd);
        cmd.current_dir(self.scene.dir(self.dir))
            .args(["host", "hook", self.id])
            .arg(&self.program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn start(&self, frame: &Value) -> Child {
        let mut child = self.command().spawn().unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "{frame}").unwrap();
        child
    }

    fn quiet(&self, moment: &str) {
        let mut child = self.start(&self.request(moment));
        let reply = read_json(&mut child);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["ack"], false, "{reply}");
        assert!(wait_bounded(&mut child, PROMPT_BOUND).success());
    }

    fn send(&self, key: &str, text: &str) {
        tell(
            self.scene,
            self.dir,
            &["--key", key, "--text", text, "--todo"],
        );
    }

    fn pending(&self, key: &str) -> Option<Value> {
        undelivered(self.scene, self.dir)
            .into_iter()
            .find(|v| v["key"] == key)
    }

    fn deliver_and_confirm(&self, moment: &str, key: &str, expected: &str) {
        let mut child = self.start(&self.request(moment));
        let msg = read_json(&mut child);
        assert_eq!(msg["ok"], true, "{msg}");
        assert_eq!(msg["ack"], true, "{msg}");
        let body = msg["reply"]["reason"]
            .as_str()
            .or_else(|| msg["reply"]["text"].as_str())
            .unwrap_or("");
        assert!(body.contains(expected), "{msg}");
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            json!({"version": 1, "written": true})
        )
        .unwrap();
        let done = read_json(&mut child);
        assert_eq!(done["confirmed"], true, "{done}");
        assert!(wait_bounded(&mut child, PROMPT_BOUND).success());
        assert!(self.pending(key).is_none());
    }
}

fn read_line(reader: &mut impl Read) -> String {
    let mut buf = String::new();
    BufReader::new(reader).read_line(&mut buf).unwrap();
    buf
}

fn read_json(child: &mut Child) -> Value {
    let line = read_line(child.stdout.as_mut().unwrap());
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line ({e}): {line:?}"))
}

fn send_raw(child: &mut Child, bytes: &[u8]) {
    child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
}

fn wait_bounded(child: &mut Child, limit: Duration) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "process {} did not exit within {:.2}s",
                child.id(),
                limit.as_secs_f64()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Measure OS anonymous pipe capacity once per test binary without platform FFI.
fn pipe_capacity() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        let (rx, mut tx) = std::io::pipe().unwrap();
        let written = std::sync::Arc::new(AtomicUsize::new(0));
        let count = written.clone();
        let filler = std::thread::spawn(move || {
            let chunk = [b' '; 1024];
            while tx.write_all(&chunk).is_ok() {
                count.fetch_add(chunk.len(), Ordering::Relaxed);
            }
        });
        let mut last = 0;
        let mut stable = Instant::now();
        while stable.elapsed() < Duration::from_millis(60) {
            let cur = written.load(Ordering::Relaxed);
            if cur != last {
                last = cur;
                stable = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(rx);
        filler.join().unwrap();
        assert!(last >= 4096, "unexpectedly small pipe capacity {last}");
        last
    })
}

/// Spawn `host hook` with a stdout pipe pre-filled to leave `free` bytes empty.
fn spawn_with_stdout_free(
    host: &Host<'_>,
    frame: &Value,
    free: usize,
) -> (Child, std::io::PipeReader, usize) {
    let cap = pipe_capacity();
    let prefill = cap.saturating_sub(free);
    let (rx, mut tx) = std::io::pipe().unwrap();
    if prefill > 0 {
        tx.write_all(&vec![b'P'; prefill]).unwrap();
    }
    let mut cmd = host.command();
    cmd.stdout(Stdio::from(tx));
    let mut child = cmd.spawn().unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "{frame}").unwrap();
    (child, rx, prefill)
}

fn large_todo_text() -> String {
    // 8900 chars (< 9000 Message limit) * 4 UTF-8 bytes = ~35.6 KiB JSON line.
    format!("big-todo {}", "🚀".repeat(8880))
}

fn verify_peer_dir_usable(peer: &Host<'_>, label: &str) {
    let file = peer
        .scene
        .write(peer.dir, "peer.txt", &format!("{label}\n"));
    let mut after = peer.request("after_tool");
    after["event"]["tool"] = json!({
        "name": "edit", "id": "p1", "writes": [file], "ok": true, "background": false
    });
    let mut child = peer.start(&after);
    let resp = read_json(&mut child);
    assert_eq!(resp["ok"], true, "{resp}");
    assert!(wait_bounded(&mut child, PROMPT_BOUND).success());
    peer.send("peer-work", label);
    peer.deliver_and_confirm("turn_end", "peer-work", label);
}

#[test]
fn control_exchange_exits_promptly_even_when_stdin_stays_open() {
    let scene = Scene::new("wire-io-control", &["a"]);
    let host = Host::new(&scene, "a", "alpha");

    // Control 1 (ack=false): keep stdin open past child exit.
    let mut start_child = host.start(&host.request("session_start"));
    let _keep_stdin = start_child.stdin.take().unwrap();
    let r1 = read_json(&mut start_child);
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["ack"], false, "{r1}");
    assert!(wait_bounded(&mut start_child, PROMPT_BOUND).success());
    drop(_keep_stdin);

    // Control 2 (ack=true): send ack with newline, keep stdin open past exit.
    host.send("work", "control todo");
    let mut end_child = host.start(&host.request("turn_end"));
    let msg = read_json(&mut end_child);
    assert_eq!(msg["ok"], true, "{msg}");
    assert_eq!(msg["ack"], true, "{msg}");
    let mut stdin = end_child.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"version": 1, "written": true})).unwrap();
    let done = read_json(&mut end_child);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["confirmed"], true, "{done}");
    assert!(wait_bounded(&mut end_child, PROMPT_BOUND).success());
    drop(stdin);
    assert!(host.pending("work").is_none());
}

#[test]
fn unread_large_reply_exits_within_single_timeout_keeps_todo_and_other_dir_works() {
    let scene = Scene::new("wire-io-unread-large", &["a", "b"]);
    let a = Host::new(&scene, "a", "alpha");
    let b = Host::new(&scene, "b", "beta");
    a.quiet("session_start");
    b.quiet("session_start");
    a.send("work", &large_todo_text());

    let started = Instant::now();
    let (mut child, _rx, _prefill) = spawn_with_stdout_free(&a, &a.request("turn_end"), 4096);
    wait_for("in-flight pending on a", || {
        a.pending("work").is_some_and(|n| n["sent"] == true)
    });
    // While dir a is blocked writing its reply, dir b stays completely usable.
    verify_peer_dir_usable(&b, "peer-while-a-blocked");

    let status = wait_bounded(&mut child, SINGLE_TIMEOUT_BOUND);
    assert!(!status.success(), "unread blocked write must exit non-zero");
    assert!(
        started.elapsed() < SINGLE_TIMEOUT_BOUND,
        "must not double-timeout: {:?}",
        started.elapsed()
    );
    let kept = a
        .pending("work")
        .expect("todo must remain after write timeout");
    assert_eq!(kept["sent"], false, "{kept}");
    a.deliver_and_confirm("turn_end", "work", "big-todo");
}

#[test]
fn half_drained_reply_resumed_after_timeout_cannot_emit_ghost_ok_frame() {
    let scene = Scene::new("wire-io-half-resume", &["a"]);
    let a = Host::new(&scene, "a", "alpha");
    a.quiet("session_start");
    a.send("work", &large_todo_text());

    let (mut child, mut rx, prefill) = spawn_with_stdout_free(&a, &a.request("turn_end"), 4096);
    wait_for("in-flight pending on a", || {
        a.pending("work").is_some_and(|n| n["sent"] == true)
    });
    // Read 8 KiB while reply (~35.6 KiB) still cannot fit -> write remains blocked mid-frame.
    let mut partial = vec![0u8; 8192.min(prefill + 2048)];
    rx.read_exact(&mut partial).unwrap();

    // Wait just past one IO_TIMEOUT (5 s), then resume draining stdout.
    std::thread::sleep(Duration::from_millis(5500));
    let mut tail = Vec::new();
    let drainer = std::thread::spawn(move || {
        let mut buf = Vec::new();
        rx.read_to_end(&mut buf).unwrap();
        buf
    });
    let status = wait_bounded(&mut child, Duration::from_secs(2));
    assert!(!status.success(), "timed-out half-read must exit non-zero");
    tail.extend_from_slice(&partial);
    tail.extend_from_slice(&drainer.join().unwrap());

    let reply_bytes = &tail[prefill..];
    assert!(
        !reply_bytes.contains(&b'\n'),
        "timed-out writer must not complete a ghost ok:true line after receipt release (len={})",
        reply_bytes.len()
    );
    let kept = a.pending("work").expect("todo must be preserved");
    assert_eq!(kept["sent"], false, "{kept}");
    a.deliver_and_confirm("turn_end", "work", "big-todo");
}

#[test]
fn small_half_frame_read_and_half_frame_stdin_exit_bounded_and_keep_todo() {
    let scene = Scene::new("wire-io-half-frames", &["a", "b"]);
    let a = Host::new(&scene, "a", "alpha");
    let b = Host::new(&scene, "b", "beta");
    a.quiet("session_start");
    b.quiet("session_start");
    a.send("work", "keep me safe");

    // 1) Half-frame stdout read on small reply (40 bytes read, never sends ack).
    let mut c1 = a.start(&a.request("turn_end"));
    let mut half = [0u8; 40];
    c1.stdout.as_mut().unwrap().read_exact(&mut half).unwrap();
    verify_peer_dir_usable(&b, "peer-during-half-read");
    assert!(!wait_bounded(&mut c1, SINGLE_TIMEOUT_BOUND).success());
    assert_eq!(a.pending("work").unwrap()["sent"], false);

    // 2) Ack without trailing newline + EOF must NEVER confirm.
    let mut c2 = a.start(&a.request("turn_end"));
    let msg = read_json(&mut c2);
    assert_eq!(msg["ack"], true, "{msg}");
    let mut s2 = c2.stdin.take().unwrap();
    s2.write_all(br#"{"version":1,"written":true}"#).unwrap();
    drop(s2);
    assert_eq!(read_json(&mut c2)["ok"], false);
    assert!(!wait_bounded(&mut c2, PROMPT_BOUND).success());
    assert_eq!(a.pending("work").unwrap()["sent"], false);

    // 3) Half-frame Ack kept open without newline -> bounded timeout, todo kept.
    let mut c3 = a.start(&a.request("turn_end"));
    let _ = read_json(&mut c3);
    send_raw(&mut c3, br#"{"version":1,"writ"#);
    assert!(!wait_bounded(&mut c3, SINGLE_TIMEOUT_BOUND).success());
    assert_eq!(read_json(&mut c3)["ok"], false);
    assert_eq!(a.pending("work").unwrap()["sent"], false);

    // 4) Half-frame Event kept open without newline -> bounded timeout, ok:false.
    let mut c4 = a.command().spawn().unwrap();
    send_raw(&mut c4, br#"{"version":1,"event":"#);
    assert!(!wait_bounded(&mut c4, SINGLE_TIMEOUT_BOUND).success());
    assert_eq!(read_json(&mut c4)["ok"], false);

    a.deliver_and_confirm("turn_end", "work", "keep me safe");
}

#[test]
fn never_ack_and_late_stdin_close_release_pending_and_keep_other_dir_usable() {
    let scene = Scene::new("wire-io-ack-lifecycle", &["a", "b"]);
    let a = Host::new(&scene, "a", "alpha");
    let b = Host::new(&scene, "b", "beta");
    a.quiet("session_start");
    b.quiet("session_start");
    a.send("work", "stay pending");

    // 1) Never send ack; keep stdin open past timeout and close late.
    let mut c1 = a.start(&a.request("turn_end"));
    assert_eq!(read_json(&mut c1)["ack"], true);
    assert_eq!(a.pending("work").unwrap()["sent"], true);
    a.send("extra", "second todo");
    assert!(a.pending("extra").is_some());
    verify_peer_dir_usable(&b, "peer-during-never-ack");

    let mut late_stdin = c1.stdin.take().unwrap();
    assert!(!wait_bounded(&mut c1, SINGLE_TIMEOUT_BOUND).success());
    assert_eq!(read_json(&mut c1)["ok"], false);
    let _ = late_stdin.flush();
    drop(late_stdin);
    assert_eq!(a.pending("work").unwrap()["sent"], false);

    // 2) Close stdin late BEFORE timeout (0.6 s) -> exits promptly after EOF.
    let mut c2 = a.start(&a.request("turn_end"));
    assert_eq!(read_json(&mut c2)["ack"], true);
    let s2 = c2.stdin.take().unwrap();
    let closer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        drop(s2);
    });
    let t2 = Instant::now();
    assert!(!wait_bounded(&mut c2, PROMPT_BOUND).success());
    closer.join().unwrap();
    assert!(t2.elapsed() < PROMPT_BOUND);
    assert_eq!(read_json(&mut c2)["ok"], false);
    assert_eq!(a.pending("work").unwrap()["sent"], false);

    a.deliver_and_confirm("turn_end", "work", "stay pending");
    assert!(a.pending("extra").is_none());
}

#[test]
fn confirmed_write_blocks_preserve_settlement_and_broken_stdout_recovers() {
    let scene = Scene::new("wire-io-confirm-write", &["a"]);
    let a = Host::new(&scene, "a", "alpha");
    a.quiet("session_start");

    // Measure exact reply line length so reply 1 fits with 8 bytes free, blocking reply 2 (~45 B).
    a.send("work", "exact-fit-todo");
    let mut probe = a.start(&a.request("turn_end"));
    let free = read_line(probe.stdout.as_mut().unwrap()).len() + 8;
    drop(probe.stdin.take());
    assert!(!wait_bounded(&mut probe, PROMPT_BOUND).success());

    // 1) written:false releases pending immediately (before reply 2 times out) and exits in 1x timeout.
    let t1 = Instant::now();
    let (mut c1, _rx1, _) = spawn_with_stdout_free(&a, &a.request("turn_end"), free);
    wait_for("pending armed on c1", || {
        a.pending("work").is_some_and(|n| n["sent"] == true)
    });
    let ack_at = Instant::now();
    send_raw(&mut c1, b"{\"version\":1,\"written\":false}\n");
    wait_until("pending released on written:false", PROMPT_BOUND, || {
        a.pending("work").is_some_and(|n| n["sent"] == false)
    });
    assert!(ack_at.elapsed() < PROMPT_BOUND);
    assert!(c1.try_wait().unwrap().is_none());
    a.deliver_and_confirm("turn_end", "work", "exact-fit-todo");
    assert!(!wait_bounded(&mut c1, SINGLE_TIMEOUT_BOUND).success());
    assert!(t1.elapsed() < SINGLE_TIMEOUT_BOUND);

    // 2) written:true settles confirmation even if reply 2 blocks, and exits in 1x timeout.
    a.send("work2", "exact-fit-two!");
    let t2 = Instant::now();
    let (mut c2, _rx2, _) = spawn_with_stdout_free(&a, &a.request("turn_end"), free);
    wait_for("pending armed on c2", || {
        a.pending("work2").is_some_and(|n| n["sent"] == true)
    });
    send_raw(&mut c2, b"{\"version\":1,\"written\":true}\n");
    wait_until("confirmed on written:true", PROMPT_BOUND, || {
        a.pending("work2").is_none()
    });
    assert!(!wait_bounded(&mut c2, SINGLE_TIMEOUT_BOUND).success());
    assert!(t2.elapsed() < SINGLE_TIMEOUT_BOUND);

    // 3) Early broken stdout before reply 1 releases pending promptly without weakening retry.
    a.send("work3", "broken-stdout-todo");
    let mut c3 = a.command().spawn().unwrap();
    let mut s3 = c3.stdin.take().unwrap();
    drop(c3.stdout.take());
    writeln!(s3, "{}", a.request("turn_end")).unwrap();
    assert!(!wait_bounded(&mut c3, PROMPT_BOUND).success());
    drop(s3);
    assert_eq!(a.pending("work3").unwrap()["sent"], false);
    a.deliver_and_confirm("turn_end", "work3", "broken-stdout-todo");
}

fn compile_wake_fault_adapter(root: &Path, id: &str) -> PathBuf {
    let base = root.join(format!("wake_fault_bin{EXE_SUFFIX}"));
    if !base.exists() {
        let src = root.join("wake_fault_adapter.rs");
        fs::write(
            &src,
            r##"use std::{env, fs, io::{self, Read, Write}, path::PathBuf, process::{Command, Stdio}, time::Duration};
fn main() {
    let mut args = env::args_os();
    let prog = PathBuf::from(args.next().unwrap());
    if args.next().unwrap() == "hold" { std::thread::sleep(Duration::from_secs(30)); return; }
    let mode = fs::read_to_string(prog.with_extension("mode")).unwrap_or_default();
    let _ = io::stdin().read_to_end(&mut Vec::new());
    let out: &[u8] = match mode.trim() {
        "half" => br#"{"version":1,"id":"alpha","#,
        "hold-stdout" => {
            let c = Command::new(&prog).arg("hold").stdin(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            fs::write(prog.with_extension("pid"), c.id().to_string()).unwrap();
            br#"{"version":1,"id":"alpha","outcome":"delivered","message":"ok"}"#
        }
        _ => br#"{"version":1,"id":"beta","outcome":"delivered","message":"ok"}"#,
    };
    let _ = io::stdout().write_all(out).and_then(|()| io::stdout().flush());
}
"##,
        )
        .unwrap();
        let mut cmd = Command::new("rustc");
        isolate_test_env(&mut cmd);
        let ok = cmd
            .current_dir(root)
            .args(["--edition=2024"])
            .arg(&src)
            .arg("-o")
            .arg(&base)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let bin = root
        .join("host bin")
        .join(format!("aigit-agent-{id}{EXE_SUFFIX}"));
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy(&base, &bin).unwrap();
    bin
}

#[test]
fn reverse_wake_half_frame_and_held_stdout_bound_exit_kill_group_and_keep_todo() {
    let scene = Scene::new("wire-io-wake", &["a", "b"]);
    let pa = compile_wake_fault_adapter(&scene.root, "alpha");
    let pb = compile_wake_fault_adapter(&scene.root, "beta");
    let (a, b) = (
        Host::with_program(&scene, "a", "alpha", pa),
        Host::with_program(&scene, "b", "beta", pb),
    );
    for h in [&a, &b] {
        h.quiet("session_start");
        h.quiet("turn_end");
    }

    // 1) Wake returns half JSON frame and exits 0 -> Unconfirmed, todo kept.
    fs::write(a.program.with_extension("mode"), "half").unwrap();
    a.send("work", "wake-half-keep");
    assert_eq!(a.pending("work").unwrap()["wake_unconfirmed"], true);
    a.deliver_and_confirm("turn_end", "work", "wake-half-keep");

    // 2) Wake prints delivered JSON then leaves grandchild holding stdout -> timeout kills group,
    //    todo kept (not falsely delivered), and dir b wakes normally concurrently.
    a.quiet("turn_end");
    fs::write(a.program.with_extension("mode"), "hold-stdout").unwrap();
    fs::write(b.program.with_extension("mode"), "ok").unwrap();
    let started = Instant::now();
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| a.send("work", "wake-hold-keep"));
        wait_for("grandchild pid", || {
            a.program.with_extension("pid").is_file()
        });
        b.send("work", "peer-wake-ok");
        assert!(b.pending("work").is_none(), "dir b must wake cleanly");
        slow.join().unwrap();
    });
    assert!(started.elapsed() < SINGLE_TIMEOUT_BOUND);
    let pid: u32 = fs::read_to_string(a.program.with_extension("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until("wake grandchild killed", Duration::from_secs(2), || {
        !platform::is_process_alive(pid)
    });
    assert_eq!(a.pending("work").unwrap()["wake_unconfirmed"], true);
    a.deliver_and_confirm("turn_end", "work", "wake-hold-keep");
}
