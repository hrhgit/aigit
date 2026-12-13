//! End-to-end duplex lookup regression tests for v1 `host hook` (`lineage` and `wake_address`).

use super::{Host, Scene, receive, recorded, send_ack};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

const BOUND: Duration = Duration::from_secs(6);
const PROMPT: Duration = Duration::from_secs(3);

/// Kill an unfinished child on unwind so failed or red tests never leak processes.
struct Hook(Child);

impl Drop for Hook {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("host hook {} did not exit within {limit:?}", child.id());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn send_line(child: &mut Child, frame: &Value) {
    writeln!(child.stdin.as_mut().unwrap(), "{frame}").unwrap();
}

fn assert_no_lookup(host: &Host<'_>, req: &Value) -> Value {
    let resp = host.response(req, true);
    assert!(resp.get("lookup").is_none(), "unexpected lookup: {resp}");
    assert!(resp["reply"].is_object(), "missing reply: {resp}");
    resp
}

fn subagent_req(host: &Host<'_>, session: &str, subagent: Value, lookups: &[&str]) -> Value {
    let mut req = host.request("before_model");
    req["event"]["session"] = json!(session);
    req["event"]["subagent"] = subagent;
    if !lookups.is_empty() {
        req["lookups"] = json!(lookups);
    }
    req
}

fn wake_req(host: &Host<'_>, moment: &str, session: &str, lookups: &[&str]) -> Value {
    let mut req = host.request(moment);
    req["event"]["session"] = json!(session);
    req["wake_witness"] = json!({"kind": "deferred"});
    if !lookups.is_empty() {
        req["lookups"] = json!(lookups);
    }
    req
}

fn expect_lookup(child: &mut Child, kind: &str, prev: Option<Value>) -> Value {
    let frame = receive(child);
    assert_eq!(frame["version"], 1, "{frame}");
    assert_eq!(frame["ok"], true, "{frame}");
    assert_eq!(frame["lookup"], kind, "{frame}");
    assert!(frame.get("reply").is_none(), "{frame}");
    match prev {
        Some(want) => assert_eq!(frame.get("previous"), Some(&want), "{frame}"),
        None => assert!(frame.get("previous").is_none(), "{frame}"),
    }
    frame
}

fn finish_lookup(child: &mut Child, kind: &str, result: Value) -> Value {
    send_line(
        child,
        &json!({"version": 1, "lookup": kind, "result": result}),
    );
    let reply = receive(child);
    assert_eq!(reply["version"], 1, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply.get("lookup").is_none(), "{reply}");
    assert!(reply["reply"].is_object(), "{reply}");
    if reply["ack"] == false {
        assert!(wait_exit(child, BOUND).success());
    }
    reply
}

fn switch_while_held(held: &mut Child, host: &Host<'_>, session: &str) {
    let mut req = host.request("session_start");
    req["event"]["session"] = json!(session);
    req["wake_witness"] = json!({"kind": "keep"});
    req["replies"] = json!({});
    let started = Instant::now();
    let mut sw = Hook(host.start(&req));
    drop(sw.0.stdin.take());
    assert!(
        wait_exit(&mut sw.0, PROMPT).success(),
        "session switch deadlocked while lookup was held"
    );
    assert!(
        started.elapsed() < PROMPT,
        "elapsed={:?}",
        started.elapsed()
    );
    let resp = receive(&mut sw.0);
    assert_eq!(resp["ok"], true, "{resp}");
    assert_eq!(resp["ack"], false, "{resp}");
    assert!(
        held.try_wait().unwrap().is_none(),
        "held lookup exited early"
    );
}

#[test]
fn rejects_unnegotiated_deferred_and_only_queries_when_warranted() {
    let scene = Scene::new("wire-lookup-gate", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");

    for lookups in [None, Some(json!([])), Some(json!(["lineage"]))] {
        let mut req = wake_req(&alpha, "session_start", "shared", &[]);
        if let Some(arr) = lookups {
            req["lookups"] = arr;
        }
        alpha.response(&req, false);
    }
    assert!(!scene.state_file("a").exists());

    alpha.quiet("session_start");
    let mut keep = alpha.request("turn_start");
    keep["lookups"] = json!(["lineage", "wake_address"]);
    keep["wake_witness"] = json!({"kind": "keep"});
    assert_no_lookup(&alpha, &keep);

    let mut addr = alpha.request("turn_start");
    addr["lookups"] = json!(["lineage", "wake_address"]);
    addr["wake_witness"] = json!({"kind": "address", "address": "endpoint/direct"});
    assert_no_lookup(&alpha, &addr);
    assert_eq!(scene.state("a")["session"]["wake_to"], "endpoint/direct");

    // Subagent with only `wake_address` negotiated + `deferred` triggers neither lookup.
    let mut sub_no_lin = subagent_req(
        &alpha,
        "shared",
        json!({"id": "sub-raw"}),
        &["wake_address"],
    );
    sub_no_lin["wake_witness"] = json!({"kind": "deferred"});
    assert_no_lookup(&alpha, &sub_no_lin);
    assert_eq!(
        scene.state("a")["session"]["agents"]["sub-raw"]["lineage_unknown"],
        true
    );

    // Anonymous subagent, short-circuit before_tool, and foreign host never query.
    assert_no_lookup(
        &alpha,
        &subagent_req(&alpha, "shared", json!({"kind": "worker"}), &["lineage"]),
    );
    let mut fast = wake_req(
        &alpha,
        "before_tool",
        "shared",
        &["lineage", "wake_address"],
    );
    fast["replies"] = json!({});
    fast["foreground_hold"] = json!(false);
    fast["event"]["tool"] =
        json!({"name": "read", "id": "r1", "writes": [], "ok": null, "background": false});
    assert_no_lookup(&alpha, &fast);
    beta.response(
        &wake_req(&beta, "turn_start", "shared", &["lineage", "wake_address"]),
        false,
    );

    // SessionEnd and late post-end events never query either.
    assert_no_lookup(
        &alpha,
        &wake_req(
            &alpha,
            "session_end",
            "shared",
            &["lineage", "wake_address"],
        ),
    );
    assert!(scene.state("a")["session"]["ended"].is_u64());
    let mut late = wake_req(&alpha, "after_tool", "shared", &["lineage", "wake_address"]);
    late["event"]["subagent"] = json!({"id": "sub-after-end"});
    late["event"]["tool"] =
        json!({"name": "read", "id": "r2", "writes": [], "ok": true, "background": false});
    assert_eq!(assert_no_lookup(&alpha, &late)["reply"]["kind"], "nothing");
    assert!(
        scene.state("a")["session"]["agents"]
            .get("sub-after-end")
            .is_none()
    );
}

#[test]
fn lineage_lookup_skips_known_and_cached_and_resolves_parent_root_and_null() {
    let scene = Scene::new("wire-lookup-lineage", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.quiet("session_start");

    // Inline root / parent already known: must not query.
    assert_no_lookup(
        &alpha,
        &subagent_req(
            &alpha,
            "shared",
            json!({"id": "lead", "parent_is_root": true}),
            &["lineage"],
        ),
    );
    assert_no_lookup(
        &alpha,
        &subagent_req(
            &alpha,
            "shared",
            json!({"id": "known", "parent": "lead"}),
            &["lineage"],
        ),
    );
    assert_eq!(
        scene.state("a")["session"]["agents"]["known"]["parent"],
        "lead"
    );

    for (id, result, want_parent, want_unknown) in [
        ("lazy-child", json!({"parent": "lead"}), "lead", false),
        ("lazy-root", json!({"parent_is_root": true}), "", false),
        ("lazy-null", Value::Null, "", true),
    ] {
        let req = subagent_req(&alpha, "shared", json!({"id": id}), &["lineage"]);
        let mut child = Hook(alpha.start(&req));
        expect_lookup(&mut child.0, "lineage", None);
        finish_lookup(&mut child.0, "lineage", result);
        let entry = &scene.state("a")["session"]["agents"][id];
        assert_eq!(entry["parent"], want_parent, "{entry}");
        assert_eq!(entry["lineage_unknown"] == true, want_unknown, "{entry}");
        // Cached in session.agents: subsequent hook without parent must not query again.
        assert_no_lookup(&alpha, &req);
    }
}

#[test]
fn wake_address_lookup_passes_previous_allows_null_and_preserves_ack_and_wake() {
    let scene = Scene::new("wire-lookup-wake", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");

    let mut s1 = Hook(alpha.start(&wake_req(&alpha, "session_start", "s1", &["wake_address"])));
    expect_lookup(&mut s1.0, "wake_address", Some(Value::Null));
    assert_eq!(
        finish_lookup(&mut s1.0, "wake_address", json!("endpoint/v1"))["ack"],
        false
    );
    assert_eq!(scene.state("a")["session"]["wake_to"], "endpoint/v1");

    // Explicit null means unknown and preserves the previously recorded address.
    let mut keep = Hook(alpha.start(&wake_req(&alpha, "turn_start", "s1", &["wake_address"])));
    expect_lookup(&mut keep.0, "wake_address", Some(json!("endpoint/v1")));
    finish_lookup(&mut keep.0, "wake_address", Value::Null);
    assert_eq!(scene.state("a")["session"]["wake_to"], "endpoint/v1");

    // Final reply + ack confirmation remain intact after an intermediate lookup.
    alpha.send("after lookup todo");
    let mut end = Hook(alpha.start(&wake_req(&alpha, "turn_end", "s1", &["wake_address"])));
    expect_lookup(&mut end.0, "wake_address", Some(json!("endpoint/v1")));
    let msg = finish_lookup(&mut end.0, "wake_address", json!("endpoint/v2"));
    assert_eq!(msg["ack"], true, "{msg}");
    assert_eq!(msg["reply"]["kind"], "continue", "{msg}");
    assert!(
        msg["reply"]["reason"]
            .as_str()
            .unwrap()
            .contains("after lookup todo")
    );
    assert_eq!(send_ack(&mut end.0, 1, true)["confirmed"], true);
    assert!(wait_exit(&mut end.0, BOUND).success());
    assert!(alpha.pending().is_none());
    assert_eq!(scene.state("a")["session"]["wake_to"], "endpoint/v2");

    // Idle reverse wake delivers to the deferred-resolved address.
    let mut idle_end = alpha.request("turn_end");
    idle_end["event"]["session"] = json!("s1");
    assert_eq!(alpha.response(&idle_end, true)["ack"], false);
    alpha.reply("", "delivered");
    alpha.send("wake resolved");
    assert!(alpha.pending().is_none());
    assert_eq!(recorded(&alpha.program, 0)["address"], "endpoint/v2");
}

#[test]
fn held_lookup_does_not_deadlock_session_switch_or_pollute_new_session() {
    let scene = Scene::new("wire-lookup-switch", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");

    let mut s1 = alpha.request("session_start");
    s1["event"]["session"] = json!("s1");
    s1["wake_witness"] = json!({"kind": "keep"});
    assert_eq!(alpha.response(&s1, true)["ack"], false);

    // Hold wake_address lookup open while same host switches to s2 with null wake_to.
    let mut held_wake = Hook(alpha.start(&wake_req(&alpha, "turn_start", "s1", &["wake_address"])));
    expect_lookup(&mut held_wake.0, "wake_address", Some(Value::Null));
    switch_while_held(&mut held_wake.0, &alpha, "s2");
    let r = finish_lookup(&mut held_wake.0, "wake_address", json!("endpoint/stale-s1"));
    assert_eq!(r["reply"]["kind"], "nothing", "{r}");
    assert_eq!(r["ack"], false, "{r}");
    let st = scene.state("a");
    assert_eq!(st["session"]["id"], "s2", "{st}");
    assert!(
        st["session"]["wake_to"].is_null(),
        "stale address polluted s2: {st}"
    );

    // Hold lineage lookup open while another host switches to s3.
    let sub = subagent_req(&alpha, "s2", json!({"id": "stale-sub"}), &["lineage"]);
    let mut held_lin = Hook(alpha.start(&sub));
    expect_lookup(&mut held_lin.0, "lineage", None);
    switch_while_held(&mut held_lin.0, &beta, "s3");
    let r = finish_lookup(&mut held_lin.0, "lineage", json!({"parent_is_root": true}));
    assert_eq!(r["reply"]["kind"], "nothing", "{r}");
    let st = scene.state("a");
    assert_eq!(st["session"]["host"], "beta", "{st}");
    assert_eq!(st["session"]["id"], "s3", "{st}");
    assert!(st["session"]["agents"].get("stale-sub").is_none(), "{st}");
}

#[test]
fn lookup_rejects_wrong_kind_missing_result_and_bad_version() {
    let scene = Scene::new("wire-lookup-reject", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.quiet("session_start");

    let reject = |req: &Value, kind: &str, prev: Option<Value>, reply: Value| {
        let mut child = Hook(alpha.start(req));
        expect_lookup(&mut child.0, kind, prev);
        send_line(&mut child.0, &reply);
        let err = receive(&mut child.0);
        assert_eq!(err["version"], 1, "{err}");
        assert_eq!(err["ok"], false, "{err}");
        assert!(!wait_exit(&mut child.0, BOUND).success());
    };

    let lin_req = subagent_req(&alpha, "shared", json!({"id": "bad-sub"}), &["lineage"]);
    for bad in [
        json!({"version": 1, "lookup": "wake_address", "result": null}),
        json!({"version": 1, "lookup": "lineage"}),
        json!({"version": 2, "lookup": "lineage", "result": {"parent_is_root": true}}),
    ] {
        reject(&lin_req, "lineage", None, bad);
    }
    assert!(
        scene.state("a")["session"]["agents"]
            .get("bad-sub")
            .is_none()
    );

    let wake_q = wake_req(&alpha, "turn_start", "shared", &["wake_address"]);
    for bad in [
        json!({"version": 1, "lookup": "lineage", "result": null}),
        json!({"version": 1, "lookup": "wake_address"}),
        json!({"version": 2, "lookup": "wake_address", "result": "endpoint/bad"}),
    ] {
        reject(&wake_q, "wake_address", Some(json!("endpoint/alpha")), bad);
    }
    assert_eq!(scene.state("a")["session"]["wake_to"], "endpoint/alpha");
}

#[test]
fn registration_change_during_lookup_invalidates_the_answer() {
    let scene = Scene::new("wire-lookup-replacement", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let req = wake_req(&alpha, "session_start", "s1", &["wake_address"]);
    let mut held = Hook(alpha.start(&req));
    expect_lookup(&mut held.0, "wake_address", Some(Value::Null));
    let replacement = super::adapter(&scene.root, "replacement");
    scene.config("aigit-agent.host.alpha.path", replacement.to_str().unwrap());
    send_line(
        &mut held.0,
        &json!({"version":1,"lookup":"wake_address","result":"old-endpoint"}),
    );
    let reply = receive(&mut held.0);
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(!wait_exit(&mut held.0, BOUND).success());
    assert!(scene.state("a")["session"]["wake_to"].is_null());
}
