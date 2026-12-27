use super::{LIMIT, adapter, failed_host, reply, repository, request, setup};
use crate::fixture::{recorded, script};
use aigit_agent::extension::invoke;
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn preflight_and_install_reject_incomplete_or_incompatible_replies() {
    let repo = repository();
    let mut req = request(&repo, "plan", &[]);
    req["dirs"] = json!([repo.repo, repo.root]);
    let mut examples = Vec::new();
    for field in ["version", "id", "ok", "message", "items", "wake", "scopes"] {
        let mut bad = reply(&req, "placeholder", false, true);
        bad.as_object_mut().unwrap().remove(field);
        examples.push(bad);
    }
    for (field, value) in [
        ("/version", json!(2)),
        ("/id", json!("different")),
        ("/ok", json!(false)),
        ("/scopes", json!(["global"])),
        ("/scopes", json!(["project", "unknown"])),
        ("/scopes", json!([{"project":null}])),
        ("/wake", json!({"can_wake":false})),
        ("/wake", json!([true, false])),
        ("/items/0", json!([repo.repo, false, true, "ok"])),
        ("/wake/checks_idle", json!("false")),
        ("/items", json!([])),
        ("/items/0/dir", json!(repo.root)),
        ("/items/0/dir", json!("unknown")),
        ("/items/0/installed", json!(0)),
        ("/items/0/changed", json!(null)),
    ] {
        let mut bad = reply(&req, "placeholder", false, true);
        *bad.pointer_mut(field).unwrap() = value;
        examples.push(bad);
    }
    for bad_affects in [
        json!(null),
        json!("path"),
        json!([""]),
        json!(["a\0b"]),
        json!([1]),
    ] {
        let mut bad = reply(&req, "placeholder", false, true);
        bad["affects"] = bad_affects;
        examples.push(bad);
    }
    for field in ["dir", "installed", "changed", "message"] {
        let mut bad = reply(&req, "placeholder", false, true);
        bad["items"][0].as_object_mut().unwrap().remove(field);
        examples.push(bad);
    }
    let mut programs = Vec::new();
    for (index, mut bad) in examples.into_iter().enumerate() {
        let id = format!("demo-{index:02}");
        let program = adapter(&repo, &id);
        if bad["id"] == "placeholder" {
            bad["id"] = json!(id);
        }
        script(&program, 0, "", &bad);
        programs.push((id, program));
    }
    let out = setup(&repo, req);
    for (i, (id, program)) in programs.iter().enumerate() {
        failed_host(&out, i, id);
        assert_eq!(out.json["hosts"][i]["written"], false, "{id}");
        assert_eq!(recorded(program, 0)["op"], "plan");
        assert!(!program.with_extension("1.in").exists(), "{id} re-invoked");
    }
}

#[test]
fn install_forwards_structured_written_flag_on_adapter_failures() {
    let repo = repository();
    let req = request(&repo, "install", &["pre", "post", "legacy", "malformed"]);
    let pre = adapter(&repo, "pre");
    let post = adapter(&repo, "post");
    let legacy = adapter(&repo, "legacy");
    let malformed = adapter(&repo, "malformed");
    script(
        &pre,
        0,
        "error",
        &json!({"version":1,"id":"pre","ok":false,"written":false,"message":"blocked before write","items":[]}),
    );
    script(
        &post,
        0,
        "error",
        &json!({"version":1,"id":"post","ok":false,"written":true,"message":"failed after write","items":[]}),
    );
    script(
        &legacy,
        0,
        "error",
        &json!({"version":1,"id":"legacy","ok":false,"message":"legacy failure","items":[]}),
    );
    let mut bad = reply(&req, "malformed", true, true);
    bad.as_object_mut().unwrap().remove("scopes");
    script(&malformed, 0, "", &bad);

    let out = setup(&repo, req);
    for (i, (id, expected_written, program)) in [
        ("pre", false, &pre),
        ("post", true, &post),
        ("legacy", true, &legacy),
        ("malformed", true, &malformed),
    ]
    .into_iter()
    .enumerate()
    {
        failed_host(&out, i, id);
        assert_eq!(
            out.json["hosts"][i]["written"], expected_written,
            "{id}: {}",
            out.json["hosts"][i]
        );
        assert_eq!(recorded(program, 0)["op"], "install");
        assert!(!program.with_extension("1.in").exists(), "{id} ran twice");
    }
}

#[test]
fn global_scope_requires_both_request_and_declaration_and_pairs_each_original_dir() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let mut req = request(&repo, "install", &[]);
    req["scope"] = json!("global");
    req["dirs"] = json!([repo.root, repo.repo]);
    let before = reply(&req, "demo", false, true);
    script(&demo, 0, "", &before);
    failed_host(&setup(&repo, req.clone()), 0, "demo");
    assert!(!demo.with_extension("1.in").exists());

    let mut after = reply(&req, "demo", true, true);
    after["scopes"] = json!(["global", "project"]);
    after["affects"] = json!(["/tmp/cfg.json", "/tmp/cfg.json"]);
    after["items"][0]["changed"] = json!(false);
    let expected = after["items"].clone();
    after["items"].as_array_mut().unwrap().reverse();
    script(&demo, 1, "", &after);
    let out = setup(&repo, req);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["hosts"][0]["items"], expected);
    assert_eq!(out.json["hosts"][0]["scopes"], json!(["global", "project"]));
    assert_eq!(out.json["hosts"][0]["affects"], json!(["/tmp/cfg.json"]));
    assert_eq!(recorded(&demo, 1)["scope"], "global");
    assert_eq!(recorded(&demo, 1)["op"], "install");
    assert!(!demo.with_extension("2.in").exists());
}

#[test]
fn recheck_registration_after_acquiring_host_lock() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let replacement = repo.link_bin(&demo, "replacement");
    let req = request(&repo, "remove", &["demo"]);
    let lock = repo.repo.join(".git/aigit-agent-host-demo.lock");
    let guard =
        aigit_plugin_kit::fsutil::try_lock_exclusive_checked_within(&lock, Duration::from_secs(2))
            .unwrap()
            .expect("test holds host lock");
    let out = std::thread::scope(|s| {
        let job = s.spawn(|| setup(&repo, req));
        std::thread::sleep(Duration::from_millis(150));
        repo.git(
            &repo.repo,
            &[
                "config",
                "--local",
                "aigit-agent.host.demo.path",
                replacement.to_str().unwrap(),
            ],
        );
        drop(guard);
        job.join().unwrap()
    });
    let error = failed_host(&out, 0, "demo");
    assert_eq!(out.json["hosts"][0]["written"], false);
    assert!(error.contains("等待装卸时发生变化"), "{error}");
    assert!(!demo.with_extension("0.in").exists());
    assert!(!replacement.with_extension("0.in").exists());
}

#[test]
fn verify_execution_and_keep_other_results_even_when_a_program_exits_nonzero() {
    let repo = repository();
    let ids = ["wrong", "invalid", "preflight", "error", "missing", "good"];
    let req = request(&repo, "remove", &ids);
    for id in ids {
        if id == "missing" {
            continue;
        }
        let program = adapter(&repo, id);
        let mut after = reply(&req, id, false, true);
        let mode = match id {
            "wrong" => {
                after["items"][0]["installed"] = json!(true);
                ""
            }
            "invalid" => {
                after["wake"] = json!({"can_wake": true});
                ""
            }
            "preflight" => {
                after = json!({
                    "version":1,"id":id,"ok":false,"written":false,
                    "message":"blocked before remove","items":[]
                });
                "error"
            }
            "error" => {
                after["message"] = json!("restore local settings");
                "error"
            }
            _ => "",
        };
        script(&program, 0, mode, &after);
    }
    let out = setup(&repo, req);
    failed_host(&out, 0, "wrong");
    assert_eq!(out.json["hosts"][0]["written"], true);
    failed_host(&out, 1, "invalid");
    assert_eq!(out.json["hosts"][1]["written"], true);
    failed_host(&out, 2, "preflight");
    assert_eq!(out.json["hosts"][2]["written"], false);
    let message = failed_host(&out, 3, "error");
    assert_eq!(out.json["hosts"][3]["written"], true);
    assert!(
        message.contains("23") && message.contains("restore local settings"),
        "{message}"
    );
    failed_host(&out, 4, "missing");
    assert_eq!(out.json["hosts"][4]["written"], false);
    assert_eq!(out.json["hosts"][5]["ok"], true);
    assert_eq!(out.json["hosts"][5]["id"], "good");
}

#[test]
fn recursion_is_reported_without_starting_another_adapter() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let req = request(&repo, "install", &["demo"]);
    script(&demo, 0, "recurse", &req);
    let out = setup(&repo, req);
    let message = failed_host(&out, 0, "demo");
    assert!(
        message.contains("递归") && message.contains("aigit-agent-demo"),
        "{message}"
    );
    assert!(!demo.with_extension("1.in").exists());
}

#[test]
fn setup_and_connect_serialize_the_same_hosts_writes() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let req = request(&repo, "install", &["demo"]);
    let lock = repo.repo.join(".git/aigit-agent-host-demo.lock");
    script(&demo, 0, "", &reply(&req, "demo", false, true));
    assert_eq!(setup(&repo, request(&repo, "plan", &["demo"])).code, 0);
    assert!(!lock.exists(), "read-only setup wrote a lock file");
    script(&demo, 1, "pause", &reply(&req, "demo", true, true));
    script(&demo, 2, "", &reply(&req, "demo", true, false));
    std::thread::scope(|s| {
        let first = s.spawn(|| setup(&repo, req.clone()));
        aigit_plugin_kit::testing::wait_until("first install", Duration::from_secs(4), || {
            demo.with_extension("1.ready").exists()
        });
        let busy = aigit_plugin_kit::fsutil::probe_lock_busy(&lock).unwrap();
        let second = s.spawn(|| setup(&repo, req.clone()));
        fs::write(demo.with_extension("1.go"), b"").unwrap();
        assert!(busy, "install must hold the host lock");
        for job in [first, second] {
            let result = job.join().unwrap();
            assert_eq!(result.code, 0, "{result:?}");
        }
    });
    assert_eq!(recorded(&demo, 1)["op"], "install");
    assert_eq!(recorded(&demo, 2)["op"], "install");
    assert!(!demo.with_extension("3.in").exists());
    assert!(!aigit_plugin_kit::fsutil::probe_lock_busy(&lock).unwrap());
}

#[test]
fn a_slow_host_can_wait_for_another_hosts_install() {
    let repo = repository();
    let req = request(&repo, "install", &["slow", "good"]);
    for (id, mode) in [("slow", "wait-for-peer"), ("good", "")] {
        let program = adapter(&repo, id);
        script(&program, 0, mode, &reply(&req, id, true, true));
    }
    let out = setup(&repo, req);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["hosts"][0]["id"], "slow");
    assert_eq!(out.json["hosts"][1]["id"], "good");
}

#[test]
fn invocation_drains_both_outputs_while_writing_and_requires_one_json_result() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let input = json!({"text":"x".repeat(1024*1024)});
    script(&demo, 0, "pipes", &input);
    assert_eq!(
        invoke(&demo, "setup", &repo.repo, &input, LIMIT).unwrap(),
        input
    );
    assert_eq!(recorded(&demo, 0), input);
    script(&demo, 1, "early", &Value::Null);
    let error = invoke(&demo, "setup", &repo.repo, &input, LIMIT)
        .unwrap_err()
        .message;
    assert!(
        error.contains("24") && error.contains("cannot read settings"),
        "{error}"
    );
    fs::remove_file(demo.with_extension("1.mode")).unwrap();
    fs::write(demo.with_extension("1.out"), "{} {}").unwrap();
    assert!(
        invoke(&demo, "setup", &repo.repo, &json!({}), LIMIT)
            .unwrap_err()
            .message
            .contains("JSON")
    );
}

#[test]
fn timeout_covers_a_blocked_writer_and_kills_the_process_tree() {
    let repo = repository();
    let input = json!({"text":"x".repeat(1024*1024)});
    for (id, mode) in [("blocked", "hold-stdin"), ("stall", "stall")] {
        let program = adapter(&repo, id);
        script(&program, 0, mode, &Value::Null);
        let limit = Duration::from_secs(1);
        let start = Instant::now();
        let error = invoke(&program, "setup", &repo.repo, &input, limit).unwrap_err();
        assert!((limit..LIMIT).contains(&start.elapsed()), "{id}");
        assert!(error.started && error.reply.is_none(), "{error:?}");
        assert!(error.message.contains("超时"), "{error:?}");
        let pid = fs::read_to_string(program.with_extension("0.pid"))
            .unwrap()
            .parse()
            .unwrap();
        aigit_plugin_kit::testing::wait_until("host exits", Duration::from_secs(2), || {
            !platform::is_process_alive(pid)
        });
    }
}

/// Claude Code for Windows takes about seven seconds to install its plugin.
#[test]
fn an_install_slower_than_other_host_calls_still_succeeds() {
    let repo = repository();
    let req = request(&repo, "install", &["demo"]);
    let demo = adapter(&repo, "demo");
    script(&demo, 0, "slow", &reply(&req, "demo", true, true));
    let out = setup(&repo, req);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["hosts"][0]["items"][0]["installed"], true);
}
