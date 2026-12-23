//! External wake semantics verified with standalone temporary executables:
//! timeout, abnormal exit, malformed/truncated JSON, explicit/pre-spawn not-sent,
//! confirmed delivery, no blind relaunch, session isolation, and next-hook delivery.

use crate::common;
use crate::fixture;
use crate::wire;

use aigit_plugin_kit::platform;
use common::{Scene, wait_for};
use fixture::recorded;
use serde_json::json;
use std::fs;
use std::process::{Command, Stdio};
use std::time::Duration;
use wire::Host;

impl Host<'_> {
    fn script_raw(&self, n: usize, mode: &str, raw_out: &[u8]) {
        fs::write(self.program.with_extension(format!("{n}.out")), raw_out).unwrap();
        fs::write(self.program.with_extension(format!("{n}.mode")), mode).unwrap();
    }
}

fn deliver_and_confirm(host: &Host<'_>, moment: &str, session: &str, expected: &str) {
    let mut child = host.confirm_frame(&host.request_for(moment, session), expected);
    assert!(child.wait().unwrap().success());
}

fn assert_unconfirmed(host: &Host<'_>, key: &str, expected_why: Option<&str>) {
    let note = host.pending(key).expect("todo must remain undelivered");
    assert_eq!(note["wake_unconfirmed"], true, "{note}");
    let raw = host.note_state(key).expect("raw note must exist");
    assert_eq!(raw["due_next_turn"], true, "{raw}");
    assert!(raw["waking_until"].is_null(), "{raw}");
    let status = host.scene.agent_status(host.dir);
    assert!(
        !status["idle"].is_null(),
        "unconfirmed wake must keep idle so newer todos can still wake: {status}"
    );
    assert_eq!(status["woken"]["ok"], false, "{status}");
    let why = status["woken"]["why"].as_str().unwrap_or("");
    assert!(
        !why.trim().is_empty(),
        "woken.why must not be empty: {status}"
    );
    if let Some(needle) = expected_why {
        assert!(why.contains(needle), "expected {needle:?} in {why:?}");
    }
}

#[test]
fn timeout_keeps_todo_kills_process_blocks_relaunch_and_delivers_on_next_hook() {
    let scene = Scene::new("ext-wake-timeout", &["a", "b"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "b", "beta");
    alpha.idle_for("s1");
    beta.idle_for("s1");
    alpha.script_raw(0, "stall", b"");
    alpha.script_reply(1, "", "delivered", "fresh todo ok");
    beta.script_reply(0, "", "delivered", "should not run");

    std::thread::scope(|scope| {
        let waking = scope.spawn(|| alpha.send("work", "timeout-todo"));
        wait_for("alpha wake stalled", || {
            alpha.program.with_extension("0.pid").is_file()
        });
        // Concurrent unrelated todo sets wake_dirty while the first wake is heading for timeout.
        alpha.send("later", "during-timeout");
        waking.join().unwrap();
    });

    let pid: u32 = fs::read_to_string(alpha.program.with_extension("0.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    aigit_plugin_kit::testing::wait_until("stalled adapter killed", Duration::from_secs(2), || {
        !platform::is_process_alive(pid)
    });

    // Timed-out `work` stays deferred (wake_unconfirmed), while unrelated `later`
    // wakes cleanly without re-sending `work`.
    let work = alpha
        .pending("work")
        .expect("timed-out todo must stay held");
    assert_eq!(work["wake_unconfirmed"], true, "{work}");
    assert!(
        alpha.pending("later").is_none(),
        "unrelated later todo woke"
    );
    assert!(
        alpha.called(1),
        "unrelated later todo should wake idle session"
    );
    let wake1 = recorded(&alpha.program, 1)["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        wake1.contains("during-timeout") && !wake1.contains("timeout-todo"),
        "{wake1}"
    );
    assert!(!beta.called(0), "must not route wake to sibling workdir");

    // Repeated tell cannot trigger a relaunch for `work`, and another session cannot steal it.
    alpha.send("work", "timeout-todo");
    assert!(!alpha.called(2));
    alpha.response(&alpha.request_for("turn_start", "other-session"), false);
    assert!(alpha.pending("work").is_some());

    // Next normal hook of the same session delivers the unconfirmed todo.
    deliver_and_confirm(&alpha, "turn_start", "s1", "timeout-todo");
    assert!(alpha.pending("work").is_none());
}

#[test]
fn abnormal_exit_is_unconfirmed_even_with_stdout_json_and_delivers_on_next_hook() {
    let cases: [(&str, &str, &[u8]); 3] = [
        ("early-crash", "early", b""),
        (
            "exit-after-delivered",
            "error",
            br#"{"version":1,"id":"alpha","outcome":"delivered","message":"sent before crash"}"#,
        ),
        (
            "exit-after-failed",
            "error",
            br#"{"version":1,"id":"alpha","outcome":"failed","message":"not sent before crash"}"#,
        ),
    ];
    for (label, mode, raw_out) in cases {
        let scene = Scene::new(&format!("ext-wake-{label}"), &["a"]);
        let alpha = Host::new(&scene, "a", "alpha");
        let beta = Host::new(&scene, "a", "beta");
        alpha.idle_for("s1");
        alpha.script_raw(0, mode, raw_out);
        beta.script_reply(0, "", "delivered", "wrong host");

        alpha.send("work", &format!("todo-{label}"));
        assert_unconfirmed(&alpha, "work", Some("退出失败"));
        assert!(!alpha.called(1), "{label}: must not auto-retry");
        assert!(!beta.called(0), "{label}: must not redirect to beta");

        alpha.send("work", &format!("todo-{label}"));
        assert!(
            !alpha.called(1),
            "{label}: follow-up tell must not relaunch"
        );
        beta.response(&beta.request_for("turn_start", "s1"), false);
        deliver_and_confirm(&alpha, "turn_start", "s1", &format!("todo-{label}"));
        assert!(alpha.pending("work").is_none(), "{label}");
    }
}

#[test]
fn malformed_or_truncated_json_replies_are_unconfirmed_and_never_relaunch() {
    let cases: [(&str, &[u8]); 10] = [
        (
            "duplicate-outcome",
            br#"{"version":1,"id":"alpha","outcome":"failed","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "truncated",
            br#"{"version":1,"id":"alpha","outcome":"deliv"#,
        ),
        ("empty", b""),
        (
            "missing-message",
            br#"{"version":1,"id":"alpha","outcome":"delivered"}"#,
        ),
        ("array-delivered", br#"[1,"alpha","delivered","ok"]"#),
        ("array-failed", br#"[1,"alpha","failed","not sent"]"#),
        (
            "trailing-json",
            br#"{"version":1,"id":"alpha","outcome":"delivered","message":"ok"} {}"#,
        ),
        (
            "wrong-version",
            br#"{"version":2,"id":"alpha","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "wrong-id",
            br#"{"version":1,"id":"beta","outcome":"delivered","message":"ok"}"#,
        ),
        (
            "unknown-outcome",
            br#"{"version":1,"id":"alpha","outcome":"maybe","message":"?"}"#,
        ),
    ];
    for (label, raw_out) in cases {
        let scene = Scene::new(&format!("ext-wake-json-{label}"), &["a"]);
        let alpha = Host::new(&scene, "a", "alpha");
        alpha.idle_for("s1");
        alpha.script_raw(0, "", raw_out);

        alpha.send("work", &format!("json-{label}"));
        assert!(alpha.called(0), "{label}: adapter must have been invoked");
        assert_unconfirmed(&alpha, "work", None);
        assert!(!alpha.called(1), "{label}: must not relaunch");

        alpha.send("work", &format!("json-{label}"));
        assert!(!alpha.called(1), "{label}: repeat tell must not relaunch");

        deliver_and_confirm(&alpha, "turn_start", "s1", &format!("json-{label}"));
        assert!(alpha.pending("work").is_none(), "{label}");
    }
}

#[test]
fn explicit_failed_and_pre_spawn_rejections_keep_idle_and_allow_retry_to_delivered() {
    let scene = Scene::new("ext-wake-failed-and-ok", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.idle_for("s1");

    // 1. Pre-spawn nested guard: never starts adapter, keeps idle and wake_unconfirmed=false.
    let mut nested = Command::new(common::bin_dir().join("aigit"));
    nested
        .arg("-C")
        .arg(scene.dir("a"))
        .args([
            "agent",
            "tell",
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "retry-me",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut nested);
    nested.env("AIGIT_AGENT_HOST_CALL", "parent hook");
    let out = nested.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!alpha.called(0), "nested guard must reject before spawning");
    assert_eq!(alpha.pending("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "pre-spawn failure keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("递归"),
        "{st}"
    );

    // 2. Explicit `failed` (exit 0) keeps todo and idle, allowing retry.
    alpha.script_reply(0, "", "failed", "host busy");
    alpha.send("work", "retry-me");
    assert!(alpha.called(0));
    assert_eq!(alpha.pending("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "explicit failed keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert_eq!(st["woken"]["why"], "host busy", "{st}");

    // 3. Explicit `failed` with blank message still yields a non-empty diagnostic reason.
    alpha.script_reply(1, "", "failed", "   ");
    alpha.send("work", "retry-me");
    assert!(alpha.called(1));
    assert_eq!(alpha.pending("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(!st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        !st["woken"]["why"].as_str().unwrap().trim().is_empty(),
        "{st}"
    );

    // 4. Control: confirmed `delivered` finishes todo, flips Busy, and next hooks stay quiet.
    alpha.script_reply(2, "", "delivered", "accepted");
    alpha.send("work", "retry-me");
    assert!(alpha.called(2));
    assert_eq!(recorded(&alpha.program, 2)["session"], "s1");
    assert!(alpha.pending("work").is_none());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "delivered must flip Busy: {st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");

    let next_start = alpha.response(&alpha.request_for("turn_start", "s1"), true);
    assert_eq!(next_start["reply"]["kind"], "nothing", "{next_start}");
    let next_end = alpha.response(&alpha.request_for("turn_end", "s1"), true);
    assert_eq!(next_end["reply"]["kind"], "nothing", "{next_end}");
}

#[test]
fn unconfirmed_wake_skips_reidle_relaunch_and_never_leaks_across_session_switch() {
    // Part A: re-idling without delivering the unconfirmed todo must not re-wake it,
    // while a brand-new todo can still wake without carrying the unconfirmed one.
    let scene = Scene::new("ext-wake-reidle", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    alpha.idle_for("s1");
    alpha.script_raw(0, "", b"{");
    alpha.send("old", "hold-for-hook");
    assert_unconfirmed(&alpha, "old", None);

    let mut quiet_end = alpha.request_for("turn_end", "s1");
    quiet_end["replies"] = json!({});
    assert_eq!(alpha.response(&quiet_end, true)["ack"], false);
    assert!(!scene.agent_status("a")["idle"].is_null());

    alpha.send("old", "hold-for-hook");
    assert!(
        !alpha.called(1),
        "re-telling unconfirmed todo must not wake"
    );

    alpha.script_reply(1, "", "delivered", "ok");
    alpha.send("fresh", "fresh-todo");
    assert!(alpha.called(1));
    let wake_text = recorded(&alpha.program, 1)["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(wake_text.contains("fresh-todo"), "{wake_text}");
    assert!(!wake_text.contains("hold-for-hook"), "{wake_text}");
    assert!(alpha.pending("fresh").is_none());
    deliver_and_confirm(&alpha, "turn_start", "s1", "hold-for-hook");
    assert!(alpha.pending("old").is_none());

    // Part B: late broken-JSON wake from s1 must not mark s2's todo unconfirmed.
    let scene2 = Scene::new("ext-wake-switch-broken", &["a"]);
    let a2 = Host::new(&scene2, "a", "alpha");
    a2.idle_for("s1");
    a2.script_raw(0, "pause", b"{broken");
    std::thread::scope(|scope| {
        let waking = scope.spawn(|| a2.send("work", "for-s1"));
        wait_for("s1 wake paused", || {
            a2.program.with_extension("0.ready").is_file()
        });
        assert_eq!(
            a2.response(&a2.request_for("session_start", "s2"), true)["ack"],
            false
        );
        a2.send("work", "for-s2");
        fs::write(a2.program.with_extension("0.go"), b"").unwrap();
        waking.join().unwrap();
    });

    let st = scene2.agent_status("a");
    assert_eq!(st["session"], "s2", "{st}");
    assert!(
        st["woken"].is_null(),
        "stale unconfirmed must not set s2 woken: {st}"
    );
    let note = a2.pending("work").unwrap();
    assert_eq!(note["text"], "for-s2");
    assert_eq!(note["wake_unconfirmed"], false, "{note}");
    deliver_and_confirm(&a2, "turn_end", "s2", "for-s2");
    assert!(a2.pending("work").is_none());
}

#[test]
fn unregistered_host_keeps_idle_and_blank_uncertain_delivers_on_before_model() {
    let scene = Scene::new("ext-wake-unreg-and-bm", &["a"]);
    let alpha = Host::new(&scene, "a", "alpha");
    let beta = Host::new(&scene, "a", "beta");
    alpha.idle_for("s1");
    alpha.script_reply(0, "", "uncertain", "   ");
    beta.script_reply(0, "", "delivered", "must not run");

    scene.git(
        &scene.repo,
        &[
            "config",
            "--local",
            "--unset",
            "aigit-agent.host.alpha.path",
        ],
    );
    alpha.send("work", "unreg-then-bm");
    assert!(!alpha.called(0) && !beta.called(0));
    assert_eq!(alpha.pending("work").unwrap()["wake_unconfirmed"], false);
    let st = scene.agent_status("a");
    assert!(
        !st["idle"].is_null(),
        "missing registration keeps idle: {st}"
    );
    assert_eq!(st["woken"]["ok"], false, "{st}");

    scene.config(
        "aigit-agent.host.alpha.path",
        alpha.program.to_str().unwrap(),
    );
    alpha.send("work", "unreg-then-bm");
    assert!(alpha.called(0) && !beta.called(0));
    assert_unconfirmed(&alpha, "work", None);
    assert!(!alpha.called(1));

    deliver_and_confirm(&alpha, "before_model", "s1", "unreg-then-bm");
    assert!(alpha.pending("work").is_none());
}
