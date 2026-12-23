//! Reproducers for pending message version/premise and text changes while an
//! external v1 receipt is in flight.

use super::{Guard, silent_after_edit};
use crate::common::{Scene, tell};
use crate::wire::{Host, read_json, send_ack};

fn setup_v1_note(
    label: &str,
    confirm_wait: Option<&str>,
    key: &str,
    text: &str,
) -> (Scene, String) {
    let scene = Scene::new(label, &["a"]);
    if let Some(wait) = confirm_wait {
        scene.config("aigit-agent.confirmWait", wait);
    }
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.response(&alpha.request("session_start"), true);
    alpha.response(
        &silent_after_edit(&alpha, "shared", "e1", "f.txt", "v1\n"),
        true,
    );
    let v1 = scene.version("a");
    tell(
        &scene,
        "a",
        &[
            "--key",
            key,
            "--todo",
            "--path",
            "f.txt",
            "--version",
            &v1,
            "--to-responsible",
            "--text",
            text,
        ],
    );
    (scene, v1)
}

fn alpha_for(scene: &Scene) -> Host<'_> {
    let prog = scene
        .root
        .join("host bin")
        .join(format!("aigit-agent-alpha{}", std::env::consts::EXE_SUFFIX));
    Host::with_program(scene, "a", "alpha", prog)
}

/// Touch the attached file without changing the version. Hosts that cannot
/// return context from AfterTool defer the note to the following BeforeModel.
fn silent_read(host: &Host<'_>, id: &str, file: &str) -> serde_json::Value {
    let mut ev = host.request_for("after_tool", "shared");
    ev["replies"] = serde_json::json!({});
    ev["event"]["tool"] = serde_json::json!({
        "name": "read",
        "id": id,
        "writes": [],
        "reads": [host.scene.dir(host.dir).join(file)],
        "looks": [],
        "command": null,
        "ok": true,
        "background": false
    });
    ev
}

#[test]
fn inflight_versioned_note_reedit_updates_due_tree_so_failed_receipt_waits_for_confirm() {
    // Control: with no receipt in flight, editing f.txt to v2 updates due_tree to T2,
    // so BeforeModel waits during confirmWait=60 instead of delivering stale v1 as fresh.
    let (ctrl, _) = setup_v1_note("receipt-due-tree-ctrl", Some("60"), "k", "v1问题");
    let alpha_ctrl = alpha_for(&ctrl);
    alpha_ctrl.response(&silent_read(&alpha_ctrl, "r1", "f.txt"), true);
    alpha_ctrl.response(
        &silent_after_edit(&alpha_ctrl, "shared", "e2", "f.txt", "v2\n"),
        true,
    );
    let ctrl_bm = alpha_ctrl.response(&alpha_ctrl.request("before_model"), true);
    assert_eq!(
        ctrl_bm["reply"]["kind"], "nothing",
        "control must wait during confirmWait: {ctrl_bm}"
    );

    // Repro: BeforeModel #1 hands out v1 note (receipt R1 in flight, due_tree=T1).
    // While R1 is in flight, AfterTool edits f.txt -> v2 (T2 != T1), then R1 fails.
    // BeforeModel #2 must wait during confirmWait instead of delivering stale v1 as fresh.
    let (scene, v1) = setup_v1_note("receipt-due-tree-repro", Some("60"), "k", "v1问题");
    let alpha = alpha_for(&scene);
    alpha.response(&silent_read(&alpha, "r1", "f.txt"), true);
    let mut bm1 = Guard(alpha.start(&alpha.request("before_model")));
    let r1 = read_json(&mut bm1.0);
    assert_eq!(r1["ack"], true, "{r1}");
    assert!(
        r1["reply"]["text"].as_str().unwrap().contains("v1问题"),
        "{r1}"
    );

    alpha.response(
        &silent_after_edit(&alpha, "shared", "e2", "f.txt", "v2\n"),
        true,
    );
    assert_ne!(scene.version("a"), v1);
    assert_eq!(send_ack(&mut bm1.0, 1, false)["confirmed"], false);
    assert!(bm1.0.wait().unwrap().success());

    // A path-bound reminder is delivered only after the addressed file is
    // accessed again. The replacement must still be visible at that legal
    // boundary.
    alpha.response(&silent_read(&alpha, "r2", "f.txt"), true);
    let mut bm2 = Guard(alpha.start(&alpha.request("before_model")));
    let r2 = read_json(&mut bm2.0);
    if r2["ack"] == true {
        let _ = send_ack(&mut bm2.0, 1, false);
    }
    assert!(bm2.0.wait().unwrap().success());
    assert_eq!(
        r2["reply"]["kind"],
        "nothing",
        "stale v1 note bypassed confirmWait because due_tree was not updated while in flight: \
         reply={r2}, note={:?}",
        alpha.note_state("k")
    );
}

#[test]
fn replacing_inflight_plain_note_with_new_version_text_does_not_swallow_it() {
    // Control: premise-only confirmation (--version v2) keeps `due=["f.txt"]` and delivers.
    let (ctrl, _) = setup_v1_note("receipt-replace-plain-ctrl", None, "k", "同文提示");
    let alpha_ctrl = alpha_for(&ctrl);
    alpha_ctrl.response(&silent_read(&alpha_ctrl, "r1", "f.txt"), true);
    let mut c1 = Guard(alpha_ctrl.start(&alpha_ctrl.request("before_model")));
    assert_eq!(read_json(&mut c1.0)["ack"], true);
    alpha_ctrl.response(
        &silent_after_edit(&alpha_ctrl, "shared", "e2", "g.txt", "g2\n"),
        true,
    );
    let v2_ctrl = ctrl.version("a");
    tell(&ctrl, "a", &["--key", "k", "--version", &v2_ctrl]);
    assert_eq!(send_ack(&mut c1.0, 1, false)["confirmed"], false);
    assert!(c1.0.wait().unwrap().success());
    let mut c2 = Guard(alpha_ctrl.confirm_frame(&alpha_ctrl.request("before_model"), "同文提示"));
    assert!(c2.0.wait().unwrap().success());

    // Repro: teller replaces the in-flight note with new text for v2 after another tool call
    // moved `last_files` to g.txt. After R1 fails, BeforeModel must still deliver "v2新提示".
    let (scene, _) = setup_v1_note("receipt-replace-plain-repro", None, "k", "v1旧提示");
    let alpha = alpha_for(&scene);
    alpha.response(&silent_read(&alpha, "r1", "f.txt"), true);
    let mut bm1 = Guard(alpha.start(&alpha.request("before_model")));
    assert_eq!(read_json(&mut bm1.0)["ack"], true);

    alpha.response(
        &silent_after_edit(&alpha, "shared", "e2", "g.txt", "g2\n"),
        true,
    );
    let v2 = scene.version("a");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--path",
            "f.txt",
            "--version",
            &v2,
            "--to-responsible",
            "--text",
            "v2新提示",
        ],
    );
    assert_eq!(send_ack(&mut bm1.0, 1, false)["confirmed"], false);
    assert!(bm1.0.wait().unwrap().success());

    alpha.response(&silent_read(&alpha, "r2", "f.txt"), true);
    let mut bm2 = Guard(alpha.start(&alpha.request("before_model")));
    let r2 = read_json(&mut bm2.0);
    if r2["ack"] == true {
        let _ = send_ack(&mut bm2.0, 1, true);
    }
    assert!(bm2.0.wait().unwrap().success());
    assert!(
        r2["reply"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("v2新提示")),
        "replacement v2 plain note lost `due` and was swallowed before TurnEnd: \
         reply={r2}, note={:?}",
        alpha.note_state("k")
    );
}

#[test]
fn replacing_inflight_turn_end_todo_with_new_text_retries_on_turn_start() {
    // Control: premise-only confirmation while TurnEnd receipt is in flight keeps due_next_turn.
    let ctrl = Scene::new("receipt-replace-todo-ctrl", &["a"]);
    let alpha_ctrl = Host::new(&ctrl, "a", "alpha");
    alpha_ctrl.response(&alpha_ctrl.request("session_start"), true);
    alpha_ctrl.response(
        &silent_after_edit(&alpha_ctrl, "shared", "e1", "f.txt", "v1\n"),
        true,
    );
    let v1_ctrl = ctrl.version("a");
    tell(
        &ctrl,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--version",
            &v1_ctrl,
            "--to-responsible",
            "--text",
            "同文待办",
        ],
    );
    let mut ce = Guard(alpha_ctrl.start(&alpha_ctrl.request("turn_end")));
    assert_eq!(read_json(&mut ce.0)["ack"], true);
    alpha_ctrl.response(
        &silent_after_edit(&alpha_ctrl, "shared", "e2", "g.txt", "g2\n"),
        true,
    );
    let v2_ctrl = ctrl.version("a");
    tell(&ctrl, "a", &["--key", "t", "--version", &v2_ctrl]);
    assert_eq!(send_ack(&mut ce.0, 1, false)["confirmed"], false);
    assert!(ce.0.wait().unwrap().success());
    let mut cts = Guard(alpha_ctrl.confirm_frame(&alpha_ctrl.request("turn_start"), "同文待办"));
    assert!(cts.0.wait().unwrap().success());

    // Repro: replacing the in-flight TurnEnd todo with new text drops due_next_turn,
    // so TurnStart silently misses it after R1 fails.
    let scene = Scene::new("receipt-replace-todo-repro", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.response(&alpha.request("session_start"), true);
    alpha.response(
        &silent_after_edit(&alpha, "shared", "e1", "f.txt", "v1\n"),
        true,
    );
    let v1 = scene.version("a");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--version",
            &v1,
            "--to-responsible",
            "--text",
            "v1待办",
        ],
    );
    let mut end = Guard(alpha.start(&alpha.request("turn_end")));
    assert_eq!(read_json(&mut end.0)["ack"], true);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--version",
            &v1,
            "--to-responsible",
            "--text",
            "v2待办",
        ],
    );
    assert_eq!(send_ack(&mut end.0, 1, false)["confirmed"], false);
    assert!(end.0.wait().unwrap().success());

    let mut ts = Guard(alpha.start(&alpha.request("turn_start")));
    let r2 = read_json(&mut ts.0);
    if r2["ack"] == true {
        let _ = send_ack(&mut ts.0, 1, true);
    }
    assert!(ts.0.wait().unwrap().success());
    assert!(
        r2["reply"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("v2待办")),
        "replacing in-flight TurnEnd todo dropped due_next_turn so TurnStart missed it: \
         reply={r2}, note={:?}",
        alpha.note_state("t")
    );
}
