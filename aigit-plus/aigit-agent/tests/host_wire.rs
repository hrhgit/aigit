//! End-to-end wire tests. Real agent and repositories, standalone fake adapter.
mod common;
#[path = "host_extensions/fixture.rs"]
mod fixture;

use common::{Scene, tell, undelivered, wait_for};
use fixture::{adapter, recorded, script};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

struct Host<'a> {
    scene: &'a Scene,
    dir: &'a str,
    id: &'a str,
    program: PathBuf,
}

impl<'a> Host<'a> {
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

    fn request(&self, moment: &str) -> Value {
        let mut input = json!({
            "version":1,
            "event":{"host":self.id,"moment":moment,"session":"shared"},
            "wake":{"can_wake":true,"checks_idle":true},
            "replies":{"context":true,"continue":true}
        });
        if moment == "turn_end" {
            input["event"]["turn_end"] =
                json!({"outcome":"normal","background":false,"can_continue":true});
        }
        if moment == "session_start" {
            input["wake_witness"] =
                json!({"kind":"address","address":format!("endpoint/{}", self.id)});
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

    fn response(&self, frame: &Value, success: bool) -> Value {
        let output = self.start(frame).wait_with_output().unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["version"], 1, "{reply}");
        assert_eq!(reply["ok"], success, "{reply}");
        reply
    }

    fn quiet(&self, moment: &str) {
        let r = self.response(&self.request(moment), true);
        assert_eq!(r["ack"], false, "{r}");
    }

    fn idle(&self) {
        self.quiet("session_start");
        self.quiet("turn_end");
        assert!(!self.scene.agent_status(self.dir)["idle"].is_null());
    }

    fn reply(&self, mode: &str, outcome: &str) {
        script(
            &self.program,
            0,
            mode,
            &json!({
                "version":1, "id":self.id, "outcome":outcome, "message":format!("test {outcome}")
            }),
        );
    }

    fn send(&self, text: &str) {
        tell(
            self.scene,
            self.dir,
            &["--key", "work", "--text", text, "--todo"],
        );
    }

    fn pending(&self) -> Option<Value> {
        undelivered(self.scene, self.dir)
            .into_iter()
            .find(|v| v["key"] == "work")
    }
}

fn receive(child: &mut Child) -> Value {
    let mut buf = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut buf)
        .unwrap();
    serde_json::from_str(&buf).unwrap_or_else(|e| panic!("{e}: {buf}"))
}

#[test]
fn rejects_wrong_version_program_host_cwd_raw_and_nested_dispatch_before_state() {
    let scene = Scene::new("wire-invalid", &["a", "b"]);
    let host = Host::new(&scene, "a", "alpha");
    let initial = fs::read(scene.state_file("a")).ok();
    let valid = host.request("session_start");
    let mut missing = valid.clone();
    missing.as_object_mut().unwrap().remove("version");
    host.response(&missing, false);
    for (name, value) in [
        ("/version", json!(2)),
        ("/event/host", json!("beta")),
        ("/wake_witness", json!({"kind":"deferred"})),
    ] {
        let mut input = valid.clone();
        *input.pointer_mut(name).unwrap() = value;
        host.response(&input, false);
    }
    for (key, value) in [
        ("raw", json!({"private":true})),
        ("cwd", json!(scene.dir("b"))),
    ] {
        let mut input = valid.clone();
        input["event"][key] = value;
        host.response(&input, false);
    }
    let mut nested = host
        .command()
        .env("AIGIT_AGENT_HOST_CALL", "parent")
        .spawn()
        .unwrap();
    drop(nested.stdin.take());
    assert!(!nested.wait_with_output().unwrap().status.success());
    let wrong = Host {
        program: adapter(&scene.root, "another"),
        ..host
    };
    wrong.response(&valid, false);
    assert_eq!(fs::read(scene.state_file("a")).ok(), initial);
}

#[test]
fn dropped_ack_retries_the_message_and_a_late_ack_cannot_finish_its_replacement() {
    let scene = Scene::new("wire-receipt", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.quiet("session_start");
    host.send("old");
    let mut child = host.start(&host.request("turn_end"));
    let msg = receive(&mut child);
    assert_eq!(msg["ack"], true, "{msg}");
    assert!(msg["reply"]["reason"].as_str().unwrap().contains("old"));
    // Closing stdin before writing is an unconfirmed delivery.
    assert!(!child.wait_with_output().unwrap().status.success());
    assert!(host.pending().is_some());

    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    host.send("replacement"); // directory lock cannot be held awaiting a receipt
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version":1,"written":true})
    )
    .unwrap();
    assert_eq!(receive(&mut child)["confirmed"], false);
    assert!(child.wait().unwrap().success());
    assert_eq!(host.pending().unwrap()["text"], "replacement");

    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version":1,"written":true})
    )
    .unwrap();
    assert_eq!(receive(&mut child)["confirmed"], true);
    assert!(child.wait().unwrap().success());
    assert!(host.pending().is_none());
}

#[test]
fn slow_wake_does_not_block_another_host_or_clear_a_new_session_with_the_same_id() {
    let scene = Scene::new("wire-concurrency", &["a", "b"]);
    let a = Host::new(&scene, "a", "alpha");
    let b = Host::new(&scene, "b", "beta");
    a.idle();
    b.idle();
    a.reply("pause", "delivered");
    b.reply("", "delivered");
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| a.send("from a"));
        wait_for("first host in wake", || {
            a.program.with_extension("0.ready").is_file()
        });
        b.send("from b");
        assert!(b.pending().is_none());
        assert!(!slow.is_finished());
        // A new host reuses both the old session number and the todo key.
        let c = Host::new(&scene, "a", "gamma");
        c.quiet("session_start");
        c.send("from c");
        a.quiet("session_end"); // stale end from alpha cannot close gamma
        assert_eq!(c.pending().unwrap()["text"], "from c");
        fs::write(a.program.with_extension("0.go"), b"").unwrap();
        slow.join().unwrap();
        assert_eq!(c.pending().unwrap()["text"], "from c");
        assert_eq!(scene.state("a")["session"]["host"], "gamma");
    });
    for host in [&a, &b] {
        let input = recorded(&host.program, 0);
        assert_eq!(input["id"], host.id);
        assert_eq!(input["address"], format!("endpoint/{}", host.id));
        assert_eq!(input["session"], "shared");
        assert!(
            input["text"]
                .as_str()
                .unwrap()
                .contains(&format!("from {}", host.dir))
        );
        assert!(input.get("token").is_none() && input.get("data").is_none());
    }
}

#[test]
fn replaced_program_cannot_receive_the_previous_sessions_message() {
    let scene = Scene::new("wire-replaced", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.idle();
    host.reply("", "delivered");
    let replacement = adapter(&scene.root, "replacement");
    fs::rename(&host.program, host.program.with_extension("old")).unwrap();
    fs::rename(replacement, &host.program).unwrap();
    host.send("do not redirect");
    assert!(!host.program.with_extension("0.in").exists());
    assert!(host.pending().is_some());
    let state = scene.state("a");
    assert_eq!(state["session"]["woken"]["ok"], false, "{state}");
    host.response(&host.request("turn_start"), false);
}

#[test]
fn uncertain_wake_is_held_for_a_hook_without_automatic_resend() {
    let scene = Scene::new("wire-uncertain", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.idle();
    host.reply("", "uncertain");
    host.send("keep for hook");
    let note = host.pending().unwrap();
    assert_eq!(note["wake_unconfirmed"], true, "{note}");
    let mut event = host.request("turn_start");
    event["replies"] = json!({});
    host.response(&event, true);
    let mut child = host.start(&host.request("turn_end"));
    let msg = receive(&mut child);
    assert_eq!(msg["ack"], true, "{msg}");
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version":1,"written":true})
    )
    .unwrap();
    assert_eq!(receive(&mut child)["confirmed"], true);
    assert!(child.wait().unwrap().success());
    assert!(!host.program.with_extension("1.in").exists());
    assert!(host.pending().is_none());
}

#[test]
fn late_event_from_previous_session_cannot_replace_the_new_owner() {
    let scene = Scene::new("wire-owner", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.quiet("session_start");
    let mut next = host.request("session_start");
    next["event"]["session"] = json!("new");
    next["wake_witness"]["address"] = json!("endpoint/new");
    host.response(&next, true);
    let snapshot = scene.state("a");
    host.response(&host.request("turn_end"), false);
    host.quiet("session_end");
    assert_eq!(scene.state("a")["session"], snapshot["session"]);
}
