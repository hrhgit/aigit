//! External host setup through the real agent entry point, in isolated Git repositories.

mod common;

use aigit_agent::extension::{invoke, selected};
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::{RunOut, TestRepo};
use serde_json::{Value, json};
#[path = "host_extensions/fixture.rs"]
mod fixture;
use fixture::{recorded, script};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_aigit-agent");

fn repository() -> TestRepo {
    let mut repo = TestRepo::new("aigit-agent", "extensions", AGENT);
    repo.set_env("TEST_AGENT", AGENT);
    repo
}

fn adapter(repo: &TestRepo, id: &str) -> PathBuf {
    let program = fixture::adapter(&repo.root, id);
    register(repo, id, &program);
    program
}

fn reply(req: &Value, id: &str, installed: bool, changed: bool) -> Value {
    let items: Vec<_> = req["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|dir| json!({"dir": dir, "installed": installed, "changed": changed, "message":"ok"}))
        .collect();
    json!({
        "version":1, "id":id, "ok":true, "message":"done", "items":items,
        "scopes":["project"], "wake":{"can_wake":false,"checks_idle":false}
    })
}

fn request(repo: &TestRepo, op: &str, hosts: &[&str]) -> Value {
    json!({
        "version": 1, "op": op, "scope": "project",
        "dirs": [repo.repo], "hosts": hosts
    })
}

fn register(repo: &TestRepo, id: &str, program: &Path) {
    repo.git(
        &repo.repo,
        &[
            "config",
            "--local",
            "--add",
            &format!("aigit-agent.host.{id}.path"),
            program.to_str().unwrap(),
        ],
    );
}

fn setup(repo: &TestRepo, input: Value) -> RunOut {
    let out = repo.exec(
        AGENT,
        &repo.repo,
        &["host", "setup"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(out.json["version"], 1, "{out:?}");
    assert_eq!(out.json["ok"], out.code == 0, "{out:?}");
    out
}

#[test]
fn packaged_hosts_are_discovered_and_old_hook_route_is_rejected() {
    let repo = repository();
    let expected = ["claude", "codex", "agy", "dsh"];
    for (id, program) in common::adapters() {
        assert!(program.is_file(), "{id}: {}", program.display());
    }
    let matchers = || {
        repo.exec(
            AGENT,
            &repo.repo,
            &["hosts", "--emit-matchers", "--json"],
            &[],
            None,
        )
    };
    let before = matchers();
    assert_eq!(before.code, 0, "{before:?}");
    let out = repo.exec(AGENT, &repo.repo, &["hosts", "--json"], &[], None);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json, json!({"ok":true,"hosts":expected}));

    register(&repo, "dsh", &repo.root.join("gone"));
    assert_eq!(matchers().out, before.out);
    let listed_again = repo.exec(AGENT, &repo.repo, &["hosts", "--json"], &[], None);
    assert_eq!(listed_again.json, out.json);

    let hook = repo.exec(
        AGENT,
        &repo.repo,
        &["hook", "dsh", "tools/pre-execute"],
        &[],
        Some(br#"{"hook":"tools/pre-execute","dsh_event":"tools/pre-execute","tool_name":"read","tool_input":{}}"#),
    );
    assert_eq!(hook.code, 2, "{hook:?}");
    assert!(hook.out.is_empty(), "{hook:?}");
    assert!(hook.err.contains("hook 已迁入各宿主适配器"), "{hook:?}");
}

#[test]
fn empty_registry_and_missing_program_have_distinct_results() {
    let repo = repository();
    let plan = request(&repo, "plan", &[]);
    let out = setup(&repo, plan.clone());
    assert_eq!(out.json, json!({"version":1, "ok":true, "hosts":[]}));

    register(&repo, "demo", &repo.root.join("missing program"));
    let out = setup(&repo, plan);
    assert_ne!(out.code, 0);
    let host = &out.json["hosts"][0];
    assert_eq!(host["id"], "demo");
    assert_eq!(host["ok"], false);
    assert_eq!(host["items"], json!([]));
    assert!(
        host["message"]
            .as_str()
            .unwrap()
            .contains("missing program")
    );
}

#[test]
fn one_batch_per_step_preserves_directories_and_removes_only_the_selected_host() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let other = adapter(&repo, "other");
    let before = fs::read(repo.repo.join(".git/config")).unwrap();
    let mut req = request(&repo, "plan", &["demo"]);
    let second = repo.root.join("work dir");
    fs::create_dir(&second).unwrap();
    req["dirs"] = json!([second, repo.repo]);
    let mut n = 0;
    for (op, installed, changed) in [
        ("plan", false, true),
        ("install", true, true),
        ("install", true, false),
        ("check", true, false),
        ("remove_plan", true, true),
        ("remove", false, true),
        ("remove", false, false),
    ] {
        req["op"] = json!(op);
        let mut steps = vec![];
        if op == "install" || op == "remove" {
            let plan = if op == "install" {
                "plan"
            } else {
                "remove_plan"
            };
            steps.push(plan);
            script(
                &demo,
                n,
                "",
                &reply(&req, "demo", installed != changed, changed),
            );
        }
        let expected = reply(&req, "demo", installed, changed);
        script(&demo, n + steps.len(), "", &expected);
        steps.push(op);
        let out = setup(&repo, req.clone());
        assert_eq!(
            out.json,
            json!({"version":1,"ok":true,"hosts":[{
                "id":"demo","ok":true,"message":"done","items":expected["items"],
                "scopes":["project"]
            }]})
        );
        for step in steps {
            assert_eq!(
                recorded(&demo, n),
                json!({
                    "id":"demo","program":demo,"op":step,"version":1,
                    "scope":"project","dirs":req["dirs"]
                })
            );
            n += 1;
        }
    }
    assert!(!demo.with_extension(format!("{n}.in")).exists());
    assert!(!other.with_extension("0.in").exists());
    assert_eq!(before, fs::read(repo.repo.join(".git/config")).unwrap());
}

#[test]
fn former_builtin_host_names_are_valid_extension_ids() {
    let repo = repository();
    let req = request(&repo, "plan", &["agy", "dsh"]);
    let agy = adapter(&repo, "agy");
    let dsh = adapter(&repo, "dsh");
    script(&agy, 0, "", &reply(&req, "agy", false, true));
    script(&dsh, 0, "", &reply(&req, "dsh", false, true));

    let out = setup(&repo, req);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["hosts"].as_array().unwrap().len(), 2, "{out:?}");
    assert_eq!(out.json["hosts"][0]["id"], "agy");
    assert_eq!(out.json["hosts"][0]["ok"], true);
    assert_eq!(out.json["hosts"][1]["id"], "dsh");
    assert_eq!(out.json["hosts"][1]["ok"], true);
    assert_eq!(recorded(&agy, 0)["op"], "plan");
    assert_eq!(recorded(&dsh, 0)["op"], "plan");
}

#[test]
fn invalid_registration_is_isolated_and_never_falls_back_to_path() {
    let repo = repository();
    let good = adapter(&repo, "good");
    let missing = adapter(&repo, "lost");
    let fallback = repo.link_bin(&good, "aigit-agent-lost");
    fs::remove_file(missing).unwrap();
    let duplicate = adapter(&repo, "duplicate");
    register(&repo, "duplicate", &duplicate);
    for id in ["-bad", "_bad", "Bad", "7wrong", "two.words"] {
        register(&repo, id, &good);
    }
    register(&repo, "relative", Path::new("aigit-agent-good"));
    repo.append_gitconfig("[aigit-agent \"host.outside\"]\npath = /never\n");
    let req = request(&repo, "plan", &[]);
    script(&good, 0, "", &reply(&req, "good", false, true));
    let out = setup(&repo, req);
    assert_ne!(out.code, 0);
    let hosts = out.json["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 9, "{out:?}");
    for host in hosts {
        assert_eq!(host["ok"], host["id"] == "good", "{host}");
        assert_ne!(host["id"], "outside");
        assert!(!host["message"].as_str().unwrap().is_empty());
    }
    assert!(!fallback.with_extension("0.in").exists());
    assert!(!duplicate.with_extension("0.in").exists());
    assert_eq!(recorded(&good, 0)["id"], "good");
    assert!(!good.with_extension("1.in").exists());
}

#[test]
fn invalid_request_fails_before_invoking_any_host() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    for (field, value) in [
        ("version", json!(2)),
        ("scope", json!("local")),
        ("scope", json!({"global":null})),
        ("op", json!("update")),
        ("op", json!({"install":null})),
        ("dirs", json!(["relative"])),
        ("dirs", json!([repo.repo, repo.repo])),
        ("hosts", json!(["demo", "demo"])),
        ("hosts", json!(null)),
    ] {
        let mut req = request(&repo, "install", &[]);
        req[field] = value;
        let out = setup(&repo, req);
        assert_ne!(out.code, 0);
        assert_eq!(out.json["hosts"], json!([]));
        assert!(out.json["message"].is_string());
    }
    assert!(!demo.with_extension("0.in").exists());
}

#[test]
fn missing_fields_positional_arrays_or_multiple_requests_are_global_errors() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let mut req = request(&repo, "install", &["demo"]);
    let mut invalid = vec![
        format!("{req}\n{req}"),
        json!([1, "install", "project", [repo.repo], ["demo"]]).to_string(),
        "{".to_owned(),
    ];
    req.as_object_mut().unwrap().remove("version");
    invalid.push(req.to_string());
    for text in invalid {
        let out = repo.exec(
            AGENT,
            &repo.repo,
            &["host", "setup"],
            &[],
            Some(text.as_bytes()),
        );
        assert_ne!(out.code, 0);
        assert_eq!(out.json["version"], 1, "{out:?}");
        assert_eq!(out.json["ok"], false);
        assert_eq!(out.json["hosts"], json!([]), "{out:?}");
        assert!(out.json["message"].is_string());
    }
    assert!(!demo.with_extension("0.in").exists());
}

#[test]
fn selection_never_probes_or_falls_back_and_checks_both_id_boundaries() {
    let repo = repository();
    let demo = adapter(&repo, "x");
    assert_eq!(selected(&repo.repo, "x").unwrap(), demo);
    let longest = "a-01".repeat(12);
    register(&repo, &longest, &demo);
    assert_eq!(selected(&repo.repo, &longest).unwrap(), demo);
    for id in ["_x", "X", "a/b", &format!("{longest}x")] {
        register(&repo, id, &demo);
        assert!(selected(&repo.repo, id).is_err(), "{id}");
    }
    register(&repo, "dir", &repo.repo);
    assert!(selected(&repo.repo, "dir").is_err());
    assert!(selected(&repo.repo, "missing").is_err());
    assert!(!demo.with_extension("0.in").exists());
    fs::remove_file(&demo).unwrap();
    assert!(selected(&repo.repo, "x").is_err());
    assert!(invoke(Path::new("relative"), "setup", &repo.repo, &json!({})).is_err());
}

fn failed_host(out: &RunOut, index: usize, id: &str) -> String {
    assert_ne!(out.code, 0, "{out:?}");
    let host = &out.json["hosts"][index];
    assert_eq!(host["id"], id);
    assert_eq!(host["ok"], false);
    assert_eq!(host["items"], json!([]));
    let reason = host["message"].as_str().unwrap();
    assert!(!reason.is_empty());
    reason.to_string()
}

#[test]
fn preflight_rejects_incomplete_or_incompatible_replies_before_writing() {
    let repo = repository();
    let mut req = request(&repo, "install", &[]);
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
        assert_eq!(recorded(program, 0)["op"], "plan");
        assert!(!program.with_extension("1.in").exists(), "{id} executed");
    }
}

#[test]
fn global_scope_requires_both_request_and_declaration_and_pairs_each_original_dir() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let mut req = request(&repo, "install", &[]);
    req["scope"] = json!("global");
    req["dirs"] = json!([repo.root, repo.repo]);
    let mut before = reply(&req, "demo", false, true);
    script(&demo, 0, "", &before);
    failed_host(&setup(&repo, req.clone()), 0, "demo");
    assert!(!demo.with_extension("1.in").exists());
    before["scopes"] = json!(["project", "global"]);
    before["affects"] = json!(["/tmp/cfg.json", "/tmp/cfg.json"]);
    script(&demo, 1, "", &before);
    let mut after = reply(&req, "demo", true, true);
    after["scopes"] = json!(["global", "project"]);
    after["affects"] = json!(["/tmp/cfg.json", "/tmp/cfg.json"]);
    after["items"][0]["changed"] = json!(false);
    let expected = after["items"].clone();
    after["items"].as_array_mut().unwrap().reverse();
    script(&demo, 2, "", &after);
    let out = setup(&repo, req);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["hosts"][0]["items"], expected);
    assert_eq!(out.json["hosts"][0]["scopes"], json!(["global", "project"]));
    assert_eq!(out.json["hosts"][0]["affects"], json!(["/tmp/cfg.json"]));
    assert_eq!(recorded(&demo, 1)["scope"], "global");
    assert_eq!(recorded(&demo, 2)["scope"], "global");
}

#[test]
fn recheck_registration_and_file_identity_between_plan_and_execution() {
    for mode in ["reconfigure", "replace"] {
        let mut repo = repository();
        let demo = adapter(&repo, "demo");
        let replacement = repo.link_bin(&demo, "replacement");
        repo.set_env("TEST_REPLACEMENT", replacement.to_str().unwrap());
        let req = request(&repo, "remove", &["demo"]);
        script(&demo, 0, mode, &reply(&req, "demo", true, true));
        let out = setup(&repo, req);
        let error = failed_host(&out, 0, "demo");
        assert!(error.contains("预演后发生变化"), "{error}");
        assert_eq!(recorded(&demo, 0)["op"], "remove_plan");
        assert!(!demo.with_extension("1.in").exists());
        assert!(!replacement.with_extension("0.in").exists());
    }
}

#[test]
fn verify_execution_and_keep_other_results_even_when_a_program_exits_nonzero() {
    let repo = repository();
    let ids = ["wrong", "changed", "error", "missing", "good"];
    let req = request(&repo, "remove", &ids);
    for id in ids {
        if id == "missing" {
            continue;
        }
        let program = adapter(&repo, id);
        let before = reply(&req, id, true, true);
        script(&program, 0, "", &before);
        let mut after = reply(&req, id, false, true);
        match id {
            "wrong" => after["items"][0]["installed"] = json!(true),
            "changed" => after["wake"]["can_wake"] = json!(true),
            "error" => after["message"] = json!("restore local settings"),
            _ => {}
        }
        script(&program, 1, id, &after);
    }
    let out = setup(&repo, req);
    failed_host(&out, 0, "wrong");
    failed_host(&out, 1, "changed");
    let message = failed_host(&out, 2, "error");
    assert!(
        message.contains("23") && message.contains("restore local settings"),
        "{message}"
    );
    failed_host(&out, 3, "missing");
    assert_eq!(out.json["hosts"][4]["ok"], true);
    assert_eq!(out.json["hosts"][4]["id"], "good");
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
fn setup_and_connect_serialize_the_same_hosts_preflight_and_write() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let req = request(&repo, "install", &["demo"]);
    let lock = repo.repo.join(".git/aigit-agent-host-demo.lock");
    script(&demo, 0, "", &reply(&req, "demo", false, true));
    assert_eq!(setup(&repo, request(&repo, "plan", &["demo"])).code, 0);
    assert!(!lock.exists(), "read-only setup wrote a lock file");
    script(&demo, 1, "pause", &reply(&req, "demo", false, true));
    script(&demo, 2, "", &reply(&req, "demo", true, true));
    for i in 3..=4 {
        script(&demo, i, "", &reply(&req, "demo", true, false));
    }
    std::thread::scope(|s| {
        let first = s.spawn(|| setup(&repo, req.clone()));
        aigit_plugin_kit::testing::wait_until("first preflight", Duration::from_secs(4), || {
            demo.with_extension("1.ready").exists()
        });
        let busy = aigit_plugin_kit::fsutil::probe_lock_busy(&lock).unwrap();
        let second = s.spawn(|| setup(&repo, req.clone()));
        fs::write(demo.with_extension("1.go"), b"").unwrap();
        assert!(busy, "the preflight must already hold the host lock");
        for job in [first, second] {
            let result = job.join().unwrap();
            assert_eq!(result.code, 0, "{result:?}");
        }
    });
    for (i, op) in ["plan", "install", "plan", "install"].iter().enumerate() {
        assert_eq!(recorded(&demo, i + 1)["op"], *op);
    }
    assert!(!aigit_plugin_kit::fsutil::probe_lock_busy(&lock).unwrap());
}

#[test]
fn a_slow_preflight_can_wait_for_another_hosts_install() {
    let repo = repository();
    let req = request(&repo, "install", &["slow", "good"]);
    for (id, mode) in [("slow", "wait-for-peer"), ("good", "")] {
        let program = adapter(&repo, id);
        script(&program, 0, mode, &reply(&req, id, false, true));
        script(&program, 1, "", &reply(&req, id, true, true));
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
    assert_eq!(invoke(&demo, "setup", &repo.repo, &input).unwrap(), input);
    assert_eq!(recorded(&demo, 0), input);
    script(&demo, 1, "early", &Value::Null);
    let error = invoke(&demo, "setup", &repo.repo, &input).unwrap_err();
    assert!(
        error.contains("24") && error.contains("cannot read settings"),
        "{error}"
    );
    fs::remove_file(demo.with_extension("1.mode")).unwrap();
    fs::write(demo.with_extension("1.out"), "{} {}").unwrap();
    assert!(
        invoke(&demo, "setup", &repo.repo, &json!({}))
            .unwrap_err()
            .contains("JSON")
    );
}

#[test]
fn timeout_covers_a_blocked_writer_and_kills_processes_without_losing_peer_results() {
    let repo = repository();
    let mut req = request(&repo, "install", &["blocked", "stall", "good"]);
    req["dirs"] = json!([repo.repo.join("x".repeat(1024 * 1024))]);
    let blocked = adapter(&repo, "blocked");
    let stall = adapter(&repo, "stall");
    let good = adapter(&repo, "good");
    script(&blocked, 0, "hold-stdin", &Value::Null);
    script(&stall, 0, "stall", &Value::Null);
    script(&good, 0, "", &reply(&req, "good", false, true));
    script(&good, 1, "", &reply(&req, "good", true, true));
    let start = Instant::now();
    let out = setup(&repo, req);
    assert!(start.elapsed() < Duration::from_secs(15));
    for (i, (id, program)) in [("blocked", blocked), ("stall", stall)].iter().enumerate() {
        let message = failed_host(&out, i, id);
        assert!(message.contains("超时"), "{message}");
        let pid = fs::read_to_string(program.with_extension("0.pid"))
            .unwrap()
            .parse()
            .unwrap();
        aigit_plugin_kit::testing::wait_until("host exits", Duration::from_secs(2), || {
            !platform::is_process_alive(pid)
        });
    }
    assert_eq!(out.json["hosts"][2]["ok"], true);
    assert_eq!(recorded(&good, 1)["op"], "install");
}
