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

    fn clear(&self) {
        tell(self.scene, self.dir, &["--key", "work", "--clear"]);
    }

    fn note_state(&self) -> Option<Value> {
        self.scene.state(self.dir)["inbox"]["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|n| n["key"] == "work")
            .cloned()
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
fn positional_array_cannot_confirm_an_unwritten_reply() {
    let scene = Scene::new("wire-positional-ack", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.quiet("session_start");
    host.send("still pending");
    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    writeln!(child.stdin.as_mut().unwrap(), "[1,true]").unwrap();
    let reply = receive(&mut child);
    assert!(!child.wait().unwrap().success(), "{reply}");
    assert_eq!(reply["ok"], false);
    assert_eq!(host.pending().unwrap()["text"], "still pending");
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

fn send_ack(child: &mut Child, version: u32, written: bool) -> Value {
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version": version, "written": written})
    )
    .unwrap();
    receive(child)
}

fn deliver_and_confirm(host: &Host<'_>, moment: &str, expected: &str) {
    let mut child = host.start(&host.request(moment));
    let msg = receive(&mut child);
    assert_eq!(msg["ok"], true, "{msg}");
    assert_eq!(msg["ack"], true, "{msg}");
    let body = msg["reply"]["reason"]
        .as_str()
        .or_else(|| msg["reply"]["text"].as_str())
        .unwrap_or("");
    assert!(body.contains(expected), "{msg}");
    let done = send_ack(&mut child, 1, true);
    assert_eq!(done["confirmed"], true, "{done}");
    assert!(child.wait().unwrap().success());
}

#[test]
fn late_subagent_event_from_old_session_must_not_steal_or_finish_new_sessions_todo() {
    let scene = Scene::new("wire-race-old-subagent", &["a"]);
    let s2 = Host::new(&scene, "a", "alpha");
    let mut old = s2.request("session_start");
    old["event"]["session"] = json!("s1");
    s2.response(&old, true);
    s2.quiet("session_start");
    s2.send("for s2 only");

    // End s2's turn without continue capability so the todo waits for s2's next turn_start.
    let mut end_no_reply = s2.request("turn_end");
    end_no_reply["replies"] = json!({});
    let end_resp = s2.response(&end_no_reply, true);
    assert_eq!(end_resp["ack"], false, "{end_resp}");
    assert!(!scene.agent_status("a")["idle"].is_null());

    // A faithful adapter forwards a late subagent turn_start belonging to old session s1.
    let late_sub = json!({
        "version": 1,
        "event": {
            "host": "alpha",
            "moment": "turn_start",
            "session": "s1",
            "subagent": {"id": "old-sub", "kind": "worker", "parent_is_root": true}
        },
        "wake": {"can_wake": true, "checks_idle": true},
        "replies": {"context": true, "continue": true}
    });
    let mut child = s2.start(&late_sub);
    let msg = receive(&mut child);
    let ack_resp = if msg["ok"] == true && msg["ack"] == true {
        Some(send_ack(&mut child, 1, true))
    } else {
        None
    };
    let _ = child.wait().unwrap();

    assert!(
        msg["ok"] == false || (msg["ack"] == false && msg["reply"]["kind"] == "nothing"),
        "late subagent from old session s1 must not receive s2's todo: reply={msg}, ack={ack_resp:?}, pending={:?}, session={}",
        s2.pending(),
        scene.state("a")["session"]
    );
    assert_eq!(
        s2.pending().expect("s2's todo must remain undelivered")["text"],
        "for s2 only"
    );
    let session = &scene.state("a")["session"];
    assert_eq!(session["id"], "shared", "{session}");
    assert!(
        session["agents"].get("old-sub").is_none(),
        "old session's subagent must not register under s2: {session}"
    );

    deliver_and_confirm(&s2, "turn_start", "for s2 only");
    assert!(s2.pending().is_none());
}

/// If `session_end` arrives while an external wake is in flight, the late wake
/// reply must clear `waking_until` without finishing the todo or writing `woken`,
/// a late `turn_end` from the ended session cannot steal it, and a new host
/// sharing the same session name can later take over and receive it.
#[test]
fn session_end_during_wake_releases_waking_lock_and_keeps_todo_for_next_host() {
    let scene = Scene::new("wire-race-end-during-wake", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    alpha.idle();
    alpha.reply("pause", "delivered");

    std::thread::scope(|scope| {
        let waking = scope.spawn(|| alpha.send("keep across end"));
        wait_for("alpha wake in flight", || {
            alpha.program.with_extension("0.ready").is_file()
        });
        alpha.quiet("session_end");
        fs::write(alpha.program.with_extension("0.go"), b"").unwrap();
        waking.join().unwrap();
    });

    let st = scene.state("a");
    assert!(st["session"]["ended"].is_u64(), "{st}");
    assert!(st["session"]["woken"].is_null(), "{st}");
    let note = alpha.note_state().expect("todo kept after session_end");
    assert!(note["said"].is_null(), "{note}");
    assert!(
        note["waking_until"].is_null(),
        "stale waking_until lock must be cleared when wake sees session_gen change: {note}"
    );

    // Late turn_end from the already-ended session must not finish or resurrect it.
    alpha.quiet("turn_end");
    assert!(scene.state("a")["session"]["ended"].is_u64());
    assert_eq!(alpha.pending().unwrap()["text"], "keep across end");

    // A different host reusing the same session name takes over cleanly.
    beta.quiet("session_start");
    deliver_and_confirm(&beta, "turn_end", "keep across end");
    assert!(beta.pending().is_none());
}

/// An in-flight hook receipt across a real landing cannot be confirmed after
/// another host with the same session name takes over, cannot be stolen by a
/// replaced binary or unstarted peer, survives `written: false`, bad ack version,
/// and same-text withdraw/re-hang, and never triggers a second landing.
#[test]
fn in_flight_receipt_survives_replace_host_switch_rejected_acks_and_same_text_rehang() {
    let scene = Scene::new("wire-race-receipt-handoff", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    let replacement = adapter(&scene.root, "replacement");

    alpha.quiet("session_start");
    let file = scene.write("a", "f.txt", "landed once\n");
    let mut after = alpha.request("after_tool");
    after["event"]["tool"] = json!({
        "name": "edit",
        "id": "t1",
        "writes": [file],
        "ok": true,
        "background": false
    });
    assert_eq!(alpha.response(&after, true)["ack"], false);

    alpha.send("deliver once");
    let mut alpha_end = alpha.start(&alpha.request("turn_end"));
    let first = receive(&mut alpha_end);
    assert_eq!(first["ack"], true, "{first}");
    assert!(
        first["reply"]["reason"]
            .as_str()
            .unwrap()
            .contains("deliver once")
    );
    scene.settle();
    let landed_entries = scene.queue().len();
    assert!(landed_entries >= 1);
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("landed once\n"));

    // Replace alpha on disk while its receipt is still unconfirmed.
    fs::rename(&alpha.program, alpha.program.with_extension("old")).unwrap();
    fs::rename(&replacement, &alpha.program).unwrap();
    alpha.response(&alpha.request("turn_end"), false);
    alpha.quiet("session_end");
    assert!(scene.state("a")["session"]["ended"].is_null());

    // Another host with the same session name cannot take over on turn_end alone.
    beta.response(&beta.request("turn_end"), false);
    beta.quiet("session_start");
    assert_eq!(scene.state("a")["session"]["host"], "beta");

    // Old alpha's late confirmation cannot finish beta's todo.
    assert_eq!(send_ack(&mut alpha_end, 1, true)["confirmed"], false);
    assert!(alpha_end.wait().unwrap().success());
    assert_eq!(beta.pending().unwrap()["text"], "deliver once");

    // Explicit written:false and bad ack version both keep the todo pending.
    let mut beta_end = beta.start(&beta.request("turn_end"));
    assert_eq!(receive(&mut beta_end)["ack"], true);
    assert_eq!(send_ack(&mut beta_end, 1, false)["confirmed"], false);
    assert!(beta_end.wait().unwrap().success());
    assert_eq!(beta.pending().unwrap()["text"], "deliver once");

    let mut bad_ack = beta.start(&beta.request("turn_start"));
    assert_eq!(receive(&mut bad_ack)["ack"], true);
    assert_eq!(send_ack(&mut bad_ack, 2, true)["ok"], false);
    assert!(!bad_ack.wait().unwrap().success());
    assert_eq!(beta.pending().unwrap()["text"], "deliver once");

    // Same-text withdraw and re-hang while a hook receipt is in flight.

    beta.clear();
    beta.send("deliver once");

    let mut rehang_hook = beta.start(&beta.request("turn_end"));
    assert_eq!(receive(&mut rehang_hook)["ack"], true);
    beta.clear();
    beta.send("deliver once");

    assert_eq!(send_ack(&mut rehang_hook, 1, true)["confirmed"], false);
    assert!(rehang_hook.wait().unwrap().success());
    assert_eq!(beta.pending().unwrap()["text"], "deliver once");

    // Clean delivery confirms the rebuilt todo without creating a second landing.
    deliver_and_confirm(&beta, "turn_end", "deliver once");
    assert!(beta.pending().is_none());
    scene.settle();
    assert_eq!(scene.queue().len(), landed_entries);
}

fn whole_file_before_tool(host: &Host, session: &str) -> Value {
    let path = host.scene.dir(host.dir).join("f.txt");
    json!({
        "version": 1,
        "event": {
            "host": host.id,
            "moment": "before_tool",
            "session": session,
            "tool": {
                "name": "write",
                "id": "w1",
                "writes": [path],
                "whole_file_writes": [path],
                "reads": [],
                "looks": [],
                "command": null,
                "ok": null,
                "background": false
            }
        },
        "wake": {"can_wake": true, "checks_idle": true},
        "replies": {"deny": true},
        "foreground_hold": false
    })
}

#[test]
fn before_tool_whole_file_guard_rejects_foreign_or_stale_host_and_allows_owner() {
    let scene = Scene::new("wire-before-tool-guard", &["a", "b"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    alpha.quiet("session_start");

    // Control: owning host's whole-file BeforeTool succeeds cleanly when no caught-up note waits.
    let owner_req = whole_file_before_tool(&alpha, "shared");
    let ok = alpha.response(&owner_req, true);
    assert_eq!(ok["reply"]["kind"], "nothing", "{ok}");

    // Foreign host, stale session, and replaced program must all be rejected even without
    // foreground_hold or a pending snapshot refresh.
    beta.response(&whole_file_before_tool(&beta, "shared"), false);
    alpha.response(&whole_file_before_tool(&alpha, "stale"), false);

    // Prepare an unread caught-up note on f.txt whose seen HEAD already matches HEAD
    // (simulating an AfterTool without Context capability, so needs_snapshot is false).
    let path = scene.dir("a").join("f.txt");
    let mut read_ev = alpha.request("after_tool");
    read_ev["replies"] = json!({});
    read_ev["event"]["tool"] = json!({
        "name": "read", "id": "r1", "writes": [], "reads": [path],
        "looks": [], "command": null, "ok": true, "background": false
    });
    alpha.response(&read_ev, true);
    scene.edit("b", "sb", "f.txt", "one\npeer update\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    common::wait_caught_up(&scene, "a", "f.txt", "one\npeer update\nthree\n");
    // Refresh once via owner's BeforeTool (creates caught-up note) and verify owner is denied.
    let denied = alpha.response(&owner_req, true);
    assert_eq!(denied["reply"]["kind"], "deny", "{denied}");
    // Foreign host and stale session still must be rejected (ok=false), not receive owner's Deny.
    let mut after_edit = alpha.request("after_tool");
    after_edit["replies"] = json!({});
    after_edit["event"]["tool"] = json!({
        "name": "edit", "id": "e1", "writes": [path], "reads": [],
        "looks": [], "command": null, "ok": true, "background": false
    });
    alpha.response(&after_edit, true);
    beta.response(&whole_file_before_tool(&beta, "shared"), false);
    alpha.response(&whole_file_before_tool(&alpha, "stale"), false);
    let replacement = adapter(&scene.root, "alpha-replaced");
    fs::rename(&alpha.program, alpha.program.with_extension("old")).unwrap();
    fs::rename(replacement, &alpha.program).unwrap();
    alpha.response(&owner_req, false);
}

#[test]
fn late_events_after_session_end_ignore_same_host_and_reject_foreign_mid_session() {
    let scene = Scene::new("wire-late-after-end", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    alpha.quiet("session_start");
    alpha.quiet("session_end");

    let read_tool = json!({
        "name": "read", "id": "r1", "writes": [], "reads": [],
        "looks": [], "command": null, "ok": true, "background": false
    });
    // Control: genuine late event from the ended host is quietly ignored without
    // resurrecting `session.ended`.
    let mut late_sub = alpha.request("after_tool");
    late_sub["event"]["subagent"] = json!({"id": "sub-old"});
    late_sub["event"]["tool"] = read_tool.clone();
    let ok = alpha.response(&late_sub, true);
    assert_eq!(ok["reply"]["kind"], "nothing", "{ok}");
    assert!(scene.state("a")["session"]["ended"].is_u64());

    // Foreign host's subagent or sessionless mid-session hooks and a mismatched
    // session id on the same host are rejected instead of swallowed.
    let mut beta_sub = beta.request("after_tool");
    beta_sub["event"]["subagent"] = json!({"id": "sub-beta"});
    beta_sub["event"]["tool"] = read_tool.clone();
    beta.response(&beta_sub, false);

    let mut beta_sessionless = beta.request("after_tool");
    beta_sessionless["event"]
        .as_object_mut()
        .unwrap()
        .remove("session");
    beta_sessionless["event"]["tool"] = read_tool.clone();
    beta.response(&beta_sessionless, false);

    let mut alpha_new_id = alpha.request("after_tool");
    alpha_new_id["event"]["session"] = json!("s2");
    alpha_new_id["event"]["tool"] = read_tool;
    alpha.response(&alpha_new_id, false);

    // Control: explicit SessionStart from beta cleanly takes over.
    beta.quiet("session_start");
    assert_eq!(scene.state("a")["session"]["host"], "beta");
    assert!(scene.state("a")["session"]["ended"].is_null());
}

#[path = "host_wire/lookup.rs"]
mod lookup;
