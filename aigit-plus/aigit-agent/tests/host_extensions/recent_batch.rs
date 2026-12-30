use super::{adapter, agent_bin, launch::initialized, recorded, script};
use aigit_test_kit::build_bin;
use serde_json::{Value, json};
use std::{fs, path::Path};

#[test]
fn reuses_one_host_and_preserves_individual_results() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let metadata =
        json!({"version":1,"id":"demo","session_recent":true,"session_recent_batch":true});
    let said = json!([{"at":5,"who":"agent","text":"on it"}]);
    let read = json!({"version":1,"id":"demo","session":"s1","ok":true,"said":said});
    let missing = json!({"version":1,"id":"demo","session":"s2","ok":false,"error":"session_not_found","message":"gone"});
    let query = || {
        repo.aigit_raw(
            &repo.repo,
            &["agent", "recent", "demo", "--batch", "--last", "3"],
            &[],
            Some(br#"{"sessions":["s1","s2"]}"#),
        )
    };
    script(&demo, 0, "", &metadata);
    fs::write(demo.with_extension("1.out"), format!("{read}\n{missing}\n")).unwrap();
    let out = query();
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.json,
        json!({"ok":true,"agent":"demo","results":[
            {"ok":true,"session":"s1","recent":said},
            {"ok":false,"session":"s2","error":"session_not_found","message":"gone"}
        ]})
    );
    assert_eq!(
        fs::read_to_string(demo.with_extension("1.op")).unwrap(),
        "recent-batch"
    );
    let frames = fs::read_to_string(demo.with_extension("1.in")).unwrap();
    let requests: Vec<Value> = frames
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        requests,
        ["s1", "s2"].map(|session| json!({"version":1,"id":"demo","session":session,"last":3}))
    );
    assert!(!demo.with_extension("2.in").exists());

    // A misplaced row must not become activity for the wrong session.
    script(&demo, 2, "", &metadata);
    fs::write(demo.with_extension("3.out"), format!("{missing}\n{read}\n")).unwrap();
    assert_eq!(query().json["error"], "launch_protocol");
}

#[test]
fn only_uses_the_declared_capability() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    script(
        &demo,
        0,
        "",
        &json!({"version":1,"id":"demo","session_recent":true}),
    );
    script(
        &demo,
        1,
        "",
        &json!({"version":1,"id":"demo","ok":false,"error":"unknown","message":"gone"}),
    );
    script(
        &demo,
        2,
        "",
        &json!({"version":1,"id":"demo","ok":true,"said":[]}),
    );
    let run = |extra: &[&str], input: &[u8]| {
        let args = [&["agent", "recent", "demo", "--batch"][..], extra].concat();
        repo.aigit_raw(&repo.repo, &args, &[], Some(input)).json
    };
    let input = br#"{"sessions":["s1","s2"]}"#;
    assert_eq!(run(&["s1"], input)["error"], "usage");
    assert_eq!(run(&["--find", "marker"], input)["error"], "usage");
    assert_eq!(run(&[], br#"{"sessions":[" "]}"#)["error"], "usage");
    assert_eq!(run(&[], br#"[["s1"]]"#)["error"], "usage");
    assert!(!demo.with_extension("0.in").exists());
    let out = run(&[], input);
    assert_eq!(
        out["results"],
        json!([
            {"session":"s1","ok":false,"error":"unknown","message":"gone"},
            {"session":"s2","ok":true,"recent":[]}
        ]),
        "{out}"
    );
    assert_eq!(recorded(&demo, 1)["session"], "s1");
    assert_eq!(recorded(&demo, 2)["session"], "s2");
    assert!(!demo.with_extension("3.in").exists());
}

#[test]
fn bundled_host_preserves_the_single_session_output() {
    let mut repo = initialized();
    let adapter = build_bin(
        Path::new(agent_bin()),
        "aigit-host-codex",
        "aigit-agent-codex",
    );
    repo.config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
    let home = repo.root.join("codex");
    repo.set_env("CODEX_HOME", home.to_str().unwrap());
    let id = "e6a1402b-b6b5-4013-80d8-000000000001";
    let record = json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"test"}]}});
    repo.write(
        &home,
        &format!("sessions/rollout-{id}.jsonl"),
        &record.to_string(),
    );
    let one = repo.aigit(&repo.repo, &["agent", "recent", "codex", id]);
    assert_eq!(one["recent"][0]["text"], "test");
    let input = json!({"sessions":["missing", id]});
    let batch = repo.aigit_raw(
        &repo.repo,
        &["agent", "recent", "codex", "--batch"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(batch.code, 0, "{batch:?}");
    assert_eq!(batch.json["results"][0]["error"], "session_not_found");
    assert_eq!(batch.json["results"][1]["recent"], one["recent"]);
}
