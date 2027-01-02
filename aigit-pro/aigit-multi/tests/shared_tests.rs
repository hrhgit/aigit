//! 一台运行机、两台接收机。用真实测试程序和 agent，离线时按同一份提交和环境认结论。
use crate::common::{self, Cluster, Machine, plugin_bin};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::OnceLock;

mod compiler_review;
mod remote_jobs;

fn install_agent(author: &Machine) {
    static AGENT: OnceLock<PathBuf> = OnceLock::new();
    let agent = plugin_bin(&AGENT, "aigit-agent", "aigit-agent");
    author.inner.link_bin(agent, "aigit-agent");
    call(author, &["agent", "install"], 0);
}

// 本机作者需要有真实的会话地址，才能接收测试失败和用例消失的通知。
fn author_worktree(author: &Machine, name: &str) -> PathBuf {
    static HOST: OnceLock<PathBuf> = OnceLock::new();
    let work = author.connect(name);
    let host = plugin_bin(&HOST, "aigit-agent", "aigit-agent-hook");
    author.inner.link_bin(&author.inner.aigit, "aigit");
    let adapter = author.inner.link_bin(host, "aigit-agent-hook");
    author.config("aigit-agent.host.claude.path", adapter.to_str().unwrap());
    let event = json!({
        "cwd": work, "session_id": "local-author",
        "hook_event_name": "SessionStart", "source": "startup",
    });
    let started = author.inner.exec(
        adapter,
        &work,
        &["claude"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(event.to_string().as_bytes()),
    );
    assert_eq!(started.code, 0, "{started:?}");
    work
}

fn call(m: &Machine, args: &[&str], expected: i32) -> Value {
    let mut cmd = args.to_vec();
    cmd.push("--json");
    let r = m
        .inner
        .aigit_plain(m.repo(), &cmd, &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, expected, "{} {args:?} {} {}", m.name, r.out, r.err);
    r.json
}

fn notes(m: &Machine) -> Vec<Value> {
    agent_notes(m, "aigit-test:")
}

// 保存一份实际拉下来的旧单子，等更新后再把其中的原始对象交给插件。
fn fetch_before_delivery(client: &Machine, ci: &Machine) -> String {
    let name = format!("refs/aigit/machines/{}", ci.machine_id());
    client.inner.git(client.repo(), &["fetch", "origin", &name]);
    let repo = aigit_multi_kit::Repo::discover(client.repo(), false).unwrap();
    let parsed = aigit_multi_kit::manifest::read_commit(&repo, "FETCH_HEAD").unwrap();
    let aigit_multi_kit::manifest::ParsedManifest::Active(sheet) = parsed else {
        panic!()
    };
    sheet.restore_facts(&repo).unwrap();
    sheet.facts["test"].clone()
}

fn receive(client: &Machine, ci: &Machine, blob: &str) -> Value {
    let request = json!({"protocol":1,"op":"receive","main":client.main_commit(),"sources":{ci.machine_id():blob}});
    let out = client.inner.aigit_plain(
        client.repo(),
        &["test", "multi-facts", "--json"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(request.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    out.json["result"].clone()
}

fn agent_notes(m: &Machine, key: &str) -> Vec<Value> {
    let status = call(m, &["agent", "messages"], 0);
    status["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["key"].as_str().is_some_and(|k| k.starts_with(key)))
        .cloned()
        .collect()
}

fn resume_runner(receiver: &Machine, runner: &Machine) {
    call(
        receiver,
        &[
            "test",
            "install",
            "--runner",
            &runner.machine_id(),
            "--environment",
            "linux-ci",
        ],
        0,
    );
    receiver.run_once_ok();
}

fn install(c: &Cluster) {
    static FIX: OnceLock<PathBuf> = OnceLock::new();
    let fix = plugin_bin(&FIX, "aigit-fix", "aigit-fix");
    static TESTS: OnceLock<PathBuf> = OnceLock::new();
    static RUN: OnceLock<PathBuf> = OnceLock::new();
    let tests = plugin_bin(&TESTS, "aigit-test", "aigit-test");
    let run = plugin_bin(&RUN, "aigit-run", "aigit-run");
    let runner = c.machines[0].machine_id();
    for (i, m) in c.machines.iter().enumerate() {
        m.inner.link_bin(&tests, "aigit-test");
        m.inner.link_bin(&fix, "aigit-fix");
        call(m, &["fix", "install"], 0);
        m.inner.link_bin(&run, "aigit-run");
        m.config("aigit-test.cmd", "test ! -f broken.txt");
        m.config("aigit-test.readSet", "false");
        m.install_origin();
        let id = if i == 0 { "self" } else { &runner };
        let out = call(
            m,
            &[
                "test",
                "install",
                "--runner",
                id,
                "--environment",
                "linux-ci",
            ],
            0,
        );
        assert_eq!(out["runner"], id);
    }
}

#[test]
fn same_commit_retests_keep_both_logs_and_reject_late_or_incomplete_facts() {
    let c = Cluster::new("shared-records", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    let marker = c.root.join("marker");
    for m in [ci, client] {
        m.config(
            "aigit-test.cmd",
            &format!(
                "if test -e '{}'; then echo second; exit 1; fi; echo first",
                marker.display()
            ),
        );
    }
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    let old = c.remote_manifest_json(&ci.machine_id())["facts"]["test"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fetch_before_delivery(client, ci), old);
    std::fs::write(marker, "").unwrap();
    call(ci, &["test", "run", "--fresh"], 1);
    ci.run_once_ok();
    client.run_once_ok();
    let main = client.main_commit();
    let data = call(client, &["test", "history", &main], 0);
    let rounds = data["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 2, "{data}");
    assert_eq!(rounds[0]["items"][0]["state"], "pass");
    assert_eq!(rounds[1]["items"][0]["state"], "failing");
    assert_ne!(
        rounds[0]["items"][0]["attempt"],
        rounds[1]["items"][0]["attempt"]
    );
    assert_eq!(
        rounds[0]["attempts"][0]["system"]["os"],
        std::env::consts::OS
    );
    assert_eq!(
        rounds[0]["attempts"][0]["system"]["arch"],
        std::env::consts::ARCH
    );
    assert!(rounds[0]["attempts"][0]["system"]["target"].is_null());
    assert!(!c.remote_refs().keys().any(|r| r.contains("test-logs")));
    for (round, bytes) in rounds.iter().zip([b"first\n".as_slice(), b"second\n"]) {
        let id = round["attempts"][0]["id"].as_str().unwrap();
        let pending = call(client, &["test", "log", id], 1);
        assert_eq!(pending["error"], "log_pending", "{pending}");
        client.run_once_ok();
        ci.run_once_ok();
        common::wait_for("日志按需发布并自动下载", || {
            ci.run_once_ok();
            client.run_once_ok();
            client
                .repo()
                .join(".git/aigit/test/attempts")
                .join(id)
                .join("output.log")
                .is_file()
        });
        call(ci, &["test", "log", id, "--publish"], 0);
        let log = call(client, &["test", "log", id], 0);
        assert_eq!(log["verified"], true);
        assert_eq!(std::fs::read(log["path"].as_str().unwrap()).unwrap(), bytes);
    }
    assert_eq!(receive(client, ci, &old), "stale");
    assert_eq!(call(client, &["test", "run"], 1)["passed"], false);
    let mut missing = rounds[1].clone();
    missing["sequence"] = json!(missing["sequence"].as_u64().unwrap() + 1);
    missing["attempts"] = json!([]);
    let path = client.repo().join("missing.json");
    std::fs::write(&path, missing.to_string()).unwrap();
    let oid = client
        .inner
        .git(client.repo(), &["hash-object", "-w", "missing.json"]);
    assert_eq!(receive(client, ci, oid.trim()), "unverified");
    let newest = c.remote_manifest_json(&ci.machine_id());
    assert_eq!(
        receive(client, ci, newest["facts"]["test"].as_str().unwrap()),
        "stale"
    );
    assert_eq!(
        call(client, &["test", "run"], 2)["shared"]["state"],
        "unverified"
    );
    for m in [ci, client] {
        m.config("aigit-test.cmd", "true");
        m.config("aigit-test.report", "missing.xml");
    }
    call(ci, &["test", "run", "--fresh"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    let data = call(client, &["test", "history"], 0);
    let latest = data["rounds"].as_array().unwrap().last().unwrap();
    assert_eq!(latest["attempts"][0]["tests_status"], "incomplete");
    assert_eq!(latest["settled"], false);
    assert_eq!(
        call(client, &["test", "run"], 2)["shared"]["state"],
        "unverified"
    );
    c.stop_and_assert_clean();
}

#[test]
fn cargo_diagnostics_and_the_confirmed_break_follow_the_commit() {
    let c = Cluster::new("shared-cargo", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    for m in [ci, client] {
        m.config("aigit-test.cmd", "cargo test");
        m.config("aigit-test.env", "CARGO_NET_OFFLINE=true");
    }
    let w = ci.connect("cargo");
    ci.write(
        &w,
        "Cargo.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    ci.write(
        &w,
        "src/lib.rs",
        "pub fn one() -> u32 { 1 }\npub fn two() -> u32 { 2 }\n",
    );
    ci.land(&w);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    call(client, &["test", "run"], 0);

    ci.write(
        &w,
        "src/lib.rs",
        "pub fn one() -> u32 { false }\npub fn two() -> u32 { false }\n",
    );
    ci.land(&w);
    let main = ci.main_commit();
    call(ci, &["test", "run"], 1);
    ci.run_once_ok();
    client.run_once_ok();
    call(client, &["test", "run"], 1);
    let data = call(client, &["test", "history", &main], 0);
    let round = data["rounds"].as_array().unwrap().last().unwrap();
    let item = &round["items"][0];
    assert_eq!(item["first_bad"], main, "{item}");
    assert_eq!(item["confidence"], "diagnostics");
    assert!(item["change"].is_string());
    let attempt = round["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == item["attempt"])
        .unwrap();
    assert_eq!(attempt["diagnostics"]["status"], "complete");
    assert!(attempt["diagnostics"]["comparable"].is_array());
    assert!(attempt["system"]["rustc"].is_string());
    for line in [1, 2] {
        let errors = attempt["diagnostics"]["errors"].as_array().unwrap();
        assert!(
            errors.iter().any(|e| e["code"] == "E0308"
                && e["spans"][0]["path"] == "src/lib.rs"
                && e["spans"][0]["line"] == line),
            "{errors:?}"
        );
    }
    c.stop_and_assert_clean();
}

#[test]
fn one_runner_receivers_use_exact_evidence_and_only_the_local_author_gets_a_todo() {
    let c = Cluster::new("shared-tests", &["ci", "author", "observer"]);
    let (ci, author, observer) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    install(&c);
    install_agent(author);

    assert_eq!(call(author, &["test", "run"], 2)["skipped"], true);
    assert_eq!(call(ci, &["test", "run"], 0)["passed"], true);
    ci.run_once_ok();
    let origin = c.remote_manifest_json(&ci.machine_id());
    assert!(origin["facts"]["test"].is_string(), "{origin}");
    author.run_once_ok();
    assert_eq!(call(author, &["test", "run"], 0)["passed"], true);
    let first = call(author, &["test", "status"], 0);
    let record = call(author, &["test", "history", &author.main_commit()], 0);
    assert_eq!(record["rounds"][0]["items"][0]["state"], "pass", "{record}");
    assert_eq!(
        record["rounds"][0]["attempts"][0]["command"],
        "test ! -f broken.txt"
    );
    assert_eq!(first["last_passed"], author.main_commit(), "{first}");
    assert_eq!(first["shared"]["state"], "settled");
    assert!(!author.data_dir().join("test/work").exists());

    observer.config("aigit-test.environment", "different");
    observer.run_once_ok();
    let mismatch = call(observer, &["test", "status"], 0);
    assert_eq!(
        mismatch["shared"]["state"], "different_environment",
        "{mismatch}"
    );
    assert!(mismatch["last_passed"].is_null());
    observer.config("aigit-test.environment", "linux-ci");
    observer.run_once_ok();
    let same = call(observer, &["test", "run"], 0);
    assert_eq!(same["shared"]["runner"], ci.machine_id());
    assert_eq!(same["commit"], author.main_commit());
    let human = observer.inner.aigit_plain(
        observer.repo(),
        &["test", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert!(human.out.contains(&ci.machine_id()), "{human:?}");

    let wt = author_worktree(author, "work");
    author.write(&wt, "broken.txt", "regression\n");
    author.publish_id(&wt);
    author.run_once_ok();
    ci.run_once_ok();
    author.land(&wt);
    let culprit = author.main_commit();
    author.run_once_ok();
    assert_eq!(call(author, &["test", "run"], 2)["skipped"], true);
    ci.run_once_ok();
    assert_eq!(ci.main_commit(), culprit);
    let test = call(ci, &["test", "run"], 1);
    assert_eq!(test["units"][0]["culprit"], culprit, "{test}");
    assert_eq!(call(ci, &["test", "status"], 0)["held"], json!([]));
    ci.run_once_ok();

    observer.config("aigit-test.environment", "linux-ci");
    observer.config("aigit-test.cmd", "exit 0");
    observer.run_once_ok();
    let mismatch = call(observer, &["test", "status"], 0);
    assert_eq!(mismatch["shared"]["state"], "different_suite", "{mismatch}");
    assert!(mismatch["last_tested"].is_null());

    // The receiver has already imported this result when delivery fails.
    // Restoring the plugin alone does not change any remote refs.
    let agent = author
        .inner
        .bin_dir
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    let saved = agent.with_extension("saved");
    std::fs::rename(&agent, &saved).unwrap();
    author.run_once_ok();
    let held = call(author, &["test", "status"], 0);
    assert_eq!(held["held"][0]["reason"], "no_agent", "{held}");
    std::fs::rename(saved, agent).unwrap();
    call(author, &["test", "_tick"], 0);
    call(author, &["fix", "_tick"], 0);
    common::wait_for("the receiver retries the stored notification", || {
        notes(author).len() == 1
    });

    assert_eq!(call(author, &["test", "run"], 1)["passed"], false);
    let status = call(author, &["test", "status"], 0);
    assert_eq!(
        status["failures"][0]["culprit"]["commit"], culprit,
        "{status}"
    );
    assert_eq!(status["held"], json!([]), "{status}");
    let record = call(author, &["test", "history", &culprit], 0);
    assert_eq!(record["rounds"][0]["items"][0]["first_bad"], culprit);
    assert_eq!(record["rounds"][0]["items"][0]["confidence"], "block_only");
    assert!(record["rounds"][0]["attempts"].as_array().unwrap().len() >= 5);
    let words = notes(author);
    assert_eq!(words.len(), 1, "{words:?}");
    assert_eq!(words[0]["to"], "claude/local-author");
    assert_eq!(words[0]["need"], "act");
    assert_eq!(words[0]["when"][0]["path"], json!(["broken.txt"]));
    author.run_once_ok();
    let again = notes(author);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0]["id"], words[0]["id"]);
    assert_eq!(again[0]["text"], words[0]["text"]);
    call(author, &["test", "install", "--runner", "local"], 0);
    assert!(
        notes(author).is_empty(),
        "still told about old CI: {:?}",
        notes(author)
    );
    resume_runner(author, ci);
    assert_eq!(notes(author).len(), 1);
    std::fs::remove_file(wt.join("broken.txt")).unwrap();
    author.write(&wt, "fixed.txt", "fixed\n");
    author.land(&wt);
    author.run_once_ok();
    ci.run_once_ok();
    assert_eq!(call(ci, &["test", "run"], 0)["passed"], true);
    ci.run_once_ok();
    author.run_once_ok();
    assert_eq!(call(author, &["test", "run"], 0)["passed"], true);
    let fixed = call(author, &["test", "status"], 0);
    assert_eq!(fixed["last_passed"], author.main_commit(), "{fixed}");
    assert!(notes(author).is_empty());
    assert!(!author.data_dir().join("test/work").exists());
    assert!(!observer.data_dir().join("test/work").exists());
    c.stop_and_assert_clean();
}

#[test]
fn a_side_landing_never_seen_as_a_draft_is_attributed_and_revertible() {
    let c = Cluster::new("offline-ci", &["ci", "author", "observer"]);
    let (ci, author, observer) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    install(&c);
    install_agent(author);
    call(observer, &["versions", "uninstall"], 0);
    let wt = author_worktree(author, "offline");
    author.write(&wt, "broken.txt", "regression\n");
    let change = author.publish_id(&wt);
    author.land(&wt);
    let culprit = author.main_commit();
    let parallel = observer.connect("other");
    observer.write(&parallel, "other.txt", "unrelated\n");
    observer.land(&parallel);
    observer.run_once_ok();
    ci.run_once_ok();
    assert!(call(ci, &["test", "run"], 0)["passed"] == true);
    ci.run_once_ok();
    author.run_once_ok();
    let merge = author.main_commit();
    assert_eq!(
        author
            .inner
            .git(author.repo(), &["rev-parse", &format!("{merge}^2")])
            .trim(),
        culprit
    );
    let sheet = c.remote_manifest_json(&author.machine_id());
    assert!(sheet["changes"][&change].is_null(), "{sheet}");
    assert_eq!(sheet["landed"][&culprit]["change"], change);
    ci.run_once_ok();
    assert_eq!(ci.main_commit(), merge);
    assert!(!ci.open_changes().iter().any(|ch| ch["id"] == change));
    let result = call(ci, &["test", "run"], 1);
    assert_eq!(result["units"][0]["culprit"], culprit, "{result}");
    ci.run_once_ok();
    author.run_once_ok();
    observer.run_once_ok();
    let words = notes(author);
    assert_eq!(words.len(), 1, "{words:?}");
    assert_eq!(words[0]["to"], "claude/local-author");
    assert_eq!(words[0]["when"][0]["path"], json!(["broken.txt"]));
    for m in [ci, observer] {
        let status = call(m, &["test", "status"], 0);
        assert_eq!(
            status["failures"][0]["culprit"]["commit"], culprit,
            "{status}"
        );
        assert_eq!(status["held"], json!([]), "{} {status}", m.name);
    }
    let unseen = observer.request(&json!({"op":"changes","ids":[change]}));
    assert_eq!(unseen["changes"][0]["error"], "not_found");
    call(observer, &["revert", "--no-wait", &culprit], 0);
    observer.run_queue();
    observer.run_once_ok();
    author.run_once_ok();
    let history = author.request(&json!({"op":"changes","ids":[change],"with":["landings"]}));
    assert_eq!(
        history["changes"][0]["landings"][0]["reverted"],
        observer.main_commit(),
        "{history}"
    );
    assert_eq!(author.main_commit(), observer.main_commit());
    c.stop_and_assert_clean();
}

#[test]
fn a_different_runner_and_an_old_manifest_cannot_confirm_a_new_main() {
    let c = Cluster::new("trust", &["runner", "client", "different"]);
    install(&c);
    let (ci, client, other) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    let old = c.remote_manifest_json(&ci.machine_id());
    call(
        client,
        &["test", "install", "--runner", &other.machine_id()],
        0,
    );
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 2)["skipped"], true);
    call(
        client,
        &[
            "test",
            "install",
            "--runner",
            &ci.machine_id(),
            "--environment",
            "linux-ci",
        ],
        0,
    );
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    call(
        client,
        &[
            "test",
            "install",
            "--runner",
            &other.machine_id(),
            "--environment",
            "linux-ci",
        ],
        0,
    );
    assert!(call(client, &["test", "status"], 0)["last_passed"].is_null());
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 2)["skipped"], true);
    call(
        client,
        &[
            "test",
            "install",
            "--runner",
            &ci.machine_id(),
            "--environment",
            "linux-ci",
        ],
        0,
    );
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    let work = ci.connect("new-main");
    ci.write(&work, "other.txt", "new\n");
    ci.land(&work);
    ci.run_once_ok();
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 2)["skipped"], true);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    let prior = ci.main_commit();
    let manifest = c.remote_manifest_json(&ci.machine_id());
    let late = manifest["facts"]["test"].as_str().unwrap();
    assert_eq!(fetch_before_delivery(client, ci), late);
    ci.write(&work, "other.txt", "newer\n");
    ci.land(&work);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    assert_eq!(
        call(client, &["test", "history", &prior], 0)["rounds"],
        json!([])
    );
    assert_eq!(receive(client, ci, late), "other_main");
    assert_eq!(
        call(client, &["test", "history", &prior], 0)["rounds"][0]["commit"],
        prior
    );
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    c.set_remote_manifest_json(ci, &ci.machine_id(), &old);
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    assert_eq!(
        call(client, &["test", "status"], 0)["last_tested"],
        ci.main_commit()
    );
    c.stop_and_assert_clean();
}

#[test]
fn failed_fact_publication_resumes_without_retesting_or_a_new_landing() {
    let c = Cluster::new("shared-resume", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    let marker = c.root.join("runs");
    for m in [ci, client] {
        m.config(
            "aigit-test.cmd",
            &format!("echo tested >> '{}'", marker.display()),
        );
    }
    let lock = ci.repo().join(".git/refs/aigit/facts/test.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();
    call(ci, &["test", "run"], 2);
    std::fs::remove_file(lock).unwrap();
    call(ci, &["test", "_tick"], 0);
    common::wait_for("补发测试结论", || {
        ci.local_refs("refs/aigit/facts/test").len() == 1
    });
    ci.run_once_ok();
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "tested\n");
    c.stop_and_assert_clean();
}

#[test]
fn changing_the_runner_environment_reexecutes_and_timeouts_stay_unverified() {
    let c = Cluster::new("shared-evidence", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    let marker = c.root.join("first-run");
    let cmd = format!("echo tested >> '{}'", marker.display());
    for m in [ci, client] {
        m.config("aigit-test.cmd", &cmd);
    }
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    call(client, &["test", "run"], 0);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "tested\n");
    for m in [ci, client] {
        m.config("aigit-test.environment", "new-image");
    }
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 2)["skipped"], true);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    call(client, &["test", "run"], 0);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "tested\ntested\n"
    );
    for m in [ci, client] {
        m.config("aigit-test.cmd", "sleep 10");
        m.config("aigit-test.timeout", "1");
    }
    let timeout = call(ci, &["test", "run"], 2);
    assert_eq!(timeout["units"][0]["timed_out"], true, "{timeout}");
    ci.run_once_ok();
    client.run_once_ok();
    let report = call(client, &["test", "run"], 2);
    assert_eq!(report["shared"]["state"], "unverified", "{report}");
    let record = call(client, &["test", "history", &client.main_commit()], 0);
    let latest = record["rounds"].as_array().unwrap().last().unwrap();
    assert_eq!(latest["attempts"][0]["state"], "timeout", "{record}");
    assert_eq!(latest["items"][0]["complete"], false);
    assert!(call(client, &["test", "status"], 0)["last_passed"].is_null());
    #[cfg(unix)]
    {
        for m in [ci, client] {
            m.config("aigit-test.cmd", "echo partial; kill -TERM $$");
        }
        assert_eq!(
            call(ci, &["test", "run", "--fresh"], 2)["error"],
            "interrupted"
        );
        ci.run_once_ok();
        client.run_once_ok();
        let data = call(client, &["test", "history"], 0);
        let latest = data["rounds"].as_array().unwrap().last().unwrap();
        assert_eq!(latest["attempts"][0]["state"], "interrupted", "{data}");
        assert_eq!(latest["items"][0]["complete"], false);
        assert_eq!(data["shared"]["state"], "unverified");
    }
    assert!(!client.data_dir().join("test/work").exists());
    c.stop_and_assert_clean();
}

#[test]
fn passing_junit_disappearances_are_local_notes_and_clear_on_restore() {
    let c = Cluster::new("shared-junit", &["ci", "author", "observer"]);
    let (ci, author, observer) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    install(&c);
    install_agent(author);
    for m in &c.machines {
        m.config("aigit-test.cmd", "cp suite.xml report.xml");
        m.config("aigit-test.report", "report.xml");
    }
    let wt = author_worktree(author, "work");
    let land_report = |xml: &str| {
        author.write(&wt, "suite.xml", xml);
        author.land(&wt);
        author.run_once_ok();
        ci.run_once_ok();
        assert_eq!(call(ci, &["test", "run"], 0)["passed"], true);
        ci.run_once_ok();
        author.run_once_ok();
        observer.run_once_ok();
    };
    let baseline = r#"<testsuite><testcase name="first"/><testcase name="second"/><testcase name="last"/></testsuite>"#;
    let fewer = r#"<testsuite><testcase name="second"><skipped/></testcase><testcase name="last"/><testcase name="extra"/></testsuite>"#;
    land_report(baseline);
    land_report(fewer);
    let culprit = author.main_commit();
    let mut alarms = None;
    for m in &c.machines {
        let status = call(m, &["test", "status"], 0);
        assert_eq!(status["held"], json!([]), "{status}");
        let alarm = &status["alarms"][0];
        assert_eq!(alarm["kind"], "tests_gone", "{status}");
        assert_eq!(alarm["culprit_commit"], culprit);
        for key in ["gone_tests", "skipped_tests", "added_tests"] {
            assert_eq!(alarm[key].as_array().unwrap().len(), 1, "{alarm}");
        }
        // Only the author's center has a local destination.
        let mut common = alarm.clone();
        let local_dir = common.as_object_mut().unwrap().remove("dir");
        assert_eq!(local_dir, (m.name == author.name).then(|| json!(wt)));
        assert_eq!(alarms.get_or_insert_with(|| common.clone()), &common);
    }
    let key = "aigit-test-gone:all";
    let words = agent_notes(author, key);
    assert_eq!(words.len(), 1, "{words:?}");
    assert_eq!(words[0]["to"], "claude/local-author");
    assert_eq!(words[0]["need"], "read");
    assert_eq!(words[0]["when"][0]["path"], json!(["suite.xml"]));
    author.run_once_ok();
    assert_eq!(agent_notes(author, key), words);
    call(author, &["test", "uninstall"], 0);
    assert!(agent_notes(author, key).is_empty());
    resume_runner(author, ci);
    assert_eq!(agent_notes(author, key).len(), 1);
    let restored = baseline.replace("</testsuite>", r#"<testcase name="extra"/></testsuite>"#);
    land_report(&restored);
    for m in &c.machines {
        let status = call(m, &["test", "status"], 0);
        assert_eq!(status["alarms"], json!([]), "{status}");
    }
    assert!(agent_notes(author, key).is_empty());
    c.stop_and_assert_clean();
}

#[test]
fn independent_installation_and_reconfiguration_at_the_same_commit() {
    let c = Cluster::new("shared-config", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    let main = client.main_commit();
    assert_eq!(call(client, &["test", "status"], 0)["last_passed"], main);
    client.config("aigit-test.cmd", "exit 2");
    client.run_once_ok();
    let status = call(client, &["test", "status"], 0);
    assert_eq!(status["shared"]["state"], "different_suite");
    assert!(status["last_passed"].is_null());
    client.config("aigit-test.cmd", "test ! -f broken.txt");
    client.run_once_ok();
    assert_eq!(call(client, &["test", "status"], 0)["last_passed"], main);

    let off = client.multi(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{off:?}");
    assert_eq!(
        client
            .inner
            .git(client.repo(), &["config", "--get", "aigit-multi.fact.test"])
            .trim(),
        "v1:receive"
    );
    client.install_origin();
    assert_eq!(call(client, &["test", "status"], 0)["last_passed"], main);
    call(client, &["test", "uninstall"], 0);
    assert_ne!(
        client
            .inner
            .git_try(client.repo(), &["config", "--get", "aigit-multi.fact.test"])
            .code,
        0
    );
    client.config("aigit-multi.versions", "false");
    let rejected = call(
        client,
        &["test", "install", "--runner", &ci.machine_id()],
        1,
    );
    assert_eq!(rejected["error"], "config", "{rejected}");
    assert_eq!(call(client, &["test", "status"], 0)["installed"], false);
    c.stop_and_assert_clean();
}

#[test]
fn a_main_advance_automatically_runs_and_shares_on_a_machine_without_worktrees() {
    let c = Cluster::new("live-ci", &["ci", "author"]);
    let (ci, author) = (&c.machines[0], &c.machines[1]);
    install(&c);
    for m in [ci, author] {
        m.config("aigit-multi.notify", "true");
        m.config("aigit-multi.pollInterval", "180");
        let started = m
            .inner
            .aigit_plain(m.repo(), &["multi", "start", "--json"], &[], None);
        assert_eq!(started.code, 0, "{started:?}");
    }
    let wt = author.connect("work");
    author.write(&wt, "hello.txt", "shared\n");
    author.land(&wt);
    let main = author.main_commit();
    common::wait_for_ok("automatic execution and reuse", || {
        let status = call(author, &["test", "status"], 0);
        if status["last_passed"] == main {
            Ok(())
        } else {
            Err(format!(
                "receiver: {status} ci: {} multi: {}",
                call(ci, &["test", "status"], 0),
                ci.status_json()
            ))
        }
    });
    assert_eq!(call(ci, &["test", "status"], 0)["last_passed"], main);
    assert!(!author.data_dir().join("test/work").exists());
    c.stop_and_assert_clean();
}

#[test]
fn tests_can_travel_without_drafts_and_version_exchange_can_resume() {
    let c = Cluster::new("facts-only", &["ci", "client"]);
    let (ci, client) = (&c.machines[0], &c.machines[1]);
    install(&c);
    let wt = ci.connect("work");
    ci.write(&wt, "pending.txt", "v1\n");
    let id = ci.publish_id(&wt);
    ci.run_once_ok();
    client.run_once_ok();
    assert!(client.open_changes().iter().any(|ch| ch["id"] == id));
    let preview = ci.multi(&["install", "origin", "--no-drafts", "-n", "--json"]);
    assert_eq!(preview.json["drafts"], false, "{preview:?}");
    assert_eq!(ci.status_json()["drafts"], true);
    let off = ci.multi(&["install", "origin", "--no-drafts", "--json"]);
    assert_eq!(off.code, 0, "{off:?}");
    ci.stop_sync();
    let binary = ci
        .inner
        .bin_dir
        .join(format!("aigit-versions{}", std::env::consts::EXE_SUFFIX));
    let moved = binary.with_extension("disabled");
    std::fs::rename(&binary, &moved).unwrap();
    ci.write(&wt, "pending.txt", "v2\n");
    let latest = ci.publish(&wt)["status"]["version"]["commit"].clone();
    call(ci, &["test", "run"], 0);
    ci.run_once_ok();
    let sheet = c.remote_manifest_json(&ci.machine_id());
    assert_eq!(sheet["drafts_paused"], true);
    assert_eq!(sheet["changes"], json!({}));
    assert!(sheet["facts"]["test"].is_string());
    assert!(
        !c.remote_refs()
            .keys()
            .any(|key| key.starts_with("refs/aigit/v/"))
    );
    client.run_once_ok();
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    assert!(
        !client
            .open_changes()
            .iter()
            .any(|ch| ch["latest"]["commit"] == latest)
    );
    std::fs::rename(&moved, &binary).unwrap();
    call(ci, &["versions", "install"], 0);
    ci.run_once_ok();
    client.run_once_ok();
    assert!(
        client
            .open_changes()
            .iter()
            .any(|ch| ch["id"] == id && ch["latest"]["commit"] == latest)
    );
    c.stop_and_assert_clean();
}
