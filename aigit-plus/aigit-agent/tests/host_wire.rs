//! End-to-end wire tests. Real agent and repositories, standalone fake adapter.
use crate::common;
use crate::fixture;
#[path = "host_wire/late_events.rs"]
mod late_events;
use crate::wire;

use common::{Scene, tell, wait_for};
use fixture::{adapter, recorded};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use wire::{Host, read_json as receive, send_ack};

impl Host<'_> {
    fn quiet(&self, moment: &str) {
        let r = self.response(&self.request(moment), true);
        assert_eq!(r["ack"], false, "{r}");
    }

    fn idle(&self) {
        self.idle_for("shared");
    }

    fn reply(&self, mode: &str, outcome: &str) {
        self.script_reply(0, mode, outcome, &format!("test {outcome}"));
    }

    fn clear(&self) {
        tell(self.scene, self.dir, &["--key", "work", "--clear"]);
    }
}

#[test]
fn arbitrary_host_can_preview_a_write_by_path_without_a_hold() {
    let scene = Scene::new("wire-preview", &["a", "b"]);
    let host = Host::new(&scene, "b", "alpha");
    host.quiet("session_start");
    scene.write("a", "shared.txt", "new\n");
    scene.aigit(&scene.dir("a"), &["land", "-m", "shared source"]);
    common::wait_caught_up(&scene, "b", "shared.txt", "new\n");
    let mut pre = host.request("before_tool");
    pre["foreground_hold"] = json!(false);
    pre["event"]["tool"] =
        json!({"name":"custom_editor","background":false,"writes":["shared.txt"]});
    // The first reply never reached the host: the source is offered again.
    for written in [false, true] {
        let mut hook = host.start(&pre);
        let reply = receive(&mut hook);
        assert_eq!(reply["ack"], true, "{reply}");
        assert!(
            reply["reply"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("shared source")),
            "{reply}"
        );
        assert_eq!(send_ack(&mut hook, 1, written)["confirmed"], written);
        assert!(hook.wait().unwrap().success());
    }
    assert!(!common::kernel_holds(&scene, "b"));
    assert_eq!(host.response(&pre, true)["reply"]["kind"], "nothing");
}

#[test]
fn upgraded_v1_adapter_continues_active_session_and_wake_without_restart() {
    let scene = Scene::new("wire-live-upgrade", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.idle();
    host.reply("", "delivered");
    // Replace the registered adapter binary in place while keeping v1 protocol.
    let replacement = adapter(&scene.root, "replacement");
    fs::rename(&host.program, host.program.with_extension("old")).unwrap();
    fs::rename(replacement, &host.program).unwrap();
    // Mid-session hooks and reverse wake both continue smoothly without restart.
    host.send("work", "reach upgraded adapter");
    assert!(host.called(0));
    assert!(host.pending("work").is_none());
    assert_eq!(scene.state("a")["session"]["woken"]["ok"], true);
    host.response(&host.request("turn_start"), true);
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
    host.send("work", "still pending");
    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    writeln!(child.stdin.as_mut().unwrap(), "[1,true]").unwrap();
    let reply = receive(&mut child);
    assert!(!child.wait().unwrap().success(), "{reply}");
    assert_eq!(reply["ok"], false);
    assert_eq!(host.pending("work").unwrap()["text"], "still pending");
}

#[test]
fn dropped_ack_retries_the_message_and_a_late_ack_cannot_finish_its_replacement() {
    let scene = Scene::new("wire-receipt", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.quiet("session_start");
    host.send("work", "old");
    let mut child = host.start(&host.request("turn_end"));
    let msg = receive(&mut child);
    assert_eq!(msg["ack"], true, "{msg}");
    assert!(msg["reply"]["reason"].as_str().unwrap().contains("old"));
    // Closing stdin before writing is an unconfirmed delivery.
    assert!(!child.wait_with_output().unwrap().status.success());
    assert!(host.pending("work").is_some());

    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    host.send("work", "replacement"); // directory lock cannot be held awaiting a receipt
    assert_eq!(send_ack(&mut child, 1, true)["confirmed"], false);
    assert!(child.wait().unwrap().success());
    assert_eq!(host.pending("work").unwrap()["text"], "replacement");

    let mut child = host.start(&host.request("turn_end"));
    assert_eq!(receive(&mut child)["ack"], true);
    assert_eq!(send_ack(&mut child, 1, true)["confirmed"], true);
    assert!(child.wait().unwrap().success());
    assert!(host.pending("work").is_none());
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
        let slow = scope.spawn(|| a.send("work", "from a"));
        wait_for("first host in wake", || {
            a.program.with_extension("0.ready").is_file()
        });
        b.send("work", "from b");
        assert!(b.pending("work").is_none());
        assert!(!slow.is_finished());
        // A new host reuses both the old session number and the todo key.
        let c = Host::new(&scene, "a", "gamma");
        c.quiet("session_start");
        c.send("work", "from c");
        a.quiet("session_end"); // stale end from alpha cannot close gamma
        assert_eq!(c.pending("work").unwrap()["text"], "from c");
        fs::write(a.program.with_extension("0.go"), b"").unwrap();
        slow.join().unwrap();
        assert_eq!(c.pending("work").unwrap()["text"], "from c");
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
fn uncertain_wake_is_held_for_a_hook_without_automatic_resend() {
    let scene = Scene::new("wire-uncertain", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    host.idle();
    host.reply("", "uncertain");
    host.send("work", "keep for hook");
    let note = host.pending("work").unwrap();
    assert_eq!(note["wake_unconfirmed"], true, "{note}");
    let mut event = host.request("turn_start");
    event["replies"] = json!({});
    host.response(&event, true);
    let mut child = host.start(&host.request("turn_end"));
    let msg = receive(&mut child);
    assert_eq!(msg["ack"], true, "{msg}");
    assert_eq!(send_ack(&mut child, 1, true)["confirmed"], true);
    assert!(child.wait().unwrap().success());
    assert!(!host.called(1));
    assert!(host.pending("work").is_none());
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
    host.response(&host.request("turn_end"), true);
    host.quiet("session_end");
    let snapshot = scene.state("a");
    host.response(&host.request("turn_end"), true);
    assert_eq!(scene.state("a")["session"], snapshot["session"]);
    assert_eq!(snapshot["session"]["wake_to"], "endpoint/new");
}

fn deliver_and_confirm(host: &Host<'_>, moment: &str, expected: &str) {
    let mut child = host.confirm_frame(&host.request(moment), expected);
    assert!(child.wait().unwrap().success());
}

#[test]
fn late_subagent_event_from_old_session_must_not_steal_or_finish_new_sessions_todo() {
    let scene = Scene::new("wire-race-old-subagent", &["a"]);
    let s2 = Host::new(&scene, "a", "alpha");
    let mut old = s2.request("session_start");
    old["event"]["session"] = json!("s1");
    s2.response(&old, true);
    s2.response(&s2.request_for("session_end", "s1"), true);
    s2.quiet("session_start");
    s2.send("work", "for s2 only");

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
        s2.pending("work"),
        scene.state("a")["session"]
    );
    assert_eq!(
        s2.pending("work")
            .expect("s2's todo must remain undelivered")["text"],
        "for s2 only"
    );
    let session = &scene.state("a")["session"];
    assert_eq!(session["id"], "shared", "{session}");
    assert!(
        session["agents"].get("old-sub").is_none(),
        "old session's subagent must not register under s2: {session}"
    );

    deliver_and_confirm(&s2, "turn_start", "for s2 only");
    assert!(s2.pending("work").is_none());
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
        let waking = scope.spawn(|| alpha.send("work", "keep across end"));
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
    let note = alpha
        .note_state("work")
        .expect("todo kept after session_end");
    assert!(note["said"].is_null(), "{note}");
    assert!(
        note["waking_until"].is_null(),
        "stale waking_until lock must be cleared when wake sees session_gen change: {note}"
    );

    // Late turn_end from the already-ended session must not finish or resurrect it.
    alpha.quiet("turn_end");
    assert!(scene.state("a")["session"]["ended"].is_u64());
    assert_eq!(alpha.pending("work").unwrap()["text"], "keep across end");

    // A different host reusing the same session name takes over cleanly.
    beta.quiet("session_start");
    deliver_and_confirm(&beta, "turn_end", "keep across end");
    assert!(beta.pending("work").is_none());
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

    alpha.send("work", "deliver once");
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

    // Replace alpha on disk while its receipt is still unconfirmed: same v1 protocol stays valid.
    fs::rename(&alpha.program, alpha.program.with_extension("old")).unwrap();
    fs::rename(&replacement, &alpha.program).unwrap();

    // Another host with the same session name cannot take over on turn_end alone.
    beta.response(&beta.request("turn_end"), false);
    beta.quiet("session_start");
    assert_eq!(scene.state("a")["session"]["host"], "beta");

    alpha.quiet("session_end");
    // Old alpha's late confirmation cannot finish beta's todo.
    assert_eq!(send_ack(&mut alpha_end, 1, true)["confirmed"], false);
    assert!(alpha_end.wait().unwrap().success());
    assert_eq!(beta.pending("work").unwrap()["text"], "deliver once");

    // Explicit written:false and bad ack version both keep the todo pending.
    let mut beta_end = beta.start(&beta.request("turn_end"));
    assert_eq!(receive(&mut beta_end)["ack"], true);
    assert_eq!(send_ack(&mut beta_end, 1, false)["confirmed"], false);
    assert!(beta_end.wait().unwrap().success());
    assert_eq!(beta.pending("work").unwrap()["text"], "deliver once");

    let mut bad_ack = beta.start(&beta.request("turn_start"));
    assert_eq!(receive(&mut bad_ack)["ack"], true);
    assert_eq!(send_ack(&mut bad_ack, 2, true)["ok"], false);
    assert!(!bad_ack.wait().unwrap().success());
    assert_eq!(beta.pending("work").unwrap()["text"], "deliver once");

    // Same-text withdraw and re-hang while a hook receipt is in flight.

    beta.clear();
    beta.send("work", "deliver once");

    let mut rehang_hook = beta.start(&beta.request("turn_end"));
    assert_eq!(receive(&mut rehang_hook)["ack"], true);
    beta.clear();
    beta.send("work", "deliver once");

    assert_eq!(send_ack(&mut rehang_hook, 1, true)["confirmed"], false);
    assert!(rehang_hook.wait().unwrap().success());
    assert_eq!(beta.pending("work").unwrap()["text"], "deliver once");

    // Clean delivery confirms the rebuilt todo without creating a second landing.
    deliver_and_confirm(&beta, "turn_end", "deliver once");
    assert!(beta.pending("work").is_none());
    scene.settle();
    assert_eq!(scene.queue().len(), landed_entries);
}

#[cfg(unix)]
#[path = "host_wire/current_symlink.rs"]
mod current_symlink;
#[path = "host_wire/dual_dir.rs"]
mod dual_dir;
#[path = "host_wire/lookup.rs"]
mod lookup;
