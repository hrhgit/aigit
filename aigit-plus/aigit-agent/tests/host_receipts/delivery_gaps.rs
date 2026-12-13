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
fn multifile_caught_up_second_file_edit_while_first_receipt_in_flight_is_not_swallowed() {
    // Control: confirming f.txt's receipt before editing g.txt delivers g.txt's caught-up note.
    let (ctrl, ctrl_prog) = setup_two_file_caught_up("receipt-multifile-ctrl");
    let alpha_ctrl = Host::with_program(&ctrl, "a", "alpha", ctrl_prog);
    let mut c1 =
        Guard(alpha_ctrl.start(&loud_after_edit(&alpha_ctrl, "e1", "f.txt", "a edit f\n")));
    assert_caught_up_single_file(&read_json(&mut c1.0), "f.txt", "g.txt");
    assert_eq!(send_ack(&mut c1.0, 1, true)["confirmed"], true);
    assert!(c1.0.wait().unwrap().success());

    let mut c2 =
        Guard(alpha_ctrl.start(&loud_after_edit(&alpha_ctrl, "e2", "g.txt", "a edit g\n")));
    assert_caught_up_single_file(&read_json(&mut c2.0), "g.txt", "f.txt");
    assert_eq!(send_ack(&mut c2.0, 1, true)["confirmed"], true);
    assert!(c2.0.wait().unwrap().success());

    // Repro: editing g.txt while f.txt's caught-up receipt is still in flight must deliver
    // g.txt (immediately or on the next BeforeModel) instead of silently swallowing it.
    let (scene, prog) = setup_two_file_caught_up("receipt-multifile-repro");
    let alpha = Host::with_program(&scene, "a", "alpha", prog);
    let mut first = Guard(alpha.start(&loud_after_edit(&alpha, "e1", "f.txt", "a edit f\n")));
    assert_caught_up_single_file(&read_json(&mut first.0), "f.txt", "g.txt");

    let mut second = Guard(alpha.start(&loud_after_edit(&alpha, "e2", "g.txt", "a edit g\n")));
    let msg2 = read_json(&mut second.0);
    let mut saw_g = msg2["reply"]["text"]
        .as_str()
        .is_some_and(|t| t.contains("g.txt"));
    if msg2["ack"] == true {
        assert_eq!(send_ack(&mut second.0, 1, true)["confirmed"], true);
    }
    assert!(second.0.wait().unwrap().success());

    assert_eq!(send_ack(&mut first.0, 1, true)["confirmed"], true);
    assert!(first.0.wait().unwrap().success());

    let mut bm = Guard(alpha.start(&alpha.request("before_model")));
    let bm_msg = read_json(&mut bm.0);
    if bm_msg["ack"] == true {
        saw_g |= bm_msg["reply"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("g.txt"));
        assert_eq!(send_ack(&mut bm.0, 1, true)["confirmed"], true);
    }
    assert!(bm.0.wait().unwrap().success());

    assert!(
        saw_g,
        "g.txt caught-up note was silently swallowed while f.txt receipt was in flight: \
         after_tool2={msg2}, before_model={bm_msg}, notes={}",
        scene.state("a")["inbox"]["notes"]
    );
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

    // Repro: switching to s2 hands land-failed:1 on SessionStart with ack=true.
    // After written=false, the next TurnStart must retry per docs/plus/agent/host-wire.md.
    let mut start2 = Guard(alpha.start(&alpha.request_for("session_start", "s2")));
    let start_msg = read_json(&mut start2.0);
    assert_eq!(start_msg["ack"], true, "{start_msg}");
    assert!(
        start_msg["reply"]["text"]
            .as_str()
            .unwrap()
            .contains("lint failed"),
        "{start_msg}"
    );
    assert_eq!(send_ack(&mut start2.0, 1, false)["confirmed"], false);
    assert!(start2.0.wait().unwrap().success());

    let mut ts2 = Guard(alpha.start(&alpha.request_for("turn_start", "s2")));
    let ts2_msg = read_json(&mut ts2.0);
    if ts2_msg["ack"] == true {
        let _ = send_ack(&mut ts2.0, 1, false);
    }
    assert!(ts2.0.wait().unwrap().success());

    assert_eq!(
        ts2_msg["ack"],
        true,
        "lost SessionStart receipt for core todo must retry on next TurnStart: \
         reply={ts2_msg}, notes={}",
        scene.state("a")["inbox"]["notes"]
    );
}
