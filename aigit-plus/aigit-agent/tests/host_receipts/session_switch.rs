//! Reproducers for session/host switch duplicate versions & resurrected landings,
//! and external v1 SessionStart ownership bypasses (`session: null` and old
//! session subagent).

use super::{Guard, silent_after_edit};
use crate::common::Scene;
use crate::wire::{Host, read_json, send_ack};
use serde_json::{Value, json};
use std::fs;

#[test]
fn host_or_session_switch_without_edits_must_not_mint_duplicate_version_or_land_canceled_change() {
    let scene = Scene::new("receipt-switch-canceled", &["a"]);
    scene.pre_land("cat > /dev/null; exit 0");
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");

    alpha.response(&alpha.request_for("session_start", "s1"), true);
    alpha.response(
        &silent_after_edit(&alpha, "s1", "e1", "f.txt", "do not land\n"),
        true,
    );
    assert_eq!(scene.status("a")["status"]["versions"], 1);

    // Enqueue v1 and manually cancel it before landing.
    let enq = scene.aigit_quiet(&scene.dir("a"), &["land", "--no-wait"]);
    let id = enq["entry"]["entry"]
        .as_i64()
        .expect("queued entry id")
        .to_string();
    let canceled = scene.aigit_quiet(&scene.repo, &["queue", "cancel", &id]);
    assert_eq!(canceled["state"], "canceled", "{canceled}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Control: same session s1 ending its turn with zero edits must NOT mint v2 or land.
    let ctrl_end = alpha.response(&alpha.request_for("turn_end", "s1"), true);
    assert_eq!(ctrl_end["ack"], false, "{ctrl_end}");
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Repro: switch to host beta (same session id "s1") with zero edits and end turn.
    beta.response(&beta.request_for("session_start", "s1"), true);
    let next_end = beta.response(&beta.request_for("turn_end", "s1"), true);
    assert_eq!(next_end["ack"], false, "{next_end}");
    scene.settle();

    assert_eq!(
        scene.queue().len(),
        1,
        "host switch without edits created a duplicate queue entry and resurrected canceled change: \
         queue={:?}, on_main={:?}",
        scene.queue(),
        scene.on_main("f.txt")
    );
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n"),
        "manually canceled change was landed onto main after host switch with zero edits"
    );
}

#[test]
fn session_switch_without_edits_must_not_mint_duplicate_version_or_rerun_rejected_landing() {
    let scene = Scene::new("receipt-switch-rejected", &["a"]);
    let counter = scene.root.join("pre-land-count");
    scene.pre_land(&format!(
        "echo x >> '{}'; echo 'checks failed' >&2; exit 1",
        counter.display()
    ));
    let alpha = Host::new(&scene, "a", "alpha");

    alpha.response(&alpha.request_for("session_start", "s1"), true);
    alpha.response(
        &silent_after_edit(&alpha, "s1", "e1", "f.txt", "broken\n"),
        true,
    );
    let mut end1 = Guard(alpha.start(&alpha.request_for("turn_end", "s1")));
    assert_eq!(read_json(&mut end1.0)["ack"], true);
    assert_eq!(send_ack(&mut end1.0, 1, true)["confirmed"], true);
    assert!(end1.0.wait().unwrap().success());
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);

    // Control: retrying TurnEnd in same session s1 with zero edits does not mint v2 or re-enqueue.
    let retry = alpha.response(&alpha.request_for("turn_end", "s1"), true);
    assert_eq!(retry["ack"], false, "{retry}");
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);

    // Repro: switching to session s2 with zero edits and running TurnEnd must not mint v2
    // or enqueue a duplicate rejected landing.
    let mut start2 = Guard(alpha.start(&alpha.request_for("session_start", "s2")));
    let s2_msg = read_json(&mut start2.0);
    if s2_msg["ack"] == true {
        assert_eq!(send_ack(&mut start2.0, 1, true)["confirmed"], true);
    }
    assert!(start2.0.wait().unwrap().success());

    let mut end2 = Guard(alpha.start(&alpha.request_for("turn_end", "s2")));
    let r2 = read_json(&mut end2.0);
    if r2["ack"] == true {
        let _ = send_ack(&mut end2.0, 1, true);
    }
    assert!(end2.0.wait().unwrap().success());
    scene.settle();

    assert_eq!(
        scene.status("a")["status"]["versions"],
        1,
        "session switch without edits minted duplicate version: queue={:?}",
        scene.queue()
    );
    assert_eq!(
        scene.queue().len(),
        1,
        "session switch without edits enqueued duplicate landing: queue={:?}",
        scene.queue()
    );
}

#[test]
fn external_null_session_start_cannot_steal_active_sessions_todo() {
    let scene = Scene::new("receipt-null-session-start", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");

    alpha.response(&alpha.request_for("session_start", "s1"), true);
    alpha.send("work", "s1专属待办");
    let mut end_no_reply = alpha.request_for("turn_end", "s1");
    end_no_reply["replies"] = json!({});
    alpha.response(&end_no_reply, true);

    // Control: null-session TurnStart on same host and null-session SessionStart on foreign host
    // are both rejected.
    let mut null_ts = alpha.request("turn_start");
    null_ts["event"]["session"] = Value::Null;
    alpha.response(&null_ts, false);
    let mut foreign_null_start = beta.request("session_start");
    foreign_null_start["event"]["session"] = Value::Null;
    beta.response(&foreign_null_start, false);

    // Repro: same host sending SessionStart with session=null must be rejected, not steal &
    // finish active session s1's due_next_turn todo.
    let mut null_start = alpha.request("session_start");
    null_start["event"]["session"] = Value::Null;
    let mut c_null = Guard(alpha.start(&null_start));
    let null_msg = read_json(&mut c_null.0);
    if null_msg["ok"] == true && null_msg["ack"] == true {
        let _ = send_ack(&mut c_null.0, 1, true);
    }
    let _ = c_null.0.wait().unwrap();
    assert_eq!(
        null_msg["ok"],
        false,
        "null-session SessionStart on active host must be rejected instead of stealing s1's todo: \
         reply={null_msg}, pending={:?}",
        alpha.pending("work")
    );
    assert!(
        alpha.pending("work").is_some(),
        "s1's todo was silently swallowed by null-session SessionStart"
    );
}

#[test]
fn late_subagent_session_start_from_old_session_cannot_pollute_or_clear_idle() {
    let scene = Scene::new("receipt-old-sub-start", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");

    alpha.response(&alpha.request_for("session_start", "s1"), true);
    alpha.response(&alpha.request_for("session_start", "s2"), true);
    alpha.response(&alpha.request_for("turn_end", "s2"), true);
    assert!(!scene.agent_status("a")["idle"].is_null());

    // Control: late subagent turn_start from old session s1 is rejected and keeps s2 Idle.
    let mut old_sub_ts = alpha.request_for("turn_start", "s1");
    old_sub_ts["event"]["subagent"] =
        json!({"id": "old-sub-ts", "kind": "worker", "parent_is_root": true});
    alpha.response(&old_sub_ts, false);
    assert!(
        scene.state("a")["session"]["agents"]
            .get("old-sub-ts")
            .is_none()
    );
    assert!(!scene.agent_status("a")["idle"].is_null());

    // Repro: late subagent SessionStart from old session s1 must also be rejected, not register
    // under s2 or clear s2's Idle state (which prevents reverse wake).
    let mut old_sub_start = alpha.request_for("session_start", "s1");
    old_sub_start["event"]["subagent"] =
        json!({"id": "old-sub", "kind": "worker", "parent_is_root": true});
    let mut c_sub = Guard(alpha.start(&old_sub_start));
    let sub_msg = read_json(&mut c_sub.0);
    let _ = c_sub.0.wait().unwrap();
    assert_eq!(
        sub_msg["ok"],
        false,
        "late subagent SessionStart from old session s1 must be rejected: reply={sub_msg}, session={}",
        scene.state("a")["session"]
    );
    assert!(
        scene.state("a")["session"]["agents"]
            .get("old-sub")
            .is_none(),
        "old subagent polluted s2's agent registry"
    );
    assert!(
        !scene.agent_status("a")["idle"].is_null(),
        "old subagent SessionStart cleared s2's Idle state"
    );
}
