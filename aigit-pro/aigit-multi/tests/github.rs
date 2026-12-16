//! 临时 Git 远端 + gh 协议替身。用 Git 的 insteadOf 只访问临时裸仓库。
mod common;
use aigit_plugin_kit::testing::{RunOut, build_bin};
use common::{Cluster, MULTI, Machine, has_alarm};
use serde_json::{Value, json};
use std::{fs, path::Path};

const URL: &str = "https://github.com/owner/private.git";
const SCRIPT: &str = r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
printf '%s %s\n' "$5" "$6" >> requests
respond() { printf "HTTP/2.0 %s\r\nContent-Type: application/json\r\n\r\n%s\n" "$1" "$2"; }
case "$5 $6" in
    'GET user') respond 200 '{"login":"owner"}' ;;
    'GET repos/owner/private')
        if test -f created; then respond 200 "$(cat created)"; else respond 404 '{}'; exit 1; fi ;;
    'POST user/repos')
        cat > create-input
        printf '%s' '{"private":true,"permissions":{"push":true,"admin":true}}' > created
        respond 201 "$(cat created)" ;;
    'GET repos/owner/private/rulesets?'*)
        if test -f policy; then printf '[[{"id":17,"name":"aigit main"}]]'; else printf '[[]]'; fi ;;
    'POST repos/owner/private/rulesets')
        cat > policy
        respond 201 '{"id":17}' ;;
    'GET repos/owner/private/rulesets/17') respond 200 "$(cat policy)" ;;
    'GET repos/owner/private/commits/'*'/check-runs?'*) cat checks ;;
    *) printf '%s\n' "$*" >&2; exit 2 ;;
esac
"#;

fn setup(m: &Machine, extra: &[&str]) -> RunOut {
    let mut args = vec![
        "github",
        "setup",
        "owner/private",
        "--create",
        "--protect",
        "--json",
    ];
    args.extend_from_slice(extra);
    m.inner
        .aigit_plain(m.repo(), &args, &[("AIGIT_NO_RUNNER", "1")], None)
}

fn prepare(m: &Machine, c: &Cluster) {
    m.inner.link_bin(
        build_bin(Path::new(MULTI), "aigit-github", "aigit-github"),
        "aigit-github",
    );
    m.inner.write_exec(m.inner.bin_dir.join("gh"), SCRIPT);
    m.inner.git(m.repo(), &["remote", "set-url", "origin", URL]);
    m.inner.git(
        m.repo(),
        &[
            "config",
            &format!("url.{}.insteadOf", c.remote.to_str().unwrap()),
            URL,
        ],
    );
    m.config("aigit-multi.pushInterval", "0");
    save(m, "checks", json!([{"check_runs":[]}]));
}

fn save(m: &Machine, file: &str, value: Value) {
    fs::write(m.inner.bin_dir.join(file), value.to_string()).unwrap();
}

fn read(m: &Machine, file: &str) -> Value {
    serde_json::from_slice(&fs::read(m.inner.bin_dir.join(file)).unwrap()).unwrap()
}

fn check_run(id: u64, sha: &str, app: u64, result: &str) -> Value {
    json!({"id":id,"app":{"id":app},"head_sha":sha,"name":"ci","status":"completed","conclusion":result})
}

const CHECK: &[&str] = &["--check", "ci", "--app-id", "17"];

#[test]
fn a_fresh_clone_can_join_without_a_center_or_an_existing_remote() {
    let c = Cluster::new("github-fresh", &["client"]);
    let m = &c.machines[0];
    prepare(m, &c);
    let fresh = m.inner.root.join("fresh clone");
    m.inner.git(
        &m.inner.root,
        &[
            "clone",
            "-q",
            m.repo().to_str().unwrap(),
            fresh.to_str().unwrap(),
        ],
    );
    m.inner.git(&fresh, &["remote", "remove", "origin"]);
    m.inner.git(
        &fresh,
        &[
            "config",
            &format!("url.{}.insteadOf", c.remote.to_str().unwrap()),
            URL,
        ],
    );
    let cli = |args: &[&str]| {
        m.inner.aigit_plain(
            &fresh,
            args,
            &[("AIGIT_NO_RUNNER", "1"), ("GIT_ALLOW_PROTOCOL", "file")],
            None,
        )
    };
    let config = fs::read(fresh.join(".git/config")).unwrap();
    let preview = cli(&[
        "github",
        "setup",
        "owner/private",
        "--create",
        "-n",
        "--json",
    ]);
    assert_eq!(preview.code, 0, "{preview:?}");
    assert!(preview.json["add_remote"] == true);
    assert_eq!(fs::read(fresh.join(".git/config")).unwrap(), config);
    assert!(!fresh.join(".git/aigit").exists());
    let connected = cli(&["github", "setup", "owner/private", "--create", "--json"]);
    let status = cli(&["multi", "status", "--json"]);
    let stopped = cli(&["multi", "stop", "--json"]);
    assert_eq!(connected.code, 0, "{connected:?}");
    assert_eq!(stopped.code, 0, "{stopped:?}");
    assert_eq!(status.json["versions"], false, "{status:?}");
    assert_eq!(status.json["trunk"]["local"], m.main_commit());
    assert_eq!(m.inner.git(&fresh, &["config", "remote.origin.url"]), URL);
    c.stop_and_assert_clean();
}

#[test]
fn preview_create_repeat_existing_rules_and_main_only() {
    let c = Cluster::new("github-setup", &["client"]);
    let m = &c.machines[0];
    prepare(m, &c);
    let before = fs::read(m.repo().join(".git/config")).unwrap();
    let refs = c.remote_refs();
    let dry = setup(m, &["--dry-run"]);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert_eq!(dry.json["create"], true);
    assert_eq!(dry.json["main_only"], true);
    assert_eq!(before, fs::read(m.repo().join(".git/config")).unwrap());
    assert!(!m.inner.bin_dir.join("created").exists());
    assert_eq!(refs, c.remote_refs());
    let installed = setup(m, &[]);
    assert_eq!(installed.code, 0, "{installed:?}");
    m.stop_sync();
    assert_eq!(
        read(m, "create-input"),
        json!({"name":"private","private":true})
    );
    assert_eq!(
        read(m, "policy")["rules"],
        json!([{"type":"deletion"},{"type":"non_fast_forward"}])
    );
    let again = setup(m, &[]);
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(again.json["create"], false);
    assert_eq!(again.json["create_ruleset"], false);
    let log = fs::read_to_string(m.inner.bin_dir.join("requests")).unwrap();
    assert_eq!(log.matches("POST ").count(), 2, "{log}");
    assert_eq!(setup(m, CHECK).json["error"], "ruleset");
    assert_eq!(read(m, "policy")["rules"].as_array().unwrap().len(), 2);
    let wt = m.connect("draft");
    m.write(&wt, "draft.txt", "local");
    m.publish(&wt);
    m.run_once_ok();
    assert_eq!(refs, c.remote_refs());
    save(
        m,
        "created",
        json!({"private":true,"permissions":{"push":false}}),
    );
    assert_eq!(setup(m, &[]).json["error"], "permission");
    c.stop_and_assert_clean();
}

#[test]
fn first_checked_push_can_be_repeated_before_main_exists() {
    let c = Cluster::new_with_remote_main("github-initial", &["a"], false);
    let a = &c.machines[0];
    prepare(a, &c);
    let before = a.multi(&["install", "origin", "--main-only", "-n", "--json"]);
    assert_eq!(before.code, 0, "{before:?}");
    let initial = setup(a, CHECK);
    assert_eq!(initial.code, 0, "{initial:?}");
    a.stop_sync();
    let tip = a.main_commit();
    let branch = format!("refs/heads/aigit-check/{}", a.machine_id());
    let refs = c.remote_refs();
    assert_eq!(refs[&branch], tip);
    assert!(!refs.contains_key("refs/heads/main"));
    assert!(!refs.keys().any(|key| key.starts_with("refs/aigit/v/")));
    let retry = setup(a, CHECK);
    assert_eq!(retry.code, 0, "{retry:?}");
    a.stop_sync();
    assert_eq!(refs, c.remote_refs());
    save(
        a,
        "checks",
        json!([{"check_runs":[check_run(1,&tip,17,"success")]}]),
    );
    assert_eq!(a.run_once_ok()["pushed_main"], true);
    assert_eq!(c.remote_refs()["refs/heads/main"], tip);
    c.stop_and_assert_clean();
}

#[test]
fn merge_is_tested_and_published_at_the_same_sha_without_moving_local_first() {
    let c = Cluster::new("github-check", &["author", "peer"]);
    let (m, p) = (&c.machines[0], &c.machines[1]);
    prepare(m, &c);
    let setup = setup(m, CHECK);
    assert_eq!(setup.code, 0, "{setup:?}");
    m.stop_sync();
    assert_eq!(m.status_json()["drafts"], false);
    assert_eq!(
        read(m, "policy")["rules"][2]["parameters"]["required_status_checks"],
        json!([{"context":"ci","integration_id":17}])
    );
    p.install_origin();
    let w = m.connect("work");
    let v = p.connect("other");
    m.write(&w, "a", "here");
    p.write(&v, "b", "there");
    m.land(&w);
    p.land(&v);
    let local = m.main_commit();
    let peer = p.main_commit();
    p.run_once_ok();
    let candidate = format!("refs/heads/aigit-check/{}", m.machine_id());
    let publish = m.run_once_ok();
    let target = c.remote_refs()[&candidate].clone();
    assert_ne!(target, local);
    assert_eq!(publish["check"]["decision"], "pending", "{publish}");
    assert_eq!(m.main_commit(), local);
    assert_eq!(c.remote_refs()["refs/heads/main"], peer);
    std::thread::sleep(std::time::Duration::from_millis(1050));
    save(
        m,
        "checks",
        json!([{"check_runs":[check_run(1,&peer,17,"success"),check_run(3,&target,1,"success")]}]),
    );
    assert_eq!(m.run_once_ok()["check"]["decision"], "pending");
    assert_eq!(c.remote_refs()[&candidate], target);

    save(
        m,
        "checks",
        json!([{"check_runs":[check_run(4,&target,17,"success")]},{"check_runs":[check_run(5,&target,17,"failure")]}]),
    );
    assert_eq!(m.run_once_ok()["check"]["decision"], "failed");
    assert!(has_alarm(&m.status_json(), "gate"));
    let current = m
        .inner
        .aigit_plain(m.repo(), &["github", "status", "--json"], &[], None);
    assert_eq!(current.json["commit"], target, "{current:?}");
    assert_eq!(current.json["result"]["decision"], "failed");
    assert_eq!(m.main_commit(), local);
    assert_eq!(c.remote_refs()["refs/heads/main"], peer);
    save(
        m,
        "checks",
        json!([{"check_runs":[check_run(6,&target,17,"success")]}]),
    );
    let status = m.inner.aigit_plain(
        m.repo(),
        &["github", "status", &target, "--json"],
        &[],
        None,
    );
    assert_eq!(status.json["result"]["decision"], "passed", "{status:?}");
    let published = m.run_once_ok();
    assert_eq!(published["merged_main"], true, "{published}");
    assert_eq!(m.main_commit(), target);
    assert_eq!(c.remote_refs()["refs/heads/main"], target);
    assert!(!has_alarm(&m.status_json(), "gate"));
    let blocked = m.multi(&["install", "origin", "--main-only", "--json"]);
    assert_eq!(blocked.json["error"], "config");
    let off = m
        .inner
        .aigit_plain(m.repo(), &["github", "uninstall", "--json"], &[], None);
    assert_eq!(off.code, 0, "{off:?}");
    assert!(m.inner.bin_dir.join("policy").is_file());
    c.stop_and_assert_clean();
}

#[test]
fn a_new_remote_parent_requires_another_check_even_if_the_old_one_passes() {
    let c = Cluster::new("github-race", &["a", "b"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    prepare(a, &c);
    let result = setup(a, CHECK);
    assert_eq!(result.code, 0, "{result:?}");
    a.stop_sync();
    b.install_origin();
    let w = a.connect("work");
    let v = b.connect("other");
    a.write(&w, "first", "1");
    a.land(&w);
    let old = a.main_commit();
    let pending = a.run_once_ok();
    assert_eq!(pending["check"]["commit"], old);
    b.write(&v, "second", "2");
    b.land(&v);
    b.run_once_ok();
    save(
        a,
        "checks",
        json!([{"check_runs":[check_run(1,&old,17,"success")]}]),
    );
    let result = a.run_once_ok();
    let new = result["check"]["commit"].as_str().unwrap();
    assert_ne!(new, old);
    assert_eq!(a.run_once_ok()["check"]["decision"], "pending");
    assert_eq!(c.remote_refs()["refs/heads/main"], b.main_commit());
    save(
        a,
        "checks",
        json!([{"check_runs":[check_run(2,new,17,"success")]}]),
    );
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(a.main_commit(), new);
    assert_eq!(b.main_commit(), new);
    c.stop_and_assert_clean();
}
