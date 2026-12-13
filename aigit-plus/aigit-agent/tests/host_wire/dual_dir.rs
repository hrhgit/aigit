//! Dual-workdir, same-session external host v1 wire black-box tests
//! (`docs/plan-local/extensions.md` item 3): paused forward receipts, delayed
//! duplex lookups (`wake_address` / `lineage`), peer publish/delivery isolation,
//! and cross-directory stale receipt rejection over real OS pipes and state files.

use super::{Host, Scene, receive, recorded, send_ack};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::Child;
use std::time::{Duration, Instant};

const PROMPT_BOUND: Duration = Duration::from_secs(4);
const WAKE_LOOKUPS: &[&str] = &["wake_address"];
const LINEAGE_LOOKUPS: &[&str] = &["lineage"];

struct WirePipe(Child);

impl Drop for WirePipe {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl WirePipe {
    fn start(host: &Host<'_>, req: &Value) -> Self {
        Self(host.start(req))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn read(&mut self) -> Value {
        receive(&mut self.0)
    }

    fn send_line(&mut self, msg: &Value) {
        let stdin = self.0.stdin.as_mut().expect("pipe stdin open");
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    fn confirm(&mut self, written: bool) -> Value {
        send_ack(&mut self.0, 1, written)
    }

    fn is_waiting(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    fn wait_exit(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.success();
            }
            if start.elapsed() > limit {
                let _ = self.0.kill();
                let _ = self.0.wait();
                panic!(
                    "host hook process {} did not exit within {limit:?}",
                    self.0.id()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn start_dual<'a>(scene: &'a Scene) -> (Host<'a>, Host<'a>) {
    let a = Host::new(scene, "a", "alpha");
    let b = Host::new(scene, "b", "beta");
    a.quiet("session_start");
    b.quiet("session_start");
    assert_ne!(scene.state_file("a"), scene.state_file("b"));
    assert_session(&a, "shared", "endpoint/alpha");
    assert_session(&b, "shared", "endpoint/beta");
    (a, b)
}

fn assert_session(host: &Host<'_>, session: &str, wake_to: &str) {
    let st = host.scene.state(host.dir);
    let expected_dir = host
        .scene
        .git(&host.scene.dir(host.dir), &["rev-parse", "--show-toplevel"]);
    assert_eq!(st["dir"], expected_dir, "{st}");
    assert_eq!(st["session"]["host"], host.id, "{st}");
    assert_eq!(st["session"]["id"], session, "{st}");
    assert_eq!(st["session"]["wake_to"], wake_to, "{st}");
    assert_eq!(
        st["session"]["binding"]["program"],
        host.program.to_str().unwrap(),
        "{st}"
    );
    assert!(st["session"]["ended"].is_null(), "{st}");
}

fn publish_file(host: &Host<'_>, rel: &str, content: &str, tool_id: &str) -> String {
    let path = host.scene.write(host.dir, rel, content);
    let mut after = host.request("after_tool");
    after["event"]["tool"] = json!({
        "name": "edit",
        "id": tool_id,
        "writes": [path],
        "ok": true,
        "background": false
    });
    let mut pipe = WirePipe::start(host, &after);
    let resp = pipe.read();
    assert_eq!(resp["version"], 1, "{resp}");
    assert_eq!(resp["ok"], true, "{resp}");
    assert_eq!(resp["ack"], false, "{resp}");
    assert!(pipe.wait_exit(PROMPT_BOUND));

    let status = host.scene.status(host.dir);
    let ver = status["status"]["version"]["commit"]
        .as_str()
        .unwrap_or_else(|| panic!("expected published version for {}: {status}", host.dir))
        .to_string();
    assert_eq!(
        status["status"]["version"]["who"]["agent"],
        format!("{}/shared", host.id),
        "{status}"
    );
    assert_eq!(
        host.scene.state(host.dir)["repo"]["version"],
        ver,
        "dir state must record published version"
    );
    let blob = host
        .scene
        .git(&host.scene.repo, &["show", &format!("{ver}:{rel}")]);
    assert_eq!(blob, content.trim());
    ver
}

fn assert_continue_reply(msg: &Value, want: &str, forbid: &str) {
    assert_eq!(msg["version"], 1, "{msg}");
    assert_eq!(msg["ok"], true, "{msg}");
    assert_eq!(msg["ack"], true, "{msg}");
    assert_eq!(msg["reply"]["kind"], "continue", "{msg}");
    let reason = msg["reply"]["reason"].as_str().unwrap_or("");
    assert!(reason.contains(want), "missing {want:?} in {msg}");
    assert!(!reason.contains(forbid), "leaked {forbid:?} into {msg}");
}

fn open_turn_end_ack(host: &Host<'_>, want: &str, forbid: &str) -> WirePipe {
    let mut pipe = WirePipe::start(host, &host.request("turn_end"));
    let msg = pipe.read();
    assert_continue_reply(&msg, want, forbid);
    assert!(pipe.is_waiting(), "pipe must stay open awaiting ack");
    pipe
}

fn deliver_turn_end(host: &Host<'_>, want: &str, forbid: &str) {
    let mut pipe = open_turn_end_ack(host, want, forbid);
    let ack = pipe.confirm(true);
    assert_eq!(ack["ok"], true, "{ack}");
    assert_eq!(ack["confirmed"], true, "{ack}");
    assert!(pipe.wait_exit(PROMPT_BOUND));
}

fn wake_lookup_req(host: &Host<'_>, moment: &str) -> Value {
    let mut req = host.request(moment);
    req["wake_witness"] = json!({"kind": "deferred"});
    req["lookups"] = json!(WAKE_LOOKUPS);
    req
}

fn subagent_req(host: &Host<'_>, sub: Value, lookups: &[&str]) -> Value {
    let mut req = host.request("before_model");
    req["event"]["subagent"] = sub;
    req["lookups"] = json!(lookups);
    req
}

fn open_lookup(host: &Host<'_>, req: &Value, kind: &str, previous: Option<&str>) -> WirePipe {
    let mut pipe = WirePipe::start(host, req);
    let frame = pipe.read();
    assert_eq!(frame["version"], 1, "{frame}");
    assert_eq!(frame["ok"], true, "{frame}");
    assert_eq!(frame["lookup"], kind, "{frame}");
    assert!(frame.get("reply").is_none(), "{frame}");
    if let Some(prev) = previous {
        assert_eq!(frame["previous"], prev, "{frame}");
    }
    assert!(pipe.is_waiting(), "lookup pipe must wait for answer");
    pipe
}

fn finish_wake_lookup_ack(pipe: &mut WirePipe, address: &str, want: &str, forbid: &str) {
    pipe.send_line(&json!({
        "version": 1,
        "lookup": "wake_address",
        "result": address
    }));
    let msg = pipe.read();
    assert_continue_reply(&msg, want, forbid);
    assert_eq!(pipe.confirm(true)["confirmed"], true);
    assert!(pipe.wait_exit(PROMPT_BOUND));
}

fn finish_lineage_lookup(pipe: &mut WirePipe, parent: &str) {
    pipe.send_line(&json!({
        "version": 1,
        "lookup": "lineage",
        "result": {"parent": parent}
    }));
    let resp = pipe.read();
    assert_eq!(resp["version"], 1, "{resp}");
    assert_eq!(resp["ok"], true, "{resp}");
    assert_eq!(resp["ack"], false, "{resp}");
    assert_eq!(resp["reply"]["kind"], "nothing", "{resp}");
    assert!(pipe.wait_exit(PROMPT_BOUND));
}

fn assert_wake_recorded(host: &Host<'_>, address: &str, needle: &str) {
    let rec = recorded(&host.program, 0);
    assert_eq!(rec["id"], host.id, "{rec}");
    assert_eq!(rec["session"], "shared", "{rec}");
    assert_eq!(rec["address"], address, "{rec}");
    assert_eq!(rec["dir"], host.scene.state(host.dir)["dir"], "{rec}");
    assert!(rec["text"].as_str().unwrap().contains(needle), "{rec}");
}

#[test]
fn paused_forward_receipt_does_not_block_peer_publish_or_delivery_with_same_session_id() {
    let scene = Scene::new("wire-dual-receipt", &["a", "b"]);
    let (a, b) = start_dual(&scene);

    publish_file(&a, "a_only.txt", "alpha work\n", "a1");
    a.send("work", "alpha todo only");
    b.send("work", "beta todo only");

    // Deterministic barrier: alpha emits ack:true and blocks reading stdin.
    let mut a_end = open_turn_end_ack(&a, "alpha todo only", "beta todo only");
    let a_note = a.note_state("work").expect("alpha note on disk");
    assert_eq!(a_note["pending"]["pid"], a_end.pid(), "{a_note}");
    assert_eq!(a.pending("work").unwrap()["sent"], true);
    assert_eq!(b.pending("work").unwrap()["sent"], false);

    // While alpha's forward receipt is paused, beta publishes a real file and
    // receives/confirms its own todo promptly without touching alpha.
    let peer_start = Instant::now();
    publish_file(&b, "b_only.txt", "beta published\n", "b1");
    deliver_turn_end(&b, "beta todo only", "alpha todo only");
    assert!(
        peer_start.elapsed() < PROMPT_BOUND,
        "peer work blocked by paused alpha receipt: {:?}",
        peer_start.elapsed()
    );
    assert!(a_end.is_waiting(), "alpha must still be waiting for ack");
    assert!(b.pending("work").is_none());
    assert_eq!(a.pending("work").unwrap()["text"], "alpha todo only");
    assert_eq!(a.pending("work").unwrap()["sent"], true);

    // Hang a new same-key todo on beta before releasing alpha's held receipt:
    // confirming alpha's receipt must settle only alpha's todo.
    b.send("work", "beta after alpha");
    let ack = a_end.confirm(true);
    assert_eq!(ack["confirmed"], true, "{ack}");
    assert!(a_end.wait_exit(PROMPT_BOUND));
    assert!(a.pending("work").is_none());
    assert_eq!(b.pending("work").unwrap()["text"], "beta after alpha");
    assert_eq!(b.pending("work").unwrap()["sent"], false);

    deliver_turn_end(&b, "beta after alpha", "alpha todo only");
    assert!(b.pending("work").is_none());
    scene.settle();
    assert_eq!(scene.on_main("a_only.txt").as_deref(), Some("alpha work\n"));
    assert_eq!(
        scene.on_main("b_only.txt").as_deref(),
        Some("beta published\n")
    );
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("a_only.txt")).unwrap(),
        "alpha work\n"
    );
    assert_eq!(
        fs::read_to_string(scene.dir("b").join("b_only.txt")).unwrap(),
        "beta published\n"
    );
}

#[test]
fn stale_receipts_cannot_cross_confirm_other_workdirs_todo_with_same_session_and_key() {
    let scene = Scene::new("wire-dual-stale-receipt", &["a", "b"]);
    let (a, b) = start_dual(&scene);

    // Subcase A: simultaneous in-flight receipts on the same session and key;
    // alpha's todo is replaced, so alpha's old receipt fails to confirm and
    // leaves beta's in-flight receipt and note completely untouched.
    a.send("work", "alpha v1");
    b.send("work", "beta v1");
    let mut a_old = open_turn_end_ack(&a, "alpha v1", "beta v1");
    let mut b_live = open_turn_end_ack(&b, "beta v1", "alpha v1");
    let a_pid = a.note_state("work").unwrap()["pending"]["id"].clone();
    let b_pid = b.note_state("work").unwrap()["pending"]["id"].clone();
    assert_ne!(a_pid, b_pid);

    a.send("work", "alpha v2");
    assert!(a_old.is_waiting() && b_live.is_waiting());
    assert_eq!(a_old.confirm(true)["confirmed"], false);
    assert!(a_old.wait_exit(PROMPT_BOUND));

    assert_eq!(a.pending("work").unwrap()["text"], "alpha v2");
    assert_eq!(a.pending("work").unwrap()["sent"], false);
    assert_eq!(b.pending("work").unwrap()["text"], "beta v1");
    assert_eq!(b.pending("work").unwrap()["sent"], true);
    assert_eq!(b.note_state("work").unwrap()["pending"]["id"], b_pid);
    assert_eq!(b_live.confirm(true)["confirmed"], true);
    assert!(b_live.wait_exit(PROMPT_BOUND));
    assert!(b.pending("work").is_none());

    // Subcase B: session_end on alpha invalidates alpha's held receipt without
    // closing beta's same-id session or confirming beta's same-key todo.
    let a_gen = scene.state("a")["session"]["session_gen"].as_u64().unwrap();
    let b_gen = scene.state("b")["session"]["session_gen"].as_u64().unwrap();
    b.send("work", "beta v2");
    let mut a_stale = open_turn_end_ack(&a, "alpha v2", "beta v2");

    a.quiet("session_end");
    assert!(scene.state("a")["session"]["ended"].is_u64());
    assert!(scene.state("a")["session"]["session_gen"].as_u64().unwrap() > a_gen);
    assert!(scene.state("b")["session"]["ended"].is_null());
    assert_eq!(scene.state("b")["session"]["session_gen"], b_gen);
    publish_file(&b, "b_keep.txt", "beta kept alive\n", "b2");

    assert!(a_stale.is_waiting());
    assert_eq!(a_stale.confirm(true)["confirmed"], false);
    assert!(a_stale.wait_exit(PROMPT_BOUND));
    assert_eq!(a.pending("work").unwrap()["text"], "alpha v2");
    assert_eq!(b.pending("work").unwrap()["text"], "beta v2");
    assert_eq!(b.pending("work").unwrap()["sent"], false);

    // Alpha's registered binary invoking host hook inside dir b with the same
    // session id must be rejected without touching beta's session or todo.
    let alpha_in_b = Host {
        dir: "b",
        program: a.program.clone(),
        ..a
    };
    alpha_in_b.response(&alpha_in_b.request("turn_end"), false);
    assert_session(&b, "shared", "endpoint/beta");
    assert_eq!(b.pending("work").unwrap()["text"], "beta v2");

    a.quiet("session_start");
    deliver_turn_end(&a, "alpha v2", "beta v2");
    deliver_turn_end(&b, "beta v2", "alpha v2");
    assert!(a.pending("work").is_none() && b.pending("work").is_none());
    scene.settle();
    assert_eq!(
        scene.on_main("b_keep.txt").as_deref(),
        Some("beta kept alive\n")
    );
}

#[test]
fn delayed_wake_address_lookup_does_not_block_peer_publish_or_delivery() {
    let scene = Scene::new("wire-dual-wake-lookup", &["a", "b"]);
    let (a, b) = start_dual(&scene);

    a.send("work", "alpha after wake lookup");
    b.send("work", "beta during wake lookup");

    // Deterministic barrier: alpha drops its directory lock and waits for the
    // deferred wake_address answer over the v1 pipe.
    let mut a_hook = open_lookup(
        &a,
        &wake_lookup_req(&a, "turn_end"),
        "wake_address",
        Some("endpoint/alpha"),
    );

    // While alpha's lookup is delayed, beta publishes a file, resolves its own
    // deferred wake_address, and receives/confirms its own todo promptly.
    let peer_start = Instant::now();
    publish_file(&b, "b_wake.txt", "beta wake work\n", "bw1");
    let mut b_hook = open_lookup(
        &b,
        &wake_lookup_req(&b, "turn_end"),
        "wake_address",
        Some("endpoint/beta"),
    );
    finish_wake_lookup_ack(
        &mut b_hook,
        "endpoint/beta-v2",
        "beta during wake lookup",
        "alpha after wake lookup",
    );
    assert!(
        peer_start.elapsed() < PROMPT_BOUND,
        "peer blocked during alpha wake lookup: {:?}",
        peer_start.elapsed()
    );
    assert!(a_hook.is_waiting(), "alpha lookup must still be waiting");
    assert_session(&b, "shared", "endpoint/beta-v2");
    assert_session(&a, "shared", "endpoint/alpha");
    assert!(b.pending("work").is_none());
    assert_eq!(
        a.pending("work").unwrap()["text"],
        "alpha after wake lookup"
    );

    // Release alpha's delayed wake_address answer and confirm alpha's todo.
    finish_wake_lookup_ack(
        &mut a_hook,
        "endpoint/alpha-v2",
        "alpha after wake lookup",
        "beta during wake lookup",
    );
    assert_session(&a, "shared", "endpoint/alpha-v2");
    assert_session(&b, "shared", "endpoint/beta-v2");
    assert!(a.pending("work").is_none());

    // Confirm each host's reverse wake uses its own resolved endpoint and dir.
    a.quiet("turn_end");
    b.quiet("turn_end");
    a.reply("", "delivered");
    b.reply("", "delivered");
    a.send("wake-a", "wake alpha v2");
    b.send("wake-b", "wake beta v2");
    assert!(a.pending("wake-a").is_none() && b.pending("wake-b").is_none());
    assert_wake_recorded(&a, "endpoint/alpha-v2", "wake alpha v2");
    assert_wake_recorded(&b, "endpoint/beta-v2", "wake beta v2");
    scene.settle();
    assert_eq!(
        scene.on_main("b_wake.txt").as_deref(),
        Some("beta wake work\n")
    );
}

#[test]
fn delayed_lineage_lookup_does_not_block_peer_publish_or_cross_pollute_subagents() {
    let scene = Scene::new("wire-dual-lineage-lookup", &["a", "b"]);
    let (a, b) = start_dual(&scene);

    // Seed each directory with its own root subagent, then query the same
    // child subagent id ("sub-shared") in both directories.
    for (host, lead) in [(&a, "lead-a"), (&b, "lead-b")] {
        host.response(
            &subagent_req(
                host,
                json!({"id": lead, "parent_is_root": true}),
                LINEAGE_LOOKUPS,
            ),
            true,
        );
    }
    a.send("work", "alpha todo during lineage");
    b.send("work", "beta todo during lineage");

    let mut a_lin = open_lookup(
        &a,
        &subagent_req(&a, json!({"id": "sub-shared"}), LINEAGE_LOOKUPS),
        "lineage",
        None,
    );

    // While alpha's lineage answer is delayed, beta resolves its own sub-shared,
    // publishes a real file, and receives/confirms its todo promptly.
    let peer_start = Instant::now();
    let mut b_lin = open_lookup(
        &b,
        &subagent_req(&b, json!({"id": "sub-shared"}), LINEAGE_LOOKUPS),
        "lineage",
        None,
    );
    finish_lineage_lookup(&mut b_lin, "lead-b");
    assert_eq!(
        scene.state("b")["session"]["agents"]["sub-shared"]["parent"],
        "lead-b"
    );
    assert!(
        scene.state("a")["session"]["agents"]
            .get("sub-shared")
            .is_none()
    );

    publish_file(&b, "b_lin.txt", "beta lineage work\n", "bl1");
    deliver_turn_end(&b, "beta todo during lineage", "alpha todo during lineage");
    assert!(
        peer_start.elapsed() < PROMPT_BOUND,
        "peer blocked during alpha lineage lookup: {:?}",
        peer_start.elapsed()
    );
    assert!(
        a_lin.is_waiting(),
        "alpha lineage lookup must still be waiting"
    );
    assert!(b.pending("work").is_none());

    // Release alpha's delayed lineage answer and check directory isolation.
    finish_lineage_lookup(&mut a_lin, "lead-a");
    let agents_a = &scene.state("a")["session"]["agents"];
    assert_eq!(agents_a["sub-shared"]["parent"], "lead-a", "{agents_a}");
    assert!(agents_a.get("lead-b").is_none(), "{agents_a}");
    assert!(
        scene.state("b")["session"]["agents"]
            .get("lead-a")
            .is_none(),
        "{}",
        scene.state("b")["session"]
    );

    deliver_turn_end(&a, "alpha todo during lineage", "beta todo during lineage");
    assert!(a.pending("work").is_none());
    scene.settle();
    assert_eq!(
        scene.on_main("b_lin.txt").as_deref(),
        Some("beta lineage work\n")
    );
}
