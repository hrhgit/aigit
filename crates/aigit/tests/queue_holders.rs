//! Queue holder table (`queue_holders`), in-place replacement checks (`held`),
//! and `aigit.landHere = false` waiting shape (`docs/plugins/pre-land.md`).
mod common;
use common::*;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;

const ASK: &str = "aigit.preLand";

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// Configurable `pre-land` plugin `name`: reads `<root>/<name>-land` for
/// `stage: "land"` and `<root>/<name>-cancel` for `stage: "cancel"`, logging
/// every JSON input line to `<root>/<name>-asked`.
fn script_plugin(lab: &Lab, name: &str) {
    let script = format!(
        "input=$(cat)\n\
         printf '%s\\n' \"$input\" >> '{asked}'\n\
         case \"$input\" in *'\"stage\":\"cancel\"'*) cat '{cancel}'; exit 0;; esac\n\
         cat '{land}'",
        asked = lab.root.join(format!("{name}-asked")).display(),
        cancel = lab.root.join(format!("{name}-cancel")).display(),
        land = lab.root.join(format!("{name}-land")).display(),
    );
    lab.plugin(name, &script);
    lab.name_plugin(ASK, name);
}

fn set_reply(lab: &Lab, name: &str, stage: &str, reply: Value) {
    fs::write(lab.root.join(format!("{name}-{stage}")), reply.to_string()).unwrap();
}

fn cancel_asks(lab: &Lab, name: &str) -> usize {
    fs::read_to_string(lab.root.join(format!("{name}-asked")))
        .unwrap_or_default()
        .matches("\"stage\":\"cancel\"")
        .count()
}

fn holders_in_db(lab: &Lab, entry: i64) -> Vec<String> {
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    let mut stmt = db
        .prepare("SELECT by FROM queue_holders WHERE entry=?1 ORDER BY since, by")
        .unwrap();
    stmt.query_map([entry], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn retry_and_reask_keep_holder_for_cancel_and_close() {
    let lab = quiet_lab("holder-retry-window");
    script_plugin(&lab, "holder");
    set_reply(
        &lab,
        "holder",
        "land",
        json!({"decision": "pending", "reason": "远端排队中", "ask_cancel": true}),
    );
    set_reply(
        &lab,
        "holder",
        "cancel",
        json!({"decision": "deny", "reason": "远端已开始跑"}),
    );

    let (_, change, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");
    assert_eq!(holders_in_db(&lab, id), vec!["holder"]);

    // `queue retry` clears `queue.detail` and moves to `queued`, but must keep the holder.
    let retried = lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    assert_eq!(retried["state"], "queued", "{retried}");
    assert_eq!(holders_in_db(&lab, id), vec!["holder"]);

    // Canceling in the `queued` window still asks the holder first.
    let cancel = lab.run(
        &lab.repo(),
        &["queue", "cancel", &id.to_string()],
        &[],
        None,
    );
    assert_ne!(cancel.code, 0, "{}", cancel.out);
    assert_eq!(cancel.json["error"], "cancel_refused", "{}", cancel.out);
    assert_eq!(lab.entry(id)["state"], "queued");
    assert_eq!(cancel_asks(&lab, "holder"), 1);

    // Closing in the `queued` window also asks the holder first.
    let close = lab.request(json!({"op": "close", "change": change}));
    assert_eq!(close.json["error"], "cancel_refused", "{}", close.out);
    assert_eq!(lab.entry(id)["state"], "queued");
    assert_eq!(cancel_asks(&lab, "holder"), 2);

    // Once the holder allows cancel, the request cancels and `queue_holders` is cleared.
    set_reply(&lab, "holder", "cancel", json!({"decision": "allow"}));
    let cancel = lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
    assert_eq!(cancel["state"], "canceled", "{cancel}");
    assert!(holders_in_db(&lab, id).is_empty());
}

#[test]
fn in_place_replace_asks_holder_and_returns_held_until_released() {
    let lab = quiet_lab("holder-replace");
    script_plugin(&lab, "holder");
    set_reply(
        &lab,
        "holder",
        "land",
        json!({"decision": "pending", "reason": "远端排队中", "ask_cancel": true}),
    );
    set_reply(
        &lab,
        "holder",
        "cancel",
        json!({"decision": "deny", "reason": "远端已经在落上一版"}),
    );

    let (w, _, entry1) = queued(&lab, "a", 2, "v1");
    let id = entry1["entry"].as_i64().unwrap();
    let v1 = entry1["version"].as_str().unwrap().to_string();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");

    // Newer version in the same work directory: `aigit land` asks holder before replacing.
    lab.set_line(&w, "f.txt", 2, "v2");
    let refused = lab.run(&w, &["land", "--no-wait"], &[], None);
    assert_eq!(refused.code, 2, "{} {}", refused.out, refused.err);
    assert_eq!(refused.json["ok"], false, "{}", refused.out);
    assert_eq!(refused.json["error"], "held", "{}", refused.out);
    assert_eq!(refused.json["data"]["by"], "holder", "{}", refused.out);
    assert_eq!(lab.entry(id)["version"], v1, "old version must remain");
    assert_eq!(holders_in_db(&lab, id), vec!["holder"]);

    // Text output explains who holds the previous version.
    let said = lab.text(&w, &["land", "--no-wait"]);
    assert!(
        said.contains("上一版已交给 aigit-holder，等它有结果再落这一版"),
        "{said}"
    );

    // Pending answer to cancel also blocks replacement with `held`.
    set_reply(
        &lab,
        "holder",
        "cancel",
        json!({"decision": "pending", "reason": "正在向远端确认撤单"}),
    );
    let pending = lab.run(&w, &["land", "--no-wait"], &[], None);
    assert_eq!(pending.code, 2, "{}", pending.out);
    assert_eq!(pending.json["error"], "held", "{}", pending.out);
    assert_eq!(lab.entry(id)["version"], v1);

    // Once holder allows cancel, replacement succeeds in place and clears the old hold.
    set_reply(&lab, "holder", "cancel", json!({"decision": "allow"}));
    let replaced = lab.run(&w, &["land", "--no-wait"], &[], None);
    assert_eq!(replaced.code, 0, "{} {}", replaced.out, replaced.err);
    assert_eq!(replaced.json["entry"]["entry"], id);
    assert_ne!(replaced.json["entry"]["version"], v1);
    assert_eq!(replaced.json["entry"]["state"], "queued");
    assert!(holders_in_db(&lab, id).is_empty());
}

#[test]
fn per_plugin_answers_only_change_their_own_hold_row() {
    let lab = quiet_lab("holder-per-plugin");
    script_plugin(&lab, "first");
    script_plugin(&lab, "second");

    // Round 1: `first` allows, `second` holds with `ask_cancel: true`.
    set_reply(&lab, "first", "land", json!({"decision": "allow"}));
    set_reply(
        &lab,
        "second",
        "land",
        json!({"decision": "pending", "reason": "二号接管", "ask_cancel": true}),
    );
    set_reply(
        &lab,
        "second",
        "cancel",
        json!({"decision": "deny", "reason": "二号还没放手"}),
    );
    let (_, _, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(holders_in_db(&lab, id), vec!["second"]);

    // Round 2: `first` stops the chain with a non-holding `pending`; `second` was not
    // asked, so `second` MUST keep holding the entry even though `queue.detail` belongs to `first`.
    set_reply(
        &lab,
        "first",
        "land",
        json!({"decision": "pending", "reason": "一号先等一下"}),
    );
    lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let now = lab.entry(id);
    assert_eq!(now["detail"]["by"], "first", "{now}");
    assert_eq!(holders_in_db(&lab, id), vec!["second"]);

    let cancel = lab.run(
        &lab.repo(),
        &["queue", "cancel", &id.to_string()],
        &[],
        None,
    );
    assert_eq!(cancel.json["error"], "cancel_refused", "{}", cancel.out);
    assert_eq!(cancel_asks(&lab, "second"), 1);

    // Round 3: `first` allows again, and `second` answers `pending` WITHOUT `ask_cancel`.
    // Now `second`'s own later answer releases its hold.
    set_reply(&lab, "first", "land", json!({"decision": "allow"}));
    set_reply(
        &lab,
        "second",
        "land",
        json!({"decision": "pending", "reason": "二号不再拿着"}),
    );
    lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert!(holders_in_db(&lab, id).is_empty());

    let cancel = lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
    assert_eq!(cancel["state"], "canceled", "{cancel}");
    assert_eq!(cancel_asks(&lab, "second"), 1, "not asked after releasing");
}

#[test]
fn land_here_false_uses_named_by_and_does_not_wipe_holders() {
    let lab = quiet_lab("holder-land-here");
    lab.git(&lab.repo(), &["config", "aigit.landHere", "false"]);
    let (_, _, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);

    let now = lab.entry(id);
    assert_eq!(now["state"], "waiting", "{now}");
    assert_eq!(now["detail"]["by"], "aigit.landHere", "{now}");
    assert!(
        now["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("本机设了不落地，要别处来落"),
        "{now}"
    );
    assert!(now["detail"]["ask_cancel"].is_null(), "{now}");
    assert!(now["detail"]["auto"].is_null(), "{now}");
    assert!(holders_in_db(&lab, id).is_empty());

    // A plugin that held an entry is not wiped when `landHere=false` runs after another
    // plugin was removed without that plugin answering.
    let lab2 = quiet_lab("holder-land-here-keeps");
    lab2.git(&lab2.repo(), &["config", "aigit.landHere", "false"]);
    script_plugin(&lab2, "holder");
    set_reply(
        &lab2,
        "holder",
        "land",
        json!({"decision": "pending", "reason": "远端排队", "ask_cancel": true}),
    );
    let (_, _, entry2) = queued(&lab2, "b", 3, "b");
    let id2 = entry2["entry"].as_i64().unwrap();
    lab2.quiet(&lab2.repo(), &["queue", "run"]);
    assert_eq!(holders_in_db(&lab2, id2), vec!["holder"]);

    // Temporarily unset `aigit.preLand`, retry & run -> hits `aigit.landHere`, which must
    // NOT wipe `queue_holders`; re-enabling `holder` still sees it as holding the entry.
    lab2.git(&lab2.repo(), &["config", "--unset-all", ASK]);
    lab2.quiet(&lab2.repo(), &["queue", "retry", &id2.to_string()]);
    lab2.quiet(&lab2.repo(), &["queue", "run"]);
    assert_eq!(lab2.entry(id2)["detail"]["by"], "aigit.landHere");
    assert_eq!(holders_in_db(&lab2, id2), vec!["holder"]);

    // Terminal state (`rejected`) clears `queue_holders` atomically.
    lab2.name_plugin(ASK, "holder");
    set_reply(
        &lab2,
        "holder",
        "land",
        json!({"decision": "deny", "reason": "远端拒绝"}),
    );
    lab2.quiet(&lab2.repo(), &["queue", "retry", &id2.to_string()]);
    lab2.quiet(&lab2.repo(), &["queue", "run"]);
    assert_eq!(lab2.entry(id2)["state"], "rejected");
    assert!(holders_in_db(&lab2, id2).is_empty());
}

#[test]
fn auto_waiting_exits_zero_and_skips_retry_hint() {
    let lab = Lab::new("auto-waiting");
    script_plugin(&lab, "autoplug");
    set_reply(
        &lab,
        "autoplug",
        "land",
        json!({"decision": "pending", "reason": "远端自动排队", "auto": true, "ask_cancel": true}),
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
        "land",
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
    set_reply(&lab, "flaky", "land", json!({"decision": "bogus"}));

    let (_, _, e1) = queued(&lab, "w1", 2, "v1");
    let id1 = e1["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "rejected");
    assert_eq!(lab.entry(id1)["detail"]["infra"], true);

    let st1 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms1 = st1["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms1.len(), 1, "{st1}");
    assert_eq!(alarms1[0]["alarm"], "hook_infra");
    assert_eq!(alarms1[0]["program"], "aigit-flaky");
    assert_eq!(alarms1[0]["by"], "flaky");
    assert_eq!(alarms1[0]["infra"], true);
    assert_eq!(alarms1[0]["kind"], "bad_answer");
    assert_eq!(alarms1[0]["entry"], id1);
    let first_seen = alarms1[0]["first_seen"].as_i64().unwrap();
    assert!(first_seen > 0);

    let status_text = lab.text(&lab.repo(), &["status", "--no-plugins"]);
    assert!(status_text.contains("警报："), "{status_text}");
    assert!(status_text.contains("aigit-flaky"), "{status_text}");
    assert!(status_text.contains("回答格式不对"), "{status_text}");
    assert!(status_text.contains("首次 "), "{status_text}");

    // Second consecutive infra failure (different kind: bad paths) preserves `first_seen`
    // while updating `entry` and `last_seen`.
    next_second();
    set_reply(
        &lab,
        "flaky",
        "land",
        json!({"decision": "deny", "reason": "bad", "paths": "not-an-array"}),
    );
    let (_, _, e2) = queued(&lab, "w2", 4, "v2");
    let id2 = e2["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let st2 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms2 = st2["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms2.len(), 1, "{st2}");
    assert_eq!(alarms2[0]["entry"], id2);
    assert_eq!(alarms2[0]["first_seen"], first_seen);
    assert!(alarms2[0]["last_seen"].as_i64().unwrap() >= first_seen);

    // Normal deny clears the infra alarm.
    set_reply(
        &lab,
        "flaky",
        "land",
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
    set_reply(&lab, "flaky", "land", json!({"decision": "allow"}));
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id4)["detail"]["kind"], "not_found");
    let st4 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let alarms4 = st4["queue_alarms"].as_array().unwrap();
    assert_eq!(alarms4.len(), 1, "{st4}");
    assert_eq!(alarms4[0]["program"], "aigit-ghost");
    assert_eq!(alarms4[0]["kind"], "not_found");

    lab.ok(&lab.repo(), &["plugin", "remove", "ghost"]);
    let st5 = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    assert!(st5["queue_alarms"].as_array().unwrap().is_empty(), "{st5}");
}
