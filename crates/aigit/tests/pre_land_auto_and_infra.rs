//! Auto-waiting (`auto: true`) and `pre-land` infrastructure alarms (`hook_infra`)
//! (`docs/plugins/pre-land.md`).
use crate::common::*;
use serde_json::{Value, json};
use std::fs;

const ASK: &str = "aigit.preLand";

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// Configurable `pre-land` plugin `name`: reads `<root>/<name>-land` for its reply.
fn script_plugin(lab: &Lab, name: &str) {
    let script = format!(
        "cat > /dev/null\ncat '{land}'",
        land = lab.root.join(format!("{name}-land")).display(),
    );
    lab.plugin(name, &script);
    lab.name_plugin(ASK, name);
}

fn set_reply(lab: &Lab, name: &str, reply: Value) {
    fs::write(lab.root.join(format!("{name}-land")), reply.to_string()).unwrap();
}

#[test]
fn auto_waiting_exits_zero_and_skips_retry_hint() {
    let lab = Lab::new("auto-waiting");
    script_plugin(&lab, "autoplug");
    set_reply(
        &lab,
        "autoplug",
        json!({"decision": "pending", "reason": "远端自动排队", "auto": true}),
    );

    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "auto");
    let ran = lab.run(&w, &["land"], &[], None);
    assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);
    assert_eq!(ran.json["entry"]["state"], "waiting", "{}", ran.out);
    assert_eq!(ran.json["entry"]["detail"]["auto"], true, "{}", ran.out);

    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 4, "auto-text");
    let text = lab.text(&w2, &["land"]);
    assert!(
        text.contains("已交给 aigit-autoplug，会自动收尾：远端自动排队"),
        "{text}"
    );
    assert!(!text.contains("queue retry"), "{text}");

    // Manual (non-auto) waiting still exits 2 and suggests `aigit queue retry`.
    let lab2 = Lab::new("manual-waiting");
    script_plugin(&lab2, "manual");
    set_reply(
        &lab2,
        "manual",
        json!({"decision": "pending", "reason": "需要人工审批"}),
    );
    let w3 = lab2.connect("w3");
    lab2.set_line(&w3, "f.txt", 2, "manual");
    let ran = lab2.run(&w3, &["land"], &[], None);
    assert_eq!(ran.code, 2, "{} {}", ran.out, ran.err);
    assert!(ran.json["entry"]["detail"]["auto"].is_null(), "{}", ran.out);
    let w4 = lab2.connect("w4");
    lab2.set_line(&w4, "f.txt", 5, "manual-text");
    let text = lab2.text(&w4, &["land"]);
    assert!(text.contains("aigit queue retry"), "{text}");
}

#[test]
fn pre_land_infra_failure_raises_center_alarm_and_clears_on_normal_answer() {
    let lab = quiet_lab("hook-infra-alarm");
    // Disable stuck-queue time alarms so we prove infra alarms still show up.
    lab.git(&lab.repo(), &["config", "aigit.queueAlarm", "0"]);
    script_plugin(&lab, "flaky");
    set_reply(&lab, "flaky", json!({"decision": "bogus"}));

    let (_, _, e1) = queued(&lab, "w1", 2, "v1");
    let id1 = e1["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "landed");

    let st1 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms1 = st1["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms1.len(), 1, "{st1}");
    assert_eq!(alarms1[0]["alarm"], "hook_infra");
    assert_eq!(alarms1[0]["program"], "aigit-flaky");
    assert_eq!(alarms1[0]["by"], "flaky");
    assert_eq!(alarms1[0]["infra"], true);
    assert_eq!(alarms1[0]["kind"], "bad_answer");
    assert_eq!(alarms1[0]["passed"], true);
    assert_eq!(alarms1[0]["entry"], id1);
    let first_seen = alarms1[0]["first_seen"].as_i64().unwrap();
    assert!(first_seen > 0);

    let status_text = lab.text(&lab.repo(), &["status", "--no-plugins"]);
    assert!(status_text.contains("警报："), "{status_text}");
    assert!(status_text.contains("aigit-flaky"), "{status_text}");
    assert!(status_text.contains("回答格式不对"), "{status_text}");
    assert!(status_text.contains("首次 "), "{status_text}");
    assert!(status_text.contains("没经它检查就放行"), "{status_text}");

    // Second consecutive infra failure (different kind: bad paths) preserves `first_seen`
    // while updating `entry` and `last_seen`.
    next_second();
    set_reply(
        &lab,
        "flaky",
        json!({"decision": "deny", "reason": "bad", "paths": "not-an-array"}),
    );
    let (_, _, e2) = queued(&lab, "w2", 4, "v2");
    let id2 = e2["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let st2 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms2 = st2["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms2.len(), 1, "{st2}");
    assert_eq!(alarms2[0]["entry"], id2);
    assert_eq!(lab.entry(id2)["state"], "rejected", "deny still blocks");
    assert_eq!(alarms2[0]["passed"], false);
    assert_eq!(alarms2[0]["first_seen"], first_seen);
    assert!(alarms2[0]["last_seen"].as_i64().unwrap() >= first_seen);

    // Normal deny clears the infra alarm.
    set_reply(
        &lab,
        "flaky",
        json!({"decision": "deny", "reason": "单测失败"}),
    );
    let (_, _, e3) = queued(&lab, "w3", 6, "v3");
    let id3 = e3["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id3)["state"], "rejected");
    assert!(lab.entry(id3)["detail"]["infra"].is_null());
    let st3 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    assert!(st3["queue_alarms"].as_array().unwrap().is_empty(), "{st3}");

    // Missing program (`not_found`) raises an alarm, and removing it from config clears it.
    lab.name_plugin(ASK, "ghost");
    let (_, _, e4) = queued(&lab, "w4", 8, "v4");
    let id4 = e4["entry"].as_i64().unwrap();
    set_reply(&lab, "flaky", json!({"decision": "allow"}));
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id4)["state"], "landed");
    let st4 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms4 = st4["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms4.len(), 1, "{st4}");
    assert_eq!(alarms4[0]["program"], "aigit-ghost");
    assert_eq!(alarms4[0]["kind"], "not_found");

    lab.ok(&lab.repo(), &["plugin", "remove", "ghost"]);
    let st5 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    assert!(st5["queue_alarms"].as_array().unwrap().is_empty(), "{st5}");
}
