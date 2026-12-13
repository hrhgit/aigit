//! External wake semantics verified with standalone temporary executables:
//! timeout, abnormal exit, malformed/truncated JSON, explicit/pre-spawn not-sent,
//! confirmed delivery, no blind relaunch, session isolation, and next-hook delivery.

mod common;
#[path = "host_extensions/fixture.rs"]
mod fixture;

use aigit_plugin_kit::platform;
use common::{Scene, tell, undelivered, wait_for};
use fixture::{adapter, recorded, script};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct ExtHost<'a> {
    scene: &'a Scene,
    dir: &'a str,
    id: &'a str,
    program: PathBuf,
}

impl<'a> ExtHost<'a> {
    fn new(scene: &'a Scene, dir: &'a str, id: &'a str) -> Self {
        let program = adapter(&scene.root, id);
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

    fn request(&self, moment: &str, session: &str) -> Value {
        let mut input = json!({
            "version": 1,
            "event": {"host": self.id, "moment": moment, "session": session},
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

    fn hook_cmd(&self) -> Command {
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
        let mut child = self.hook_cmd().spawn().unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "{frame}").unwrap();
        child
    }

    fn response(&self, frame: &Value, success: bool) -> Value {
        let output = self.start(frame).wait_with_output().unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["version"], 1, "{reply}");
        assert_eq!(reply["ok"], success, "{reply}");
        reply
    }

    fn idle(&self, session: &str) {
        let start = self.response(&self.request("session_start", session), true);
        assert_eq!(start["ack"], false, "{start}");
        let stop = self.response(&self.request("turn_end", session), true);
        assert_eq!(stop["ack"], false, "{stop}");
        assert!(!self.scene.agent_status(self.dir)["idle"].is_null());
    }

    fn script_raw(&self, n: usize, mode: &str, raw_out: &[u8]) {
        fs::write(self.program.with_extension(format!("{n}.out")), raw_out).unwrap();
        fs::write(self.program.with_extension(format!("{n}.mode")), mode).unwrap();
    }

    fn script_reply(&self, n: usize, mode: &str, outcome: &str, message: &str) {
        script(
            &self.program,
            n,
            mode,
            &json!({"version": 1, "id": self.id, "outcome": outcome, "message": message}),
        );
    }

    fn tell_todo(&self, key: &str, text: &str) {
        tell(
            self.scene,
            self.dir,
            &["--key", key, "--text", text, "--todo"],
        );
    }

    fn held(&self, key: &str) -> Option<Value> {
        undelivered(self.scene, self.dir)
            .into_iter()
            .find(|v| v["key"] == key)
    }

    fn raw_note(&self, key: &str) -> Option<Value> {
        self.scene.state(self.dir)["inbox"]["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|n| n["key"] == key)
            .cloned()
    }

    fn called(&self, n: usize) -> bool {
        self.program.with_extension(format!("{n}.in")).exists()
    }
}

fn receive(child: &mut Child) -> Value {
    let mut buf = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut buf)
        .unwrap();
    serde_json::from_str(&buf).unwrap_or_else(|e| panic!("{e}: {buf}"))
}

fn deliver_and_confirm(host: &ExtHost<'_>, moment: &str, session: &str, expected: &str) {
    let mut child = host.start(&host.request(moment, session));
    let msg = receive(&mut child);
    assert_eq!(msg["ok"], true, "{msg}");
    assert_eq!(msg["ack"], true, "{msg}");
    let body = msg["reply"]["text"]
        .as_str()
        .or_else(|| msg["reply"]["reason"].as_str())
        .unwrap_or("");
    assert!(body.contains(expected), "{msg}");
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version": 1, "written": true})
    )
    .unwrap();
    assert_eq!(receive(&mut child)["confirmed"], true);
    assert!(child.wait().unwrap().success());
}

fn assert_unconfirmed(host: &ExtHost<'_>, key: &str, expected_why: Option<&str>) {
    let note = host.held(key).expect("todo must remain undelivered");
    assert_eq!(note["wake_unconfirmed"], true, "{note}");
    let raw = host.raw_note(key).expect("raw note must exist");
    assert_eq!(raw["due_next_turn"], true, "{raw}");
    assert!(raw["waking_until"].is_null(), "{raw}");
    let status = host.scene.agent_status(host.dir);
    assert!(status["idle"].is_null(), "must flip Busy: {status}");
    assert_eq!(status["woken"]["ok"], false, "{status}");
    let why = status["woken"]["why"].as_str().unwrap_or("");
    assert!(
        !why.trim().is_empty(),
        "woken.why must not be empty: {status}"
    );
    if let Some(needle) = expected_why {
        assert!(why.contains(needle), "expected {needle:?} in {why:?}");
    }
}

#[test]
fn timeout_keeps_todo_kills_process_blocks_relaunch_and_delivers_on_next_hook() {
    let scene = Scene::new("ext-wake-timeout", &["a", "b"]);
    let alpha = ExtHost::new(&scene, "a", "alpha");
    let beta = ExtHost::new(&scene, "b", "beta");
    alpha.idle("s1");
    beta.idle("s1");
    alpha.script_raw(0, "stall", b"");
    beta.script_reply(0, "", "delivered", "should not run");

    std::thread::scope(|scope| {
        let waking = scope.spawn(|| alpha.tell_todo("work", "timeout-todo"));
        wait_for("alpha wake stalled", || {
            alpha.program.with_extension("0.pid").is_file()
        });
        // Concurrent todo sets wake_dirty while the first wake is heading for timeout.
        alpha.tell_todo("later", "during-timeout");
        waking.join().unwrap();
    });

    let pid: u32 = fs::read_to_string(alpha.program.with_extension("0.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    aigit_plugin_kit::testing::wait_until("stalled adapter killed", Duration::from_secs(2), || {
        !platform::is_process_alive(pid)
    });

    assert_unconfirmed(&alpha, "work", Some("超时"));
    let later = alpha.held("later").expect("concurrent todo preserved");
    assert_eq!(later["wake_unconfirmed"], false, "{later}");
    assert!(!alpha.called(1), "must not blindly relaunch after timeout");
    assert!(!beta.called(0), "must not route wake to sibling workdir");

    // Repeated tell cannot trigger a second launch, and another session cannot steal it.
    alpha.tell_todo("work", "timeout-todo");
    assert!(!alpha.called(1));
    alpha.response(&alpha.request("turn_start", "other-session"), false);
    assert!(alpha.held("work").is_some());

    // Next normal hook of the same session delivers the unconfirmed todo, then turn_end delivers later.
    deliver_and_confirm(&alpha, "turn_start", "s1", "timeout-todo");
    assert!(alpha.held("work").is_none());
    deliver_and_confirm(&alpha, "turn_end", "s1", "during-timeout");
    assert!(alpha.held("later").is_none());
}

#[test]
fn abnormal_exit_is_unconfirmed_even_with_stdout_json_and_delivers_on_next_hook() {
    let cases: [(&str, &str, &[u8]); 3] = [
        ("early-crash", "early", b""),
        (
            "exit-after-delivered",
            "error",
            br#"{"version":1,"id":"alpha","outcome":"delivered","message":"sent before crash"}"#,
        ),
        (
            "exit-after-failed",
            "error",
            br#"{"version":1,"id":"alpha","outcome":"failed","message":"not sent before crash"}"#,
        ),
    ];
    for (label, mode, raw_out) in cases {
        let scene = Scene::new(&format!("ext-wake-{label}"), &["a"]);
        let alpha = ExtHost::new(&scene, "a", "alpha");
        let beta = ExtHost::new(&scene, "a", "beta");
        alpha.idle("s1");
        alpha.script_raw(0, mode, raw_out);
        beta.script_reply(0, "", "delivered", "wrong host");

        alpha.tell_todo("work", &format!("todo-{label}"));
        assert_unconfirmed(&alpha, "work", Some("退出失败"));
        assert!(!alpha.called(1), "{label}: must not auto-retry");
        assert!(!beta.called(0), "{label}: must not redirect to beta");

        alpha.tell_todo("work", &format!("todo-{label}"));
        assert!(
            !alpha.called(1),
            "{label}: follow-up tell must not relaunch"
        );
        beta.response(&beta.request("turn_start", "s1"), false);
        deliver_and_confirm(&alpha, "turn_start", "s1", &format!("todo-{label}"));
        assert!(alpha.held("work").is_none(), "{label}");
    }
}

#[test]
fn malformed_or_truncated_json_replies_are_unconfirmed_and_never_relaunch() {
    let cases: [(&str, &[u8]); 10] = [
        (
            "duplicate-outcome",
            br#"{"version":1,"id":"alpha","outcome":"failed","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "truncated",
            br#"{"version":1,"id":"alpha","outcome":"deliv"#,
        ),
        ("empty", b""),
        (
            "missing-message",
            br#"{"version":1,"id":"alpha","outcome":"delivered"}"#,
        ),
        ("array-delivered", br#"[1,"alpha","delivered","ok"]"#),
        ("array-failed", br#"[1,"alpha","failed","not sent"]"#),
        (
            "trailing-json",
            br#"{"version":1,"id":"alpha","outcome":"delivered","message":"ok"} {}"#,
        ),
        (
            "wrong-version",
            br#"{"version":2,"id":"alpha","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "wrong-id",
            br#"{"version":1,"id":"beta","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "unknown-outcome",
            br#"{"version":1,"id":"alpha","outcome":"maybe","message":"?"}"#,
        ),
    ];
    for (label, raw_out) in cases {
        let scene = Scene::new(&format!("ext-wake-json-{label}"), &["a"]);
        let alpha = ExtHost::new(&scene, "a", "alpha");
        alpha.idle("s1");
        alpha.script_raw(0, "", raw_out);

        alpha.tell_todo("work", &format!("json-{label}"));
        assert!(alpha.called(0), "{label}: adapter must have been invoked");
        assert_unconfirmed(&alpha, "work", None);
        assert!(!alpha.called(1), "{label}: must not relaunch");

        alpha.tell_todo("work", &format!("json-{label}"));
        assert!(!alpha.called(1), "{label}: repeat tell must not relaunch");

        deliver_and_confirm(&alpha, "turn_start", "s1", &format!("json-{label}"));
        assert!(alpha.held("work").is_none(), "{label}");
    }
}

#[test]
fn explicit_failed_and_pre_spawn_rejections_keep_idle_and_allow_retry_to_delivered() {
    let scene = Scene::new("ext-wake-failed-and-ok", &["a"]);
    let alpha = ExtHost::new(&scene, "a", "alpha");
    alpha.idle("s1");

    // 1. Pre-spawn nested guard: never starts adapter, keeps idle and wake_unconfirmed=false.
    let mut nested = Command::new(common::bin_dir().join("aigit"));
    nested
        .arg("-C")
        .arg(scene.dir("a"))
        .args([
            "agent", "tell", "--key", "work", "--todo", "--text", "retry-me",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut nested);
    nested.env("AIGIT_AGENT_HOST_CALL", "parent hook");
    let out = nested.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!alpha.called(0), "nested guard must reject before spawning");
    assert_eq!(alpha.held("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "pre-spawn failure keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("递归"),
        "{st}"
    );

    // 2. Explicit `failed` (exit 0) keeps todo and idle, allowing retry.
    alpha.script_reply(0, "", "failed", "host busy");
    alpha.tell_todo("work", "retry-me");
    assert!(alpha.called(0));
    assert_eq!(alpha.held("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "explicit failed keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert_eq!(st["woken"]["why"], "host busy", "{st}");

    // 3. Explicit `failed` with blank message still yields a non-empty diagnostic reason.
    alpha.script_reply(1, "", "failed", "   ");
    alpha.tell_todo("work", "retry-me");
    assert!(alpha.called(1));
    assert_eq!(alpha.held("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        !st["woken"]["why"].as_str().unwrap().trim().is_empty(),
        "{st}"
    );

    // 4. Control: confirmed `delivered` finishes todo, flips Busy, and next hooks stay quiet.
    alpha.script_reply(2, "", "delivered", "accepted");
    alpha.tell_todo("work", "retry-me");
    assert!(alpha.called(2));
    assert_eq!(recorded(&alpha.program, 2)["session"], "s1");
    assert!(alpha.held("work").is_none());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "delivered must flip Busy: {st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");

    let next_start = alpha.response(&alpha.request("turn_start", "s1"), true);
    assert_eq!(next_start["reply"]["kind"], "nothing", "{next_start}");
    let next_end = alpha.response(&alpha.request("turn_end", "s1"), true);
    assert_eq!(next_end["reply"]["kind"], "nothing", "{next_end}");
}

#[test]
fn unconfirmed_wake_skips_reidle_relaunch_and_never_leaks_across_session_switch() {
    // Part A: re-idling without delivering the unconfirmed todo must not re-wake it,
    // while a brand-new todo can still wake without carrying the unconfirmed one.
    let scene = Scene::new("ext-wake-reidle", &["a"]);
    let alpha = ExtHost::new(&scene, "a", "alpha");
    alpha.idle("s1");
    alpha.script_raw(0, "", b"{");
    alpha.tell_todo("old", "hold-for-hook");
    assert_unconfirmed(&alpha, "old", None);

    let mut quiet_end = alpha.request("turn_end", "s1");
    quiet_end["replies"] = json!({});
    assert_eq!(alpha.response(&quiet_end, true)["ack"], false);
    assert!(!scene.agent_status("a")["idle"].is_null());

    alpha.tell_todo("old", "hold-for-hook");
    assert!(
        !alpha.called(1),
        "re-telling unconfirmed todo must not wake"
    );

    alpha.script_reply(1, "", "delivered", "ok");
    alpha.tell_todo("fresh", "fresh-todo");
    assert!(alpha.called(1));
    let wake_text = recorded(&alpha.program, 1)["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(wake_text.contains("fresh-todo"), "{wake_text}");
    assert!(!wake_text.contains("hold-for-hook"), "{wake_text}");
    assert!(alpha.held("fresh").is_none());
    deliver_and_confirm(&alpha, "turn_start", "s1", "hold-for-hook");
    assert!(alpha.held("old").is_none());

    // Part B: late broken-JSON wake from s1 must not mark s2's todo unconfirmed.
    let scene2 = Scene::new("ext-wake-switch-broken", &["a"]);
    let a2 = ExtHost::new(&scene2, "a", "alpha");
    a2.idle("s1");
    a2.script_raw(0, "pause", b"{broken");
    std::thread::scope(|scope| {
        let waking = scope.spawn(|| a2.tell_todo("work", "for-s1"));
        wait_for("s1 wake paused", || {
            a2.program.with_extension("0.ready").is_file()
        });
        assert_eq!(
            a2.response(&a2.request("session_start", "s2"), true)["ack"],
            false
        );
        a2.tell_todo("work", "for-s2");
        fs::write(a2.program.with_extension("0.go"), b"").unwrap();
        waking.join().unwrap();
    });

    let st = scene2.agent_status("a");
    assert_eq!(st["session"], "s2", "{st}");
    assert!(
        st["woken"].is_null(),
        "stale unconfirmed must not set s2 woken: {st}"
    );
    let note = a2.held("work").unwrap();
    assert_eq!(note["text"], "for-s2");
    assert_eq!(note["wake_unconfirmed"], false, "{note}");
    deliver_and_confirm(&a2, "turn_end", "s2", "for-s2");
    assert!(a2.held("work").is_none());
}

#[test]
fn unregistered_host_keeps_idle_and_blank_uncertain_delivers_on_before_model() {
    let scene = Scene::new("ext-wake-unreg-and-bm", &["a"]);
    let alpha = ExtHost::new(&scene, "a", "alpha");
    let beta = ExtHost::new(&scene, "a", "beta");
    alpha.idle("s1");
    alpha.script_reply(0, "", "uncertain", "   ");
    beta.script_reply(0, "", "delivered", "must not run");

    scene.git(
        &scene.repo,
        &[
            "config",
            "--local",
            "--unset",
            "aigit-agent.host.alpha.path",
        ],
    );
    alpha.tell_todo("work", "unreg-then-bm");
    assert!(!alpha.called(0) && !beta.called(0));
    assert_eq!(alpha.held("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(
        !st["idle"].is_null(),
        "missing registration keeps idle: {st}"
    );
    assert_eq!(st["woken"]["ok"], false, "{st}");

    scene.config(
        "aigit-agent.host.alpha.path",
        alpha.program.to_str().unwrap(),
    );
    alpha.tell_todo("work", "unreg-then-bm");
    assert!(alpha.called(0) && !beta.called(0));
    assert_unconfirmed(&alpha, "work", None);
    assert!(!alpha.called(1));

    deliver_and_confirm(&alpha, "before_model", "s1", "unreg-then-bm");
    assert!(alpha.held("work").is_none());
}
