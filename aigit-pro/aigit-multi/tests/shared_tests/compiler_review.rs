//! Exact compiler evidence across the real shared-fact receiver.
use super::{Cluster, Machine, install};

#[test]
fn compiler_review_prefers_verified_remote_evidence_before_and_after_local_fallback() {
    use aigit_diagnostics_kit::{self as diagnostics, build::system, review::Request};
    use aigit_plugin_kit::hash::sha256_hex;
    use std::fs;

    const CHECK: &str = "cargo check --offline --message-format=json";
    let c = Cluster::new("shared-compiler-review", &["ci", "early", "late"]);
    let (ci, early, late) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    install(&c);
    for m in [ci, early, late] {
        m.config("aigit-test.cmd", CHECK);
        m.config("aigit-test.fastCmd", CHECK);
        // Fast checks strip inherited launcher logging, then apply explicit
        // build settings. Keep that input equal across both kinds of check.
        m.config("aigit-test.env", "RUST_LOG=off");
    }

    // All three repositories use the same tooling on this machine. Override
    // their private bin paths so the commands see the same build inputs.
    let path = aigit_test_kit::test_path([ci.inner.bin_dir.clone()]);
    let path = path.to_str().unwrap();
    let run = |m: &Machine, args: &[&str], input: Option<&[u8]>, flags: &str| {
        m.inner.aigit_plain(
            m.repo(),
            args,
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("PATH", path),
                ("RUSTFLAGS", flags),
            ],
            input,
        )
    };
    let w = ci.connect("author");
    ci.write(
        &w,
        "Cargo.toml",
        "[package]\nname='compare'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    ci.write(&w, "src/lib.rs", "pub fn value() -> u32 { 1 }\n");
    ci.land(&w);
    assert_eq!(run(ci, &["test", "run", "--json"], None, "").code, 0);
    ci.run_once_ok();

    ci.write(&w, "src/lib.rs", "pub fn value() -> u32 { false }\n");
    ci.land(&w);
    let broken = ci.main_commit();
    ci.run_once_ok();
    for m in [early, late] {
        m.run_once_ok();
        assert_eq!(m.main_commit(), broken);
    }
    let result = run(ci, &["test", "run", "--json"], None, "");
    assert_eq!(result.code, 1, "{result:?}");
    let history = run(ci, &["test", "history", "--json"], None, "").json;
    let round = history["rounds"].as_array().unwrap().last().unwrap();
    let item = &round["items"][0];
    let attempt = round["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == item["attempt"])
        .unwrap();
    let request = |m: &Machine| Request {
        base: broken.clone(),
        version: broken.clone(),
        definition: diagnostics::definition(m.repo()).unwrap(),
        block: None,
        command_hash: sha256_hex(CHECK.as_bytes()),
        system: serde_json::from_value(attempt["system"].clone()).unwrap(),
        diagnostics: serde_json::from_value(attempt["diagnostics"]["comparable"].clone()).unwrap(),
        tests: Vec::new(),
    };
    let ask = |m: &Machine, request: &Request, flags: &str| {
        let body = serde_json::to_vec(request).unwrap();
        let out = run(m, &["test", "_review", "--json"], Some(&body), flags);
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    let early_request = request(early);
    let local = ask(early, &early_request, "");
    assert_eq!(local["origin"]["source"], "local", "{local}");
    assert_eq!(local["origin"]["commit"], broken);

    ci.run_once_ok();
    for m in [early, late] {
        m.run_once_ok();
    }
    let late_request = request(late);
    for (m, request) in [(early, &early_request), (late, &late_request)] {
        let remote = ask(m, request, "");
        assert_eq!(remote["origin"]["source"], "remote", "{remote}");
        assert_eq!(remote["origin"]["commit"], broken);
        assert_eq!(remote["origin"]["all_errors"], true);
        assert!(remote["retry"].is_null());
    }
    let versions = late.data_dir().join("test/fast/versions").join(&broken);
    assert!(
        !versions.exists(),
        "remote evidence already covers this check"
    );

    // The same target command with different actual compiler flags cannot
    // reuse the received result even though the configured label is equal.
    let flags = "--cfg review_different_environment";
    let mut different = late_request;
    different.system = system(
        late.repo(),
        &[
            ("PATH".into(), path.into()),
            ("RUSTFLAGS".into(), flags.into()),
            ("RUST_LOG".into(), "off".into()),
        ],
        CHECK,
    );
    let fallback = ask(late, &different, flags);
    assert_eq!(fallback["origin"]["source"], "local", "{fallback}");
    assert!(fs::read_dir(versions).unwrap().next().is_some());
    c.stop_and_assert_clean();
}

#[test]
fn remote_skips_b_and_the_passing_c_is_reused_to_retry_the_pending_version() {
    use aigit_diagnostics_kit::{self as diagnostics, cargo_errors, review::Request};
    use aigit_plugin_kit::hash::sha256_hex;

    const CHECK: &str = "cargo check --offline --message-format=json";
    let cluster = Cluster::new("shared-review-skip", &["ci", "client"]);
    let (ci, client) = (&cluster.machines[0], &cluster.machines[1]);
    install(&cluster);
    for machine in [ci, client] {
        machine.config("aigit-test.cmd", CHECK);
        machine.config("aigit-test.fastCmd", CHECK);
        machine.config("aigit.follow", "false");
    }
    let path = aigit_test_kit::test_path([ci.inner.bin_dir.clone()]);
    let env = [("AIGIT_NO_RUNNER", "1"), ("PATH", path.to_str().unwrap())];
    let w = ci.connect("author");
    ci.write(
        &w,
        "Cargo.toml",
        "[package]\nname='compare'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    ci.write(
        &w,
        "src/lib.rs",
        "mod other;\npub fn value() -> u32 { 1 }\n",
    );
    ci.write(&w, "src/other.rs", "");
    ci.land(&w);
    ci.write(
        &w,
        "src/lib.rs",
        "mod other;\npub fn value() -> u32 { false }\n",
    );
    ci.land(&w);
    let broken = ci.main_commit();
    ci.run_once_ok();
    client.run_once_ok();

    let pending = client.connect("pending");
    let edit = "pub fn pending() -> u32 { 42 }\n";
    client.write(&pending, "src/other.rs", edit);
    let published = client.publish(&pending);
    let version = published["published"].as_str().unwrap();
    let active = client.inner.exec(
        "cargo",
        &pending,
        &["check", "--offline", "--message-format=json"],
        &env,
        None,
    );
    assert_eq!(active.code, 101, "{active:?}");
    let diagnostics = cargo_errors(active.out.as_bytes()).expect("actual compiler error");
    assert_eq!(diagnostics[0].code, "E0308");

    ci.write(
        &w,
        "src/lib.rs",
        "mod other;\npub fn value() -> u32 { 2 }\n",
    );
    ci.land(&w);
    let fixed = ci.main_commit();
    let tested = ci
        .inner
        .aigit_plain(ci.repo(), &["test", "run", "--json"], &env, None);
    assert_eq!(tested.code, 0, "{tested:?}");
    ci.run_once_ok();
    client.run_once_ok();
    assert_eq!(client.main_commit(), fixed);
    let history =
        |commit: &str| super::call(client, &["test", "history", commit], 0)["rounds"].clone();
    assert_eq!(history(&broken), serde_json::json!([]));
    let green = history(&fixed);
    let attempt = &green[0]["attempts"][0];
    let request = Request {
        base: broken.clone(),
        version: version.into(),
        definition: diagnostics::definition(client.repo()).unwrap(),
        block: None,
        command_hash: sha256_hex(CHECK.as_bytes()),
        system: serde_json::from_value(attempt["system"].clone()).unwrap(),
        diagnostics,
        tests: Vec::new(),
    };
    let body = serde_json::to_vec(&request).unwrap();
    let reply =
        client
            .inner
            .aigit_plain(&pending, &["test", "_review", "--json"], &env, Some(&body));
    assert_eq!(reply.code, 0, "{reply:?}");
    assert_eq!(reply.json["origin"]["commit"], broken, "{reply:?}");
    assert_eq!(reply.json["origin"]["source"], "local");
    assert_eq!(reply.json["retry"]["version"], version);
    assert_eq!(reply.json["retry"]["main"], fixed);
    assert_eq!(reply.json["retry"]["exit_code"], 0);
    let versions = client.data_dir().join("test/fast/versions");
    assert!(versions.join(broken).exists());
    assert!(
        !versions.join(&fixed).exists(),
        "exact remote C result was available"
    );
    assert_eq!(client.main_commit(), fixed);
    assert_eq!(
        std::fs::read_to_string(pending.join("src/other.rs")).unwrap(),
        edit
    );
    cluster.stop_and_assert_clean();
}
