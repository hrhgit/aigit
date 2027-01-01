//! Reproducers for silent message swallowing and dropped retries on external v1
//! hook receipts (multi-file caught-up while in flight, and SessionStart core
//! todos losing receipt without `due_next_turn`).

use super::{Guard, edit_tool};
use crate::common::{Scene, wait_caught_up};
use crate::wire::{Host, read_json, send_ack};
use serde_json::{Value, json};
use std::path::PathBuf;

fn read_tool(scene: &Scene, dir: &str, files: &[&str]) -> Value {
    let paths: Vec<_> = files.iter().map(|f| scene.dir(dir).join(f)).collect();
    json!({
        "name": "read",
        "id": "r1",
        "writes": [],
        "reads": paths,
        "looks": [],
        "command": null,
        "ok": true,
        "background": false
    })
}

fn setup_two_file_caught_up(label: &str) -> (Scene, PathBuf) {
    let scene = Scene::new(label, &["a", "b"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.response(&alpha.request("session_start"), true);

    let mut read_ev = alpha.request("after_tool");
    read_ev["event"]["tool"] = read_tool(&scene, "a", &["f.txt", "g.txt"]);
    alpha.response(&read_ev, true);

    scene.edit("b", "sb", "f.txt", "one\npeer f\nthree\n");
    scene.edit("b", "sb", "g.txt", "g peer\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\npeer f\nthree\n");
    wait_caught_up(&scene, "a", "g.txt", "g peer\n");
    let program = alpha.program;
    (scene, program)
}

fn loud_after_edit(host: &Host<'_>, id: &str, file: &str, body: &str) -> Value {
    let mut ev = host.request("after_tool");
    ev["event"]["tool"] = edit_tool(host, id, file, body);
    ev
}

fn assert_caught_up_single_file(reply: &Value, expected: &str, absent: &str) {
    assert_eq!(reply["ack"], true, "{reply}");
    let body = reply["reply"]["text"].as_str().unwrap();
    assert!(body.contains(expected) && !body.contains(absent), "{reply}");
}

#[test]
fn multifile_caught_up_settles_each_file_without_swallowing_siblings() {
    let (scene, prog) = setup_two_file_caught_up("receipt-multifile-one-lock");
    let alpha = Host::with_program(&scene, "a", "alpha", prog);

    // Both replies are out before either is confirmed, as with parallel tools.
    let mut f = Guard(alpha.start(&loud_after_edit(&alpha, "e1", "f.txt", "a edit f\n")));
    let r1 = read_json(&mut f.0);
    assert_caught_up_single_file(&r1, "f.txt", "g.txt");

    let mut g = Guard(alpha.start(&loud_after_edit(&alpha, "e2", "g.txt", "a edit g\n")));
    let r2 = read_json(&mut g.0);
    assert_caught_up_single_file(&r2, "g.txt", "f.txt");
    for mut hook in [f, g] {
        assert_eq!(send_ack(&mut hook.0, 1, true)["confirmed"], true);
        assert!(hook.0.wait().unwrap().success());
    }

    let bm = alpha.response(&alpha.request("before_model"), true);
    assert_eq!(bm["ack"], false, "{bm}");
    assert_eq!(bm["reply"]["kind"], "nothing", "{bm}");
}

#[test]
fn session_start_core_todo_lost_receipt_retries_on_next_turn_start() {
    let scene = Scene::new("receipt-session-start-retry", &["a"]);
    scene.pre_land("echo 'lint failed on f.txt' >&2; exit 1");
    let alpha = Host::new(&scene, "a", "alpha");

    alpha.response(&alpha.request_for("session_start", "s1"), true);
    let mut edit = alpha.request_for("after_tool", "s1");
    edit["event"]["tool"] = edit_tool(&alpha, "e1", "f.txt", "bad code\n");
    alpha.response(&edit, true);

    // Control: losing the TurnEnd receipt sets due_next_turn, so TurnStart retries immediately.
    let mut end1 = Guard(alpha.start(&alpha.request_for("turn_end", "s1")));
    let end_msg = read_json(&mut end1.0);
    assert_eq!(end_msg["ack"], true, "{end_msg}");
    assert!(
        end_msg["reply"]["reason"]
            .as_str()
            .unwrap()
            .contains("lint failed"),
        "{end_msg}"
    );
    assert_eq!(send_ack(&mut end1.0, 1, false)["confirmed"], false);
    assert!(end1.0.wait().unwrap().success());

    let mut ts1 = Guard(alpha.start(&alpha.request_for("turn_start", "s1")));
    let ts1_msg = read_json(&mut ts1.0);
    assert_eq!(
        ts1_msg["ack"], true,
        "control TurnStart retry failed: {ts1_msg}"
    );
    assert!(
        ts1_msg["reply"]["text"]
            .as_str()
            .unwrap()
            .contains("lint failed"),
        "{ts1_msg}"
    );
    assert_eq!(send_ack(&mut ts1.0, 1, false)["confirmed"], false);
    assert!(ts1.0.wait().unwrap().success());

    // Repro: switching to s2 must not hand s1's core todo to the new session.
    // The note stays pending for s1 and is not acknowledged by s2.
    let mut start2 = Guard(alpha.start(&alpha.request_for("session_start", "s2")));
    let start_msg = read_json(&mut start2.0);
    assert!(
        !start_msg["reply"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("lint failed"),
        "s2 must not receive s1's core todo: {start_msg}"
    );
    assert!(start2.0.wait().unwrap().success());

    let mut ts2 = Guard(alpha.start(&alpha.request_for("turn_start", "s2")));
    let ts2_msg = read_json(&mut ts2.0);
    if ts2_msg["ack"] == true {
        let _ = send_ack(&mut ts2.0, 1, false);
    }
    assert!(ts2.0.wait().unwrap().success());

    assert_eq!(
        ts2_msg["ack"],
        false,
        "s2 must not receive s1's core todo after a session switch: \
         reply={ts2_msg}, notes={}",
        scene.state("a")["inbox"]["notes"]
    );
    assert!(
        !ts2_msg["reply"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("lint failed"),
        "s2 must not receive s1's core todo: {ts2_msg}"
    );
    assert!(
        scene.state("a")["inbox"]["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|n| n["key"] == "land-failed:1")),
        "s1's core todo must remain pending for its addressed session"
    );
}
