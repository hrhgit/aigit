use super::{adapter, launch::initialized, recorded, script};
use serde_json::json;
use std::fs;

const QUOTA: &[&str] = &["agent", "quota", "demo"];
const STOP: &[&str] = &["agent", "stop-reason", "demo", "s1", "--turn", "t2"];

#[test]
fn quota_forwards_model_and_returns_only_public_fields() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let metadata = json!({"version":1,"id":"demo","quota":true});
    let window = json!({"duration_secs":18000,"remaining_percent":0.0,"reset_at":120});
    let mut snapshot = json!({"state":"exhausted","reset_at":120,"read_at":100,
        "source":"cache","reason":"window_limit","complete":true,"windows":[window]});
    let mut reply = json!({"version":1,"id":"demo","ok":true,"quota":snapshot});
    reply["quota"]["extra"] = json!(true);
    reply["quota"]["windows"][0]["extra"] = json!(true);
    script(&demo, 0, "", &metadata);
    script(&demo, 1, "", &reply);
    let out = repo.aigit_plain(
        &repo.repo,
        &["agent", "quota", "demo", "--model", "auto/m1", "--json"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        fs::read_to_string(demo.with_extension("1.op")).unwrap(),
        "quota"
    );
    assert_eq!(
        recorded(&demo, 1),
        json!({"version":1,"id":"demo","model":"auto/m1"})
    );
    snapshot["agent"] = json!("demo");
    snapshot["ok"] = json!(true);
    snapshot["supported"] = json!(true);
    assert_eq!(out.json, snapshot);
    for (n, state) in [(2, "available"), (4, "unknown")] {
        script(&demo, n, "", &metadata);
        reply["quota"] = json!({"state":state,"reset_at":null,"read_at":110,
            "source":"cache","reason":"partial","complete":false,"windows":[]});
        script(&demo, n + 1, "", &reply);
        let out = repo.aigit(&repo.repo, QUOTA);
        assert_eq!(out["state"], state);
        assert_eq!(
            recorded(&demo, n + 1),
            json!({"version":1,"id":"demo","model":null})
        );
    }
}

#[test]
fn stop_reason_is_bound_to_one_session_and_turn() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let metadata = json!({"version":1,"id":"demo","stop_reason":true});
    let reasons = [
        "quota",
        "rate_limit",
        "network",
        "billing",
        "auth",
        "other",
        "unknown",
    ];
    for (n, reason) in reasons.into_iter().enumerate() {
        let reset = (reason == "quota").then_some(120);
        script(&demo, n * 2, "", &metadata);
        script(
            &demo,
            n * 2 + 1,
            "",
            &json!({"version":1,"id":"demo","ok":true,
            "stop_reason":{"reason":reason,"reset_at":reset}}),
        );
        let state = if reason == "unknown" {
            "unknown"
        } else {
            "known"
        };
        assert_eq!(
            repo.aigit(&repo.repo, STOP),
            json!({"ok":true,"agent":"demo","supported":true,
            "state":state,"reason":reason,"reset_at":reset})
        );
        assert_eq!(
            recorded(&demo, n * 2 + 1),
            json!({"version":1,"id":"demo","session":"s1","turn":"t2"})
        );
    }
    assert_eq!(
        fs::read_to_string(demo.with_extension("1.op")).unwrap(),
        "stop-reason"
    );
    let n = reasons.len() * 2;
    script(&demo, n, "", &metadata);
    script(
        &demo,
        n + 1,
        "",
        &json!({"version":1,"id":"demo","ok":true,"stop_reason":{"reason":"unknown"}}),
    );
    let out = repo.aigit(
        &repo.repo,
        &["agent", "stop-reason", "demo", "s1", "--start", "123"],
    );
    assert_eq!(out["state"], "unknown");
    assert_eq!(out["reset_at"], json!(null));
    assert_eq!(
        recorded(&demo, n + 1),
        json!({"version":1,"id":"demo","session":"s1","start":123})
    );
}

#[test]
fn undeclared_queries_succeed_without_invoking_the_operation() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    for (n, args) in [QUOTA, STOP].into_iter().enumerate() {
        for index in [2 * n, 2 * n + 1] {
            script(&demo, index, "", &json!({"version":1,"id":"demo"}));
        }
        let out = repo.aigit(&repo.repo, args);
        assert_eq!(out["ok"], true);
        assert_eq!(out["supported"], false);
        assert_eq!(out["state"], "unknown");
        assert_eq!(out["reset_at"], json!(null));
        if args == QUOTA {
            assert_eq!(out["reason"], "unsupported");
            assert_eq!(out["windows"], json!([]));
            assert_eq!(out["complete"], false);
            assert!(out["read_at"].is_u64());
        } else {
            assert_eq!(out["reason"], "unknown");
        }
        let plain = repo.aigit_plain(&repo.repo, args, &[], None);
        assert_eq!(plain.code, 0, "{plain:?}");
        assert!(plain.out.contains("不支持"));
    }
    for n in 0..4 {
        assert!(
            fs::read(demo.with_extension(format!("{n}.in")))
                .unwrap()
                .is_empty()
        );
    }
    assert!(!demo.with_extension("4.in").exists());
}

#[test]
fn invalid_inputs_and_bad_replies_are_distinct_from_unsupported() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    for args in [
        &["agent", "quota"][..],
        &["agent", "quota", "demo", "--model"],
        &["agent", "quota", "demo", "--model", "m", "--model", "m2"],
        &[
            "agent",
            "stop-reason",
            "demo",
            "s1",
            "--turn",
            "t1",
            "--start",
            "123",
        ],
        &["agent", "stop-reason", "demo", "s1"],
        &["agent", "stop-reason", "demo", "s1", "--turn", ""],
    ] {
        assert_eq!(
            repo.aigit_raw(&repo.repo, args, &[], None).json["error"],
            "usage"
        );
    }
    assert!(!demo.with_extension("0.in").exists());
    let metadata = json!({"version":1,"id":"demo","quota":true,"stop_reason":true});
    let good = json!({"version":1,"id":"demo","ok":true,"quota":{"state":"available",
        "source":"cache","reason":"ok","read_at":100,"windows":[],"complete":true}});
    let mut replies = vec![];
    for (key, value) in [
        ("version", json!(2)),
        ("id", json!("other")),
        ("ok", json!(null)),
        ("state", json!("other")),
        ("windows", json!([{}])),
        ("read_at", json!("today")),
    ] {
        let mut bad = good.clone();
        if bad.get(key).is_some() {
            bad[key] = value;
        } else {
            bad["quota"][key] = value;
        }
        replies.push((QUOTA, bad, "launch_protocol"));
    }
    let mut incomplete = good.clone();
    incomplete["quota"]["state"] = json!("exhausted");
    incomplete["quota"]["complete"] = json!(false);
    replies.push((QUOTA, incomplete, "launch_protocol"));
    replies.push((
        STOP,
        json!({"version":1,"id":"demo","ok":true,"stop_reason":{"reason":"timeout"}}),
        "launch_protocol",
    ));
    replies.push((
        STOP,
        json!({"version":1,"id":"demo","ok":false,"error":"unavailable","message":"private detail"}),
        "unavailable",
    ));
    for (n, (args, reply, code)) in replies.into_iter().enumerate() {
        script(&demo, n * 2, "", &metadata);
        script(&demo, n * 2 + 1, "", &reply);
        let out = repo.aigit_raw(&repo.repo, args, &[], None);
        assert_ne!(out.code, 0);
        assert_eq!(out.json["error"], code);
        assert!(!out.out.contains("private detail"));
    }
}
