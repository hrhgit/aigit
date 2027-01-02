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
    let input = br#"{"sessions":["s1","s2"],"known":{"s1":"opaque"}}"#;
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
    assert!(recorded(&demo, 1).get("if_revision").is_none());
    assert_eq!(recorded(&demo, 2)["session"], "s2");
    assert!(!demo.with_extension("3.in").exists());
}

#[test]
fn unchanged_requires_the_known_revision_and_adapter_capability() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let mut metadata =
        json!({"version":1,"id":"demo","session_recent":true,"session_recent_batch":true});
    let run = || {
        repo.aigit_raw(
            &repo.repo,
            &["agent", "recent", "demo", "--batch"],
            &[],
            Some(br#"{"sessions":["s1"],"known":{"s1":"cached"}}"#),
        )
        .json
    };
    script(&demo, 0, "", &metadata);
    let read = json!({"version":1,"id":"demo","session":"s1","ok":true,"said":[]});
    fs::write(demo.with_extension("1.out"), format!("{read}\n")).unwrap();
    let first = run();
    assert_eq!(
        first["results"][0],
        json!({"session":"s1","ok":true,"recent":[]}),
        "{first}"
    );
    assert!(recorded(&demo, 1).get("if_revision").is_none());
    metadata["session_recent_revision"] = json!(true);
    script(&demo, 2, "", &metadata);
    let stale = json!({"version":1,"id":"demo","session":"s1","ok":true,"unchanged":true,"revision":"other"});
    fs::write(demo.with_extension("3.out"), format!("{stale}\n")).unwrap();
    assert_eq!(run()["error"], "launch_protocol");
    assert_eq!(recorded(&demo, 3)["if_revision"], "cached");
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
    assert!(batch.json["results"][1].get("revision").is_none());
}

#[test]
fn revisions_follow_the_actual_transcript_session_and_requested_count() {
    let mut repo = initialized();
    let adapter = build_bin(
        Path::new(agent_bin()),
        "aigit-host-codex",
        "aigit-agent-codex",
    );
    repo.config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
    let home = repo.root.join("codex");
    repo.set_env("CODEX_HOME", home.to_str().unwrap());
    let a = "e6a1402b-b6b5-4013-80d8-000000000001";
    let b = "e6a1402b-b6b5-4013-80d8-000000000002";
    let file = home.join(format!("sessions/2027/01/rollout-{a}.jsonl"));
    let archived = home.join(format!("archived_sessions/rollout-{b}.jsonl"));
    let record = |text| {
        format!(
            "{}\n",
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":text}]}})
        )
    };
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::write(&file, record("first")).unwrap();
    fs::hard_link(&file, &archived).unwrap();
    let query = |last, known| {
        let input = json!({"sessions":[b, a],"known":known});
        let batch = repo.aigit_raw(
            &repo.repo,
            &["agent", "recent", "codex", "--batch", "--last", last],
            &[],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(batch.code, 0, "{batch:?}");
        batch.json["results"].clone()
    };
    let initial = query("1", json!({}));
    let rev = initial[1]["revision"].as_str().unwrap();
    assert!(!rev.is_empty());
    assert_eq!(initial[1]["recent"][0]["text"], "first");
    let known = json!({a:rev,b:rev});
    let same = query("1", known.clone());
    assert_eq!(same[0], initial[0]);
    assert_eq!(
        same[1],
        json!({"session":a,"ok":true,"revision":rev,"unchanged":true})
    );
    assert_ne!(query("2", known.clone())[1]["revision"], rev);

    let replacement = file.with_extension("tmp");
    let modified = file.metadata().unwrap().modified().unwrap();
    fs::write(&replacement, record("other")).unwrap();
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(replacement, &file).unwrap();
    let changed = query("1", known);
    assert_eq!(changed[1]["recent"][0]["text"], "other");
    assert_ne!(changed[1]["revision"], rev);
    fs::remove_file(archived).unwrap();
    use std::io::Write;
    fs::File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(record("new").as_bytes())
        .unwrap();
    let next = query(
        "1",
        json!({a:changed[1]["revision"], b:changed[0]["revision"]}),
    );
    assert_eq!(next[0]["error"], "session_not_found");
    assert_eq!(next[1]["recent"][0]["text"], "new");
}
