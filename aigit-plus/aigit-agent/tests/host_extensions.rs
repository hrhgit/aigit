//! External host setup through the real agent entry point, in isolated Git repositories.

use crate::common;

use aigit_agent::extension::{invoke, selected};
use aigit_test_kit::{RunOut, TestRepo};
use serde_json::{Value, json};
#[path = "host_extensions/direct.rs"]
mod direct;
use crate::fixture;
#[path = "host_extensions/identity.rs"]
mod identity;
#[path = "host_extensions/launch.rs"]
mod launch;
#[path = "host_extensions/quota.rs"]
mod quota;
#[path = "host_extensions/recent_batch.rs"]
mod recent_batch;
#[path = "host_extensions/validation.rs"]
mod validation;
use fixture::{recorded, script};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn agent_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent")
}
const LIMIT: Duration = Duration::from_secs(5);

fn repository() -> TestRepo {
    let mut repo = TestRepo::new("aigit-agent", "extensions", agent_bin());
    repo.set_env("TEST_AGENT", agent_bin());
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
        agent_bin(),
        &repo.repo,
        &["host", "setup"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(out.json["version"], 1, "{out:?}");
    assert_eq!(out.json["ok"], out.code == 0, "{out:?}");
    out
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
fn packaged_hosts_are_discovered_and_old_hook_route_is_rejected() {
    let repo = repository();
    let expected = ["claude", "codex", "agy", "dsh"];
    for (id, program) in common::adapters() {
        assert!(program.is_file(), "{id}: {}", program.display());
    }
    let matchers = || {
        repo.exec(
            agent_bin(),
            &repo.repo,
            &["hosts", "--emit-matchers", "--json"],
            &[],
            None,
        )
    };
    let before = matchers();
    assert_eq!(before.code, 0, "{before:?}");
    let out = repo.exec(agent_bin(), &repo.repo, &["hosts", "--json"], &[], None);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json, json!({"ok":true,"hosts":expected}));

    register(&repo, "dsh", &repo.root.join("gone"));
    assert_eq!(matchers().out, before.out);
    let listed_again = repo.exec(agent_bin(), &repo.repo, &["hosts", "--json"], &[], None);
    assert_eq!(listed_again.json, out.json);

    let hook = repo.exec(
        agent_bin(),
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
    assert_eq!(host["written"], false);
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
    for (n, (op, installed, changed)) in [
        ("plan", false, true),
        ("install", true, true),
        ("install", true, false),
        ("check", true, false),
        ("remove_plan", true, true),
        ("remove", false, true),
        ("remove", false, false),
    ]
    .into_iter()
    .enumerate()
    {
        req["op"] = json!(op);
        let expected = reply(&req, "demo", installed, changed);
        script(&demo, n, "", &expected);
        let out = setup(&repo, req.clone());
        assert_eq!(
            out.json,
            json!({"version":1,"ok":true,"hosts":[{
                "id":"demo","ok":true,"message":"done","items":expected["items"],
                "scopes":["project"]
            }]})
        );
        assert_eq!(
            recorded(&demo, n),
            json!({
                "id":"demo","program":demo,"op":op,"version":1,
                "scope":"project","dirs":req["dirs"]
            })
        );
    }
    assert!(!demo.with_extension("7.in").exists());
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
            agent_bin(),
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
    assert!(
        invoke(
            Path::new("relative"),
            "setup",
            &repo.repo,
            &json!({}),
            LIMIT
        )
        .is_err()
    );
}
