//! Real-process duplex lookup regressions for v1 `host hook` (`lineage` and `wake_address`).

use super::{Host, Scene, receive, recorded, send_ack};
use serde_json::{Value, json};
use std::io::Write;
use std::process::Child;
use std::time::{Duration, Instant};

const LIN: &[&str] = &["lineage"];
const WAKE: &[&str] = &["wake_address"];
const BOTH: &[&str] = &["lineage", "wake_address"];

struct Hook(Child, &'static str);

impl Drop for Hook {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Hook {
    fn open(host: &Host<'_>, req: &Value, kind: &'static str, prev: Option<Value>) -> Self {
        let mut h = Self(host.start(req), kind);
        let f = receive(&mut h.0);
        assert!(f["version"] == 1 && f["ok"] == true, "{f}");
        assert!(f["lookup"] == kind && f.get("reply").is_none(), "{f}");
        assert_eq!(f.get("previous"), prev.as_ref(), "{f}");
        h
    }
    fn lin(host: &Host<'_>, req: &Value) -> Self {
        Self::open(host, req, "lineage", None)
    }
    fn wake(host: &Host<'_>, req: &Value, prev: Option<&str>) -> Self {
        Self::open(host, req, "wake_address", Some(json!(prev)))
    }
    fn wait_ok(&mut self, secs: u64) -> bool {
        let limit = Duration::from_secs(secs);
        let start = Instant::now();
        loop {
            if let Some(st) = self.0.try_wait().unwrap() {
                return st.success();
            }
            assert!(start.elapsed() <= limit, "host hook timed out ({limit:?})");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn reply(&mut self, result: Value) -> Value {
        let msg = json!({"version": 1, "lookup": self.1, "result": result});
        writeln!(self.0.stdin.as_mut().unwrap(), "{msg}").unwrap();
        let r = receive(&mut self.0);
        assert!(r["version"] == 1 && r["ok"] == true, "{r}");
        assert!(r.get("lookup").is_none() && r["reply"].is_object(), "{r}");
        if r["ack"] == false {
            assert!(self.wait_ok(6));
        }
        r
    }
    fn reject(&mut self, bad: Value) {
        writeln!(self.0.stdin.as_mut().unwrap(), "{bad}").unwrap();
        let err = receive(&mut self.0);
        assert!(err["version"] == 1 && err["ok"] == false, "{err}");
        assert!(!self.wait_ok(6));
    }
    fn switch_dir(&mut self, host: &Host<'_>, sid: &str) {
        let mut req = host.request("session_start");
        req["event"]["session"] = json!(sid);
        req["wake_witness"] = json!({"kind": "keep"});
        req["replies"] = json!({});
        let t = Instant::now();
        let mut sw = Self(host.start(&req), "");
        drop(sw.0.stdin.take());
        assert!(sw.wait_ok(3) && t.elapsed() < Duration::from_secs(3));
        assert_eq!(receive(&mut sw.0)["ok"], true);
        assert!(self.0.try_wait().unwrap().is_none(), "held exited early");
    }
}

fn sess(scene: &Scene) -> Value {
    scene.state("a")["session"].clone()
}

fn no_lookup(host: &Host<'_>, req: &Value) -> Value {
    let r = host.response(req, true);
    assert!(r.get("lookup").is_none() && r["reply"].is_object(), "{r}");
    r
}

fn sub_req(host: &Host<'_>, sub: Value, lookups: &[&str]) -> Value {
    let mut req = host.request("before_model");
    req["event"]["subagent"] = sub;
    req["lookups"] = json!(lookups);
    req
}

fn wake_req(host: &Host<'_>, moment: &str, lookups: Option<&[&str]>) -> Value {
    let mut req = host.request(moment);
    req["wake_witness"] = json!({"kind": "deferred"});
    if let Some(arr) = lookups {
        req["lookups"] = json!(arr);
    }
    req
}

#[test]
fn rejects_unnegotiated_deferred_and_only_queries_when_warranted() {
    let scene = Scene::new("wire-lookup-gate", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    for lookups in [None, Some(&[][..]), Some(LIN)] {
        alpha.response(&wake_req(&alpha, "session_start", lookups), false);
    }
    assert!(!scene.state_file("a").exists());

    alpha.quiet("session_start");
    let keep = json!({"kind": "keep"});
    let direct = json!({"kind": "address", "address": "ep/direct"});
    for (witness, want) in [(keep, "endpoint/alpha"), (direct, "ep/direct")] {
        let mut req = alpha.request("turn_start");
        req["lookups"] = json!(BOTH);
        req["wake_witness"] = witness;
        no_lookup(&alpha, &req);
        assert_eq!(sess(&scene)["wake_to"], want);
    }
    // Subagent without `lineage` + `deferred` triggers neither; anon/fast/foreign/end never query.
    let mut sub_raw = sub_req(&alpha, json!({"id": "sub-raw"}), WAKE);
    sub_raw["wake_witness"] = json!({"kind": "deferred"});
    no_lookup(&alpha, &sub_raw);
    assert_eq!(sess(&scene)["agents"]["sub-raw"]["lineage_unknown"], true);
    no_lookup(&alpha, &sub_req(&alpha, json!({"kind": "worker"}), LIN));
    let read = json!({"name": "read", "id": "r1", "writes": [], "background": false});
    let mut fast = wake_req(&alpha, "before_tool", Some(BOTH));
    fast["replies"] = json!({});
    fast["event"]["tool"] = read.clone();
    no_lookup(&alpha, &fast);
    beta.response(&wake_req(&beta, "turn_start", Some(BOTH)), false);
    no_lookup(&alpha, &wake_req(&alpha, "session_end", Some(BOTH)));
    assert!(sess(&scene)["ended"].is_u64());
    let mut late = wake_req(&alpha, "after_tool", Some(BOTH));
    late["event"]["subagent"] = json!({"id": "sub-late"});
    late["event"]["tool"] = read;
    assert_eq!(no_lookup(&alpha, &late)["reply"]["kind"], "nothing");
    assert!(sess(&scene)["agents"].get("sub-late").is_none());
}

#[test]
fn lineage_lookup_skips_known_and_cached_and_resolves_parent_root_and_null() {
    let scene = Scene::new("wire-lookup-lineage", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.quiet("session_start");
    let lead = sub_req(&alpha, json!({"id": "lead", "parent_is_root": true}), LIN);
    let known = sub_req(&alpha, json!({"id": "known", "parent": "lead"}), LIN);
    no_lookup(&alpha, &lead);
    no_lookup(&alpha, &known);
    assert_eq!(sess(&scene)["agents"]["known"]["parent"], "lead");

    for (id, result, parent, unknown) in [
        ("lazy-child", json!({"parent": "lead"}), "lead", false),
        ("lazy-root", json!({"parent_is_root": true}), "", false),
        ("lazy-null", Value::Null, "", true),
    ] {
        let req = sub_req(&alpha, json!({"id": id}), LIN);
        Hook::lin(&alpha, &req).reply(result);
        let e = &sess(&scene)["agents"][id];
        assert_eq!(e["parent"], parent, "{e}");
        assert_eq!(e["lineage_unknown"] == true, unknown, "{e}");
        no_lookup(&alpha, &req);
    }
}

#[test]
fn wake_address_lookup_passes_previous_allows_null_and_preserves_ack_and_wake() {
    let scene = Scene::new("wire-lookup-wake", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let start = wake_req(&alpha, "session_start", Some(WAKE));
    let r1 = Hook::wake(&alpha, &start, None).reply(json!("ep/v1"));
    assert_eq!(r1["ack"], false, "{r1}");
    assert_eq!(sess(&scene)["wake_to"], "ep/v1");

    let turn = wake_req(&alpha, "turn_start", Some(WAKE));
    Hook::wake(&alpha, &turn, Some("ep/v1")).reply(Value::Null);
    assert_eq!(sess(&scene)["wake_to"], "ep/v1");

    alpha.send("work", "after lookup todo");
    let end_req = wake_req(&alpha, "turn_end", Some(WAKE));
    let mut end = Hook::wake(&alpha, &end_req, Some("ep/v1"));
    let msg = end.reply(json!("ep/v2"));
    assert_eq!(msg["ack"], true, "{msg}");
    assert_eq!(msg["reply"]["kind"], "continue", "{msg}");
    let reason = msg["reply"]["reason"].as_str().unwrap();
    assert!(reason.contains("after lookup todo"), "{msg}");
    assert_eq!(send_ack(&mut end.0, 1, true)["confirmed"], true);
    assert!(end.wait_ok(6));
    assert!(alpha.pending("work").is_none() && sess(&scene)["wake_to"] == "ep/v2");

    alpha.quiet("turn_end");
    alpha.reply("", "delivered");
    alpha.send("work", "wake resolved");
    assert!(alpha.pending("work").is_none());
    assert_eq!(recorded(&alpha.program, 0)["address"], "ep/v2");
}

#[test]
fn held_lookup_does_not_deadlock_session_switch_or_pollute_new_session() {
    let scene = Scene::new("wire-lookup-switch", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    let mut s1 = alpha.request("session_start");
    s1["wake_witness"] = json!({"kind": "keep"});
    assert_eq!(alpha.response(&s1, true)["ack"], false);

    let wake_q = wake_req(&alpha, "turn_start", Some(WAKE));
    let mut held_w = Hook::wake(&alpha, &wake_q, None);
    held_w.switch_dir(&alpha, "s2");
    assert_eq!(held_w.reply(json!("ep/stale"))["reply"]["kind"], "nothing");
    let st = sess(&scene);
    assert!(st["id"] == "s2" && st["wake_to"].is_null(), "{st}");

    let mut sub = sub_req(&alpha, json!({"id": "stale-sub"}), LIN);
    sub["event"]["session"] = json!("s2");
    let mut held_l = Hook::lin(&alpha, &sub);
    held_l.switch_dir(&beta, "s3");
    let root = json!({"parent_is_root": true});
    assert_eq!(held_l.reply(root)["reply"]["kind"], "nothing");
    let st = sess(&scene);
    assert!(st["host"] == "beta" && st["id"] == "s3", "{st}");
    assert!(st["agents"].get("stale-sub").is_none(), "{st}");
}

#[test]
fn lookup_rejects_wrong_kind_missing_result_and_bad_version() {
    let scene = Scene::new("wire-lookup-reject", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.quiet("session_start");
    let lin_req = sub_req(&alpha, json!({"id": "bad-sub"}), LIN);
    for bad in [
        json!({"version": 1, "lookup": "wake_address", "result": null}),
        json!({"version": 1, "lookup": "lineage"}),
        json!({"version": 2, "lookup": "lineage", "result": {"parent_is_root": true}}),
    ] {
        Hook::lin(&alpha, &lin_req).reject(bad);
    }
    assert!(sess(&scene)["agents"].get("bad-sub").is_none());

    let wake_q = wake_req(&alpha, "turn_start", Some(WAKE));
    for bad in [
        json!({"version": 1, "lookup": "lineage", "result": null}),
        json!({"version": 1, "lookup": "wake_address"}),
        json!({"version": 2, "lookup": "wake_address", "result": "ep/bad"}),
    ] {
        Hook::wake(&alpha, &wake_q, Some("endpoint/alpha")).reject(bad);
    }
    assert_eq!(sess(&scene)["wake_to"], "endpoint/alpha");
}

#[test]
fn registration_change_during_lookup_invalidates_the_answer() {
    let scene = Scene::new("wire-lookup-replacement", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let req = wake_req(&alpha, "session_start", Some(WAKE));
    let mut held = Hook::wake(&alpha, &req, None);
    let replacement = super::adapter(&scene.root, "replacement");
    scene.config("aigit-agent.host.alpha.path", replacement.to_str().unwrap());
    held.reject(json!({"version":1,"lookup":"wake_address","result":"old-endpoint"}));
    assert!(sess(&scene)["wake_to"].is_null());
}
