//! 普通外部程序只需本机登记、一个 blob 与 JSON 交接即可参加同步。

use crate::common::{Cluster, Machine, has_alarm};
use serde_json::{Value, json};
use std::fs;

mod latest;
mod transfer;

pub(super) fn write_fact(m: &Machine, name: &str, body: &[u8]) -> String {
    let file = m.inner.root.join("data");
    fs::write(&file, body).unwrap();
    let oid = m
        .inner
        .git(m.repo(), &["hash-object", "-w", file.to_str().unwrap()]);
    m.inner.git(
        m.repo(),
        &["update-ref", &format!("refs/aigit/facts/{name}"), &oid],
    );
    oid
}

pub(super) fn receiver(m: &Machine, name: &str, protocol: u32) {
    let bin = m.inner.bin_dir.join(format!("aigit-{name}"));
    let reply = json!({"protocol":protocol,"op":"receive","ok":true,"result":{}});
    m.inner.write_exec(
        &bin,
        &format!(
            r#"#!/bin/sh
set -eu
test "$1" = "multi-facts"
test "$2" = "--json"
cat > "$0.input"
printf '%s\n' '{reply}'
"#
        ),
    );
}

pub(super) fn read(m: &Machine, name: &str) -> Value {
    let path = m.inner.bin_dir.join(format!("aigit-{name}.input"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn subscribed_facts_reach_the_registered_receiver_without_drafts() {
    let mut c = Cluster::new("subscriptions", &["author", "reader"]);
    let trace = c.root.join("trace");
    fs::create_dir(&trace).unwrap();
    for m in &c.machines {
        m.install_origin();
    }
    c.machines[1]
        .inner
        .set_env("GIT_TRACE2_EVENT", trace.to_str().unwrap());
    let (a, b) = (&c.machines[0], &c.machines[1]);
    receiver(b, "sample", 1);
    a.config("aigit-multi.fact.sample", "v1:publish");
    b.config("aigit-multi.fact.sample", "v1:receive");
    b.config("aigit-multi.drafts", "off");
    b.config("aigit-multi.notify", "true");
    b.config("aigit-multi.pollInterval", "180");
    b.start_sync();
    crate::common::wait_for("subscribed", || {
        b.status_json()["notification"] == "listening"
    });
    let id = a.machine_id();
    let mut data = vec![b'a'; 48 * 1024];
    for ch in *b"bc" {
        data[8192] = ch;
        let oid = write_fact(a, "sample", &data);
        a.run_once_ok();
        crate::common::wait_for("fact received", || {
            let s = b.status_json();
            s["current_round"].is_null()
                && b.inner.bin_dir.join("aigit-sample.input").is_file()
                && read(b, "sample")["sources"][&id] == oid
        });
        assert_eq!(
            b.inner
                .git(b.repo(), &["cat-file", "blob", &oid])
                .as_bytes(),
            data
        );
    }
    let trace = crate::common::collect_git_trace(&trace);
    assert!(
        trace
            .iter()
            .any(|s| matches!(s.as_str(), "index-pack" | "unpack-objects")),
        "{trace:?}"
    );
    assert!(
        !trace
            .iter()
            .any(|s| matches!(s.as_str(), "ls-remote" | "fetch")),
        "{trace:?}"
    );
    c.stop_and_assert_clean();
}

#[test]
fn a_round_uses_one_plugin_directory_and_the_next_round_picks_up_new_paths() {
    let c = Cluster::new("fact-programs", &["one"]);
    let machine = &c.machines[0];
    machine.install_origin();
    receiver(machine, "second", 1);
    receiver(machine, "replacement", 1);
    let programs = &machine.inner.bin_dir;
    machine.inner.write_exec(
        programs.join("aigit-first"),
        r#"#!/bin/sh
set -eu
cat >/dev/null
git config --local aigit.second.program "$(dirname "$0")/aigit-replacement"
echo '{"protocol":1,"op":"receive","ok":true,"result":{}}'
"#,
    );
    machine.config("aigit-multi.fact.first", "v1:receive");
    machine.config("aigit-multi.fact.second", "v1:receive");
    machine.run_once_ok();
    assert_eq!(read(machine, "second")["sources"], json!({}));
    assert!(!programs.join("aigit-replacement.input").exists());
    machine.config_unset("aigit-multi.fact.first");
    machine.run_once_ok();
    assert_eq!(read(machine, "replacement")["sources"], json!({}));
    c.stop_and_assert_clean();
}

#[test]
fn local_capabilities_select_the_recipient_and_one_bad_reply_does_not_hide_the_other() {
    let c = Cluster::new("fact-capabilities", &["publisher", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    for name in ["first", "second", "private"] {
        a.config(&format!("aigit-multi.fact.{name}"), "v1:publish");
        write_fact(a, name, name.as_bytes());
    }
    let oid = write_fact(a, "second", b"evidence\n");
    let unused = write_fact(a, "undeclared", b"draft\n");
    a.run_once_ok();
    let sheet = c.remote_manifest_json(&a.machine_id());
    assert_eq!(sheet["facts"]["second"], oid);
    assert!(sheet["facts"]["undeclared"].is_null());
    receiver(b, "private", 1);
    receiver(b, "first", 2);
    receiver(b, "second", 1);
    b.config("aigit-multi.fact.first", "v1:receive");
    b.config("aigit-multi.fact.second", "v1:both");
    let bad = b.run_once();
    assert_eq!(bad.json["error"], "fact_plugin", "{bad:?}");
    assert!(has_alarm(&b.status_json(), "fact_plugin"));
    assert!(!b.inner.bin_dir.join("aigit-private.input").exists());
    let request = read(b, "second");
    assert_eq!(
        request,
        json!({"protocol":1,"op":"receive","machine":b.machine_id(),
        "main":b.main_commit(),"sources":{(a.machine_id()):oid}})
    );
    assert_eq!(
        b.inner.git(b.repo(), &["cat-file", "blob", &oid]),
        "evidence"
    );
    assert_ne!(
        b.inner.git_try(b.repo(), &["cat-file", "-e", &unused]).code,
        0
    );
    receiver(b, "first", 1);
    b.run_once_ok();
    assert!(!has_alarm(&b.status_json(), "fact_plugin"));
    assert_eq!(
        read(b, "first")["sources"][&a.machine_id()],
        sheet["facts"]["first"]
    );
    a.config_unset("aigit-multi.fact.second");
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(read(b, "second")["sources"], json!({}));
    c.stop_and_assert_clean();
}

#[test]
fn remote_models_follow_the_publishing_machine_and_keep_efforts_per_model() {
    let mut cluster = Cluster::new("remote-catalog", &["laptop", "build"]);
    let agent = aigit_test_kit::build_bin(
        std::path::Path::new(crate::common::multi_bin()),
        "aigit-agent",
        "aigit-agent",
    );
    let adapter = aigit_test_kit::build_bin(
        std::path::Path::new(crate::common::multi_bin()),
        "aigit-agent",
        "aigit-agent-hook",
    );
    let card = aigit_test_kit::build_bin(
        std::path::Path::new(crate::common::multi_bin()),
        "aigit-card",
        "aigit-card",
    );
    let dispatch = aigit_test_kit::build_bin(
        std::path::Path::new(crate::common::multi_bin()),
        "aigit-dispatch",
        "aigit-dispatch",
    );
    for machine in &mut cluster.machines {
        machine.inner.link_bin(&dispatch, "aigit-dispatch");
        machine.inner.link_bin(&agent, "aigit-agent");
        machine.inner.link_bin(&card, "aigit-card");
        machine.inner.aigit(machine.repo(), &["card", "install"]);
        machine.config("aigit-agent.host.codex.path", adapter.to_str().unwrap());
        let home = machine.inner.root.join("codex-catalog");
        fs::create_dir_all(&home).unwrap();
        machine.inner.set_env("CODEX_HOME", home.to_str().unwrap());
        fs::write(
            home.join("models_cache.json"),
            json!({"models":[
                {"slug":machine.name,"supported_reasoning_levels":[{"effort":"high"}]},
                {"slug":"secondary","supported_reasoning_levels":[{"effort":"low"}]}
            ]})
            .to_string(),
        )
        .unwrap();
    }
    let (reader, worker) = (&cluster.machines[0], &cluster.machines[1]);
    reader.install_origin();
    worker.install_origin_live();
    worker.config("aigit-card.ready.dispatch", "v1");
    worker.inner.aigit(worker.repo(), &["agent", "install"]);
    let tick = worker
        .inner
        .aigit_plain(worker.repo(), &["dispatch", "_tick"], &[], None);
    assert_eq!(tick.code, 0, "{tick:?}");
    worker.stop_sync();
    worker.run_once_ok();
    reader.run_once_ok();
    let models = reader.inner.aigit(
        reader.repo(),
        &["dispatch", "models", "codex", "--on", "build"],
    );
    assert_eq!(models["machine"], worker.machine_id());
    assert_eq!(models["dispatch"], true);
    assert_eq!(
        models["models"],
        json!([{"model":"build","efforts":["high"]},{"model":"secondary","efforts":["low"]}])
    );
    let all = reader.inner.aigit(
        reader.repo(),
        &["dispatch", "models", "codex", "--all-machines"],
    );
    let rows = all["machines"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["hosts"][0]["models"][0]["model"], "laptop");
    assert_eq!(rows[1]["hosts"][0]["models"], models["models"]);
    let send = |target: &str, effort: &str| {
        reader.inner.aigit_raw(
            reader.repo(),
            &[
                "card",
                "new",
                "--goal",
                "check catalog",
                "--to",
                "codex",
                "--model",
                "build",
                "--on",
                target,
                "--effort",
                effort,
            ],
            &[],
            None,
        )
    };
    assert_eq!(send("build", "low").json["error"], "effort");
    let sent = send("auto", "high");
    assert_eq!(sent.code, 0, "{sent:?}");
    assert_eq!(sent.json["card"]["on"], worker.machine_id());
    cluster.stop_and_assert_clean();
}

#[test]
fn missing_or_incompatible_version_providers_are_reported_before_install() {
    let c = Cluster::new("fact-protocol", &["a"]);
    let m = &c.machines[0];
    let before = c.remote_refs();
    for (key, option, code) in [
        ("aigit-multi.fact.extra", "v2:both", "protocol"),
        ("aigit-multi.drafts", "v1:missing", "plugin_not_found"),
        ("aigit-multi.check", "v2:example", "protocol"),
    ] {
        m.config(key, option);
        let result = m.multi(&["install", "origin", "--json"]);
        assert_eq!(result.json["error"], code, "{result:?}");
        m.config_unset(key);
        assert!(!m.status_json()["installed"].as_bool().unwrap());
        assert_eq!(before, c.remote_refs());
    }
    m.config("aigit-multi.drafts", "v1:custom");
    m.inner.write_exec(
        m.inner.bin_dir.join("aigit-custom"),
        r#"#!/bin/sh
cat > "$0.input"
printf '%s\n' '{"protocol":1,"ok":true,"op":"offer","result":{"changes":{},"landed":{}}}'
"#,
    );
    m.install_origin();
    assert_eq!(read(m, "custom")["op"], "offer");
    assert_eq!(read(m, "custom")["machine"], m.machine_id());
    let result = m.multi(&["uninstall", "--json"]);
    assert_eq!(result.code, 0, "{result:?}");
    assert_eq!(
        m.inner.git(m.repo(), &["config", "aigit-multi.drafts"]),
        "v1:custom"
    );
    c.stop_and_assert_clean();
}

#[test]
fn a_rejected_format_names_the_machine_and_stops_alarming_once_it_is_long_gone() {
    let c = Cluster::new("fact-old-format", &["oldbox", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    a.config("aigit-multi.fact.sample", "v1:publish");
    write_fact(a, "sample", b"old");
    a.run_once_ok();
    let id = a.machine_id();
    let reply = json!({"protocol":1,"op":"receive","ok":true,"result":{"peer_errors":[
        {"machine":id,"error":"format","text":"old layout"}
    ]}});
    b.inner.write_exec(
        b.inner.bin_dir.join("aigit-sample"),
        &format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{reply}'\n"),
    );
    b.config("aigit-multi.fact.sample", "v1:receive");
    b.run_once_ok();
    let expected = format!("机器 oldbox（{}） 的 sample 未接收", &id[..8]);
    let status = b.status_json();
    let alarm = crate::common::find_alarm(&status, "peer_error").expect("alarm while online");
    let text = alarm["text"].as_str().unwrap();
    assert!(text.starts_with(&expected), "{text}");
    assert!(text.contains("在那台机器上升级 aigit"), "{text}");

    let mut sheet = c.remote_manifest_json(&id);
    sheet["written"] = json!(1000);
    sheet["seq"] = json!(sheet["seq"].as_i64().unwrap() + 1);
    c.set_remote_manifest_json(a, &id, &sheet);
    b.run_once_ok();
    let status = b.status_json();
    assert!(!has_alarm(&status, "peer_error"), "{status}");
    assert_eq!(status["last_round"]["peer_errors"][0]["code"], "format");
    let shown = b.multi(&["status"]);
    assert!(shown.out.contains("old layout"), "{shown:?}");
}
