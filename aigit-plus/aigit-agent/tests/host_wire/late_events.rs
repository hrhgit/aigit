use super::*;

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
}

#[test]
fn attaching_a_session_invalidates_the_anonymous_receipt_only() {
    let scene = Scene::new("wire-attach", &["a"]);
    let host = Host::new(&scene, "a", "alpha");
    let mut start = host.request("session_start");
    start["event"]["session"] = Value::Null;
    assert_eq!(host.response(&start, true)["ack"], false);
    let path = scene.state_file("a");
    let mut state = scene.state("a");
    state["inbox"]["notes"] = json!([{
        "key": "work", "from": "aigit-agent", "todo": true,
        "to": {"mode": "ids", "ids": [""]},
        "text": "reach the owner", "since": 0
    }]);
    fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut anonymous = host.request("turn_end");
    anonymous["event"]["session"] = Value::Null;
    let mut old = host.start(&anonymous);
    let reply = receive(&mut old);
    assert_eq!(reply["ack"], true, "{reply}");

    // A hook without a reply channel supplies the first concrete session id.
    let mut attach = host.request("turn_start");
    attach["replies"] = json!({});
    assert_eq!(host.response(&attach, true)["ack"], false);
    assert_eq!(scene.state("a")["session"]["id"], "shared");
    assert_eq!(send_ack(&mut old, 1, true)["confirmed"], false);
    assert!(old.wait().unwrap().success());
    assert!(host.pending("work").is_some());
    let mut named = host.confirm_frame(&host.request("turn_end"), "reach the owner");
    assert!(named.wait().unwrap().success());
    assert!(host.pending("work").is_none());
}

#[test]
fn a_different_host_cannot_borrow_an_ended_session_id() {
    let scene = Scene::new("wire-reuse-ended", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    alpha.quiet("session_start");
    alpha.quiet("session_end");
    let ended = scene.state("a")["session"].clone();
    beta.response(&beta.request("turn_start"), false);
    assert_eq!(scene.state("a")["session"], ended);
    beta.quiet("session_start");
    assert_eq!(scene.state("a")["session"]["host"], "beta");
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
