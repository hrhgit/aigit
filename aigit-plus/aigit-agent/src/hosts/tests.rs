mod peek;

use super::util::TestTempDir;
use super::{all, by_name, wake_adapter};
use crate::contract::WakeCapabilities;
use aigit_plugin_kit::git;
use std::path::Path;

#[test]
fn rust_client_uses_agys_deferred_address_and_keeps_native_allow_separate_from_delivery() {
    use crate::contract::Reply;
    use aigit_host_kit::{client, frame};
    use serde_json::{Value, json};

    let agy = by_name("agy").unwrap();
    let event = agy
        .parse(
            Some("PreToolUse"),
            &json!({
                "conversationId":"s", "artifactDirectoryPath":"test-app/brain/s/task",
                "toolCall":{"name":"run_command","args":{"CommandLine":"pwd"}},
            }),
        )
        .unwrap()
        .unwrap();
    let (noop, delivered) = agy.render_for_delivery(&event, &Reply::Nothing);
    assert!(!delivered);
    assert_eq!(noop.stdout, "{\"decision\":\"allow\"}\n");
    let mut replies = concat!(
        "{\"version\":1,\"ok\":true,\"lookup\":\"wake_address\",\"previous\":\"test-app\"}\n",
        "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"nothing\"},\"ack\":false}\n"
    )
    .as_bytes();
    let mut wire = Vec::new();
    let mut native = Vec::new();
    let code = client::exchange(
        &*agy,
        "sample",
        &event,
        &mut replies,
        &mut wire,
        &mut native,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(native, noop.stdout.as_bytes());
    let mut lines = wire.as_slice();
    let request: Value = frame::read_line(&mut lines, "request").unwrap();
    assert_eq!(request["lookups"], json!(["wake_address"]));
    assert_eq!(request["wake_witness"]["hint"], "test-app");
    let answer: Value = frame::read_line(&mut lines, "answer").unwrap();
    assert_eq!(
        answer,
        json!({"version":1,"lookup":"wake_address","result":null})
    );
    assert!(lines.is_empty() && replies.is_empty());
}

fn run_git(dir: &Path, args: &[&str]) {
    let mut cmd = git::command(dir);
    cmd.args(args);
    let out = git::output(&mut cmd, None).expect("run git");
    assert_eq!(out.code, 0, "git {args:?} failed: {}", out.stderr);
}

#[test]
fn builtin_hosts_order_names_lookup_and_wake_match_single_source() {
    let expected = aigit_host_kit::Bundled::BUILTINS.map(|host| host.as_str());
    assert_eq!(all().map(|host| host.name()).collect::<Vec<_>>(), expected);
    for host in all() {
        let id = host.name();
        let resolved = by_name(id).expect("by_name must resolve every host in all()");
        assert_eq!(resolved.name(), id);
        assert_eq!(resolved.capabilities(), host.capabilities());
        assert_eq!(resolved.before_tool_spec(), host.before_tool_spec());
        assert_eq!(resolved.can_wake(), host.can_wake());
        assert_eq!(resolved.wake_checks_idle(), host.wake_checks_idle());
        assert_eq!(resolved.can_resolve_lineage(), host.can_resolve_lineage());
        assert_eq!(resolved.hook_field_keys(), host.hook_field_keys());

        let wake = wake_adapter(id).expect("wake_adapter must resolve every built-in host");
        assert_eq!(
            wake.wake_capabilities(),
            WakeCapabilities {
                can_wake: host.can_wake(),
                checks_idle: host.wake_checks_idle(),
            }
        );
    }

    for id in ["", "claude", "codex", "Claude", "claude ", "demo"] {
        assert!(by_name(id).is_none());
        assert!(wake_adapter(id).is_none());
    }
}

#[test]
fn external_registration_cannot_override_reserved_builtin_names() {
    let tmp = TestTempDir::new("reserved-names");
    run_git(tmp.path(), &["init", "-q"]);
    let exe = std::env::current_exe().expect("current test executable");
    let exe_str = exe.to_str().expect("UTF-8 executable path");

    // Failing scenario: registering an external executable under any reserved built-in name
    // must be rejected by extension selection and must never shadow built-in resolution.
    for id in all().map(|host| host.name()) {
        run_git(
            tmp.path(),
            &[
                "config",
                "--local",
                &format!("aigit-agent.host.{id}.path"),
                exe_str,
            ],
        );
        let err = crate::extension::selected(tmp.path(), id)
            .expect_err("reserved built-in name must reject external registration");
        assert!(err.contains("是内置宿主"), "{id}: {err}");
        let host = by_name(id).expect("built-in host must remain selectable");
        assert_eq!(host.name(), id);
        assert!(wake_adapter(id).is_some());
    }

    // Passing control: the same executable under a non-reserved name is accepted.
    run_git(
        tmp.path(),
        &["config", "--local", "aigit-agent.host.demo.path", exe_str],
    );
    let selected = crate::extension::selected(tmp.path(), "demo")
        .expect("non-reserved external host must be selectable");
    assert_eq!(selected, exe);
    assert!(by_name("demo").is_none());
}
