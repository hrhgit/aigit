//! Interrupt only the request under test. Publishing, queue processing, recovery
//! and the host's response all go through the installed command entry points.

use crate::common::{Scene, base, bin_dir, post_tool, write_exec, write_stdin};
use serde_json::{Value, json};
use std::fs;
use std::process::{Child, Command, Output, Stdio};

const INTERCEPT: &str = include_str!("intercept.py");

fn start(scene: &Scene, event: Value, mode: &str) -> Child {
    let _ = fs::remove_file(scene.root.join("fault"));
    let wrapper = scene.root.join("interrupt");
    write_exec(&wrapper, INTERCEPT);
    let mut cmd = Command::new(crate::common::claude_bin());
    scene.env(&mut cmd);
    cmd.args(["hook", event["hook_event_name"].as_str().unwrap()])
        .current_dir(scene.dir("a"))
        .env("AIGIT_EXE", wrapper)
        .env("REAL_AIGIT", bin_dir().join("aigit"))
        .env("DIR_STATE", scene.state_file("a"))
        .env("INTERRUPT", mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    write_stdin(&mut child, event.to_string().as_bytes(), false);
    child
}

fn hook(scene: &Scene, event: Value, mode: &str) -> Output {
    let out = start(scene, event, mode).wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    if mode != "normal" {
        assert_eq!(
            fs::read_to_string(scene.root.join("fault")).as_deref().ok(),
            Some(mode),
            "{out:?}"
        );
    }
    out
}

fn stop(scene: &Scene, mode: &str) -> Output {
    let mut event = base(&scene.dir("a"), "s", "Stop");
    event["stop_hook_active"] = json!(false);
    event["background_tasks"] = json!([]);
    hook(scene, event, mode)
}

fn calls(scene: &Scene) -> Vec<Value> {
    fs::read_to_string(scene.root.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn edited(label: &str) -> Scene {
    let scene = Scene::new(label, &["a"]);
    scene.session_start("a", "s");
    scene.edit("a", "s", "src/lib.rs", "pub fn landed() {}\n");
    scene
}

fn assert_landed(scene: &Scene, out: &Output, version: &str) {
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    scene.settle();
    let entries = scene.queue();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["version"], version);
    assert_eq!(entries[0]["state"], "landed");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn landed() {}\n");
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn ordinary_stop_lands_once_and_stays_silent() {
    let scene = edited("normal-stop");
    let version = scene.version("a");
    let out = stop(&scene, "normal");
    assert_landed(&scene, &out, &version);
    assert_eq!(calls(&scene).len(), 1);
    assert!(!scene.root.join("wait").exists());
}

#[test]
fn interrupted_before_acceptance_retries_the_saved_request_once() {
    let scene = edited("interrupt-before");
    let version = scene.version("a");
    let out = stop(&scene, "before");
    let log = calls(&scene);
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0][0], log[1][0]);
    for field in ["change", "version", "message", "files"] {
        assert_eq!(log[0][1][field], log[0][0][field], "{log:?}");
    }
    assert_landed(&scene, &out, &version);
}

#[test]
fn lost_acceptance_still_settles_a_real_denial_at_this_boundary() {
    let scene = edited("interrupt-denied");
    scene.pre_land("echo 'fix src/lib.rs' >&2; exit 1");
    let out = stop(&scene, "lost");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    assert!(Scene::said(&reply).contains("fix src/lib.rs"), "{out:?}");
    assert_eq!(calls(&scene).len(), 1);
    assert_eq!(scene.queue().len(), 1);
    assert!(scene.stop("a", "s", Some(0), true).is_null());
}

#[test]
fn interrupted_after_main_moves_recovers_without_resending() {
    let scene = edited("interrupt-after");
    let version = scene.version("a");
    let out = stop(&scene, "after_land");
    assert!(fs::read(scene.root.join("answer")).unwrap().is_empty());
    assert_eq!(calls(&scene).len(), 1);
    assert_landed(&scene, &out, &version);
}

#[test]
fn a_real_external_landing_with_null_entry_finishes_the_request() {
    let scene = edited("null-entry");
    let version = scene.version("a");
    let out = stop(&scene, "external");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let answer: Value =
        serde_json::from_slice(&fs::read(scene.root.join("answer")).unwrap()).unwrap();
    assert_eq!(answer["state"], "landed", "{answer}");
    assert_eq!(answer["version"], version);
    assert_eq!(answer.get("entry"), Some(&Value::Null));
    assert_eq!(calls(&scene).len(), 1);
    assert!(scene.queue().is_empty());
    assert!(!scene.root.join("wait").exists());
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert!(scene.agent_status("a")["unconfirmed"].is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn landed() {}\n");
}

#[test]
fn noop_finishes_immediately_when_main_already_has_the_content() {
    let scene = edited("enqueue-noop");
    let out = stop(&scene, "noop");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(calls(&scene).len(), 1);
    assert_eq!(scene.queue()[0]["state"], "noop");
    assert!(!scene.root.join("wait").exists());
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn lost_receipt_for_waiting_check_never_reissues_enqueue() {
    let scene = edited("lost-waiting");
    scene.config("aigit-agent.turnEndWait", "0");
    scene.pre_land("echo '{\"decision\":\"pending\", \"reason\":\"not yet\"}'");
    let version = scene.version("a");
    let out = stop(&scene, "lost");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    scene.settle();
    assert!(scene.root.join("wait").exists());
    assert_eq!(calls(&scene).len(), 1);
    let st = scene.agent_status("a");
    assert_eq!(st["landing"][0]["version"], version);
    assert_eq!(st["landing"][0]["state"], "waiting");
    assert!(st["unconfirmed"].is_null());
    assert_eq!(st["held"], json!([]));
}

#[test]
fn incomplete_or_wrong_receipt_requires_verification() {
    let scene = edited("wrong-receipt");
    let version = scene.version("a");
    let out = stop(&scene, "wrong");
    assert_eq!(calls(&scene).len(), 1);
    assert_landed(&scene, &out, &version);
}

#[test]
fn explicit_command_refusal_is_visible_without_a_transport_retry_or_todo() {
    let scene = edited("refused");
    let version = scene.version("a");
    let out = stop(&scene, "refused");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(calls(&scene).len(), 1);
    let st = scene.agent_status("a");
    assert_eq!(st["request_error"]["version"], version, "{st}");
    assert_eq!(st["request_error"]["code"], "invalid");
    assert_eq!(st["request_error"]["reason"], "invalid request");
    assert!(st["unconfirmed"].is_null());
    assert_eq!(st["held"], json!([]));
    scene.read("a", "s");
    assert!(scene.queue().is_empty());
    scene.edit("a", "s", "src/lib.rs", "pub fn fixed() {}\n");
    assert!(scene.agent_status("a")["request_error"].is_null());
}

#[test]
fn timeout_is_bounded_reported_once_then_withdrawn_after_recovery() {
    let scene = edited("timeout-bounded");
    let version = scene.version("a");
    let out = stop(&scene, "timeout");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&version),
        "{out:?}"
    );
    assert_eq!(calls(&scene).len(), 2);
    let st = scene.agent_status("a");
    assert_eq!(st["unconfirmed"]["version"], version, "{st}");
    assert!(
        st["unconfirmed"]["reason"]
            .as_str()
            .unwrap()
            .contains("timeout")
    );
    assert_eq!(st["held"], json!([]));
    let again = stop(&scene, "timeout");
    assert!(
        again.stdout.is_empty() && again.stderr.is_empty(),
        "{again:?}"
    );
    assert_eq!(calls(&scene).len(), 3);
    let final_stop = stop(&scene, "normal");
    assert_landed(&scene, &final_stop, &version);
    assert_eq!(calls(&scene).len(), 4);
    assert!(scene.agent_status("a")["unconfirmed"].is_null());
}

#[test]
fn incomplete_lookup_cannot_authorize_a_second_enqueue() {
    for mode in ["offline", "partial"] {
        let scene = edited(mode);
        let version = scene.version("a");
        let out = stop(&scene, mode);
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("核实失败"),
            "{out:?}"
        );
        assert_eq!(calls(&scene).len(), 1);
        let again = stop(&scene, mode);
        assert!(again.stdout.is_empty() && again.stderr.is_empty());
        assert_eq!(calls(&scene).len(), 1);
        assert_eq!(scene.agent_status("a")["unconfirmed"]["version"], version);
        scene.read("a", "s");
        scene.settle();
        assert_eq!(scene.queue()[0]["version"], version);
        assert!(scene.agent_status("a")["unconfirmed"].is_null());
    }
}

fn read(scene: &Scene) -> Value {
    let dir = scene.dir("a");
    post_tool(&dir, "s", "Read", json!({"file_path": dir.join("g.txt")}))
}

#[test]
fn passed_check_recovery_keeps_the_version_and_its_files_summary() {
    let scene = edited("prior-version");
    let version = scene.version("a");
    scene.pre_bash("a", "s", "chk", "cargo test");
    let mut event = post_tool(
        &scene.dir("a"),
        "s",
        "Bash",
        json!({"command": "cargo test"}),
    );
    event["tool_use_id"] = json!("chk");
    event["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
    let out = hook(&scene, event, "offline");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(scene.agent_status("a")["unconfirmed"]["version"], version);
    scene.write("a", "g.txt", "dirty\n");
    let recovered = hook(&scene, read(&scene), "normal");
    assert_landed(&scene, &recovered, &version);
    let log = calls(&scene);
    assert_eq!(log.len(), 2);
    assert_eq!(log[0][0], log[1][0]);
    assert_eq!(log[0][0]["files"], 3);
    assert_eq!(scene.on_main("g.txt").unwrap(), "g\n");
}

#[test]
fn commit_retry_preserves_the_subject_and_omitted_files_field() {
    let scene = edited("commit-retry");
    let dir = scene.dir("a");
    scene.git(&dir, &["commit", "-am", "Original 提交"]);
    let event = post_tool(
        &dir,
        "s",
        "Bash",
        json!({"command":"git commit -am original"}),
    );
    let out = hook(&scene, event, "offline");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("未确认"));
    let version = scene.version("a");
    let recovered = hook(&scene, read(&scene), "normal");
    assert_landed(&scene, &recovered, &version);
    let log = calls(&scene);
    assert_eq!(log.len(), 2);
    assert_eq!(log[0][0], log[1][0]);
    assert!(log[0][0].get("files").is_none());
    assert_eq!(log[0][0]["message"], "Original 提交");
}

#[test]
fn new_version_at_a_new_boundary_supersedes_an_unreachable_request() {
    let scene = edited("replace-intent");
    let first = scene.version("a");
    stop(&scene, "offline");
    scene.write("a", "src/lib.rs", "pub fn newer() {}\n");
    let out = stop(&scene, "normal");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let log = calls(&scene);
    assert_eq!(log.len(), 2);
    assert_eq!(log[0][0]["version"], first);
    assert_ne!(log[1][0]["version"], first);
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["version"], log[1][0]["version"]);
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn newer() {}\n");
    assert!(scene.agent_status("a")["unconfirmed"].is_null());
}

#[test]
fn manual_cancel_after_acceptance_ends_the_request_across_hooks() {
    let scene = edited("manual-cancel");
    scene.pre_land("echo '{\"decision\":\"pending\"}'");
    scene.config("aigit-agent.turnEndWait", "0");
    let out = stop(&scene, "cancel");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(scene.queue()[0]["state"], "canceled");
    assert!(scene.state("a")["landing"]["pending"].is_null());
    hook(&scene, read(&scene), "normal");
    stop(&scene, "normal");
    assert_eq!(calls(&scene).len(), 1);
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn a_replacement_in_the_same_queue_row_never_confirms_the_old_version() {
    let scene = edited("same-row");
    scene.pre_land("echo '{\"decision\":\"pending\"}'");
    scene.config("aigit-agent.turnEndWait", "0");
    let first = scene.version("a");
    let out = stop(&scene, "replace");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert!(!scene.root.join("wait").exists());
    let receipt: Value =
        serde_json::from_slice(&fs::read(scene.root.join("answer")).unwrap()).unwrap();
    assert_eq!(receipt["version"], first);
    hook(&scene, read(&scene), "normal");
    assert_eq!(calls(&scene).len(), 1);
    let entries = scene.queue();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["entry"], receipt["entry"]);
    assert_ne!(entries[0]["version"], first);
    assert_eq!(entries[0]["version"], scene.version("a"));
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn a_denial_that_was_current_at_queue_wait_cannot_override_new_publication() {
    let scene = edited("publish-after-wait");
    scene.pre_land("echo 'denied v1' >&2; exit 1");
    let first = scene.version("a");
    let out = stop(&scene, "publish_after_wait");
    assert!(scene.root.join("wait").exists());
    assert_ne!(scene.version("a"), first);
    assert_eq!(scene.queue()[0]["state"], "rejected");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn waiting_on_v1_does_not_deliver_a_same_number_v2_denial() {
    let scene = edited("replaced-while-waiting");
    let first = scene.version("a");
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:g.txt\" | grep -q replaced; then echo 'denied v2' >&2; exit 1; fi\n\
         echo '{\"decision\":\"pending\"}'",
    );
    scene.config("aigit-agent.turnEndWait", "3");
    let out = stop(&scene, "replace_before_wait");
    let entries = scene.queue();
    assert_eq!(entries.len(), 1);
    assert_ne!(entries[0]["version"], first);
    assert_eq!(entries[0]["state"], "rejected", "{entries:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let next = scene.stop("a", "s", Some(0), false);
    assert!(Scene::said(&next).contains("denied v2"), "{next}");
}

#[test]
fn closed_change_ends_recovery() {
    let scene = edited("closed-during-enqueue");
    let out = stop(&scene, "closed");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    hook(&scene, read(&scene), "normal");
    assert_eq!(calls(&scene).len(), 1);
    assert!(scene.queue().is_empty());
    assert!(scene.state("a")["landing"]["pending"].is_null());
}

#[test]
fn an_external_landing_clears_pending_in_status_then_on_event() {
    let scene = edited("resolved-on-event");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.wake", "false");
    stop(&scene, "offline");
    let version = scene.version("a");
    assert_eq!(scene.agent_status("a")["unconfirmed"]["version"], version);
    assert_eq!(scene.aigit(&scene.dir("a"), &["land"])["ok"], true);
    assert!(scene.agent_status("a")["unconfirmed"].is_null());
    scene.drain_plugins();
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["version"], version);
}

#[test]
fn hook_crash_on_either_side_of_acceptance_recovers_from_state_alone() {
    for mode in ["crash_before", "crash_after"] {
        let scene = edited(mode);
        let version = scene.version("a");
        let mut event = base(&scene.dir("a"), "s", "Stop");
        event["background_tasks"] = json!([]);
        let child = start(&scene, event, mode);
        assert!(!child.wait_with_output().unwrap().status.success());
        assert_eq!(fs::read_to_string(scene.root.join("fault")).unwrap(), mode);
        let pending = scene.state("a")["landing"]["pending"].clone();
        assert_eq!(pending["version"], version, "{pending}");
        assert!(pending["dir_id"].is_string());
        let recovered = hook(&scene, read(&scene), "normal");
        assert_landed(&scene, &recovered, &version);
        let log = calls(&scene);
        if mode == "crash_before" {
            assert_eq!(log.len(), 2);
            assert_eq!(log[0][0], log[1][0]);
        } else {
            assert_eq!(log.len(), 1);
        }
    }
}

#[test]
fn recovery_waits_for_open_tasks_across_hook_actors() {
    let scene = edited("held-recovery");
    let version = scene.version("a");
    stop(&scene, "offline");
    let helper = crate::common::Sub {
        id: "helper",
        parent: None,
    };
    let mut bg = crate::common::post_tool(
        &scene.dir("a"),
        "s",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    hook(&scene, bg, "normal");
    hook(&scene, scene.sent_by(read(&scene), helper), "normal");
    hook(&scene, read(&scene), "normal");
    assert_eq!(calls(&scene).len(), 1);
    assert!(scene.queue().is_empty());
    let out = stop(&scene, "normal");
    assert_landed(&scene, &out, &version);
    assert_eq!(calls(&scene).len(), 2);
}

#[test]
fn same_change_and_version_reattached_to_another_directory_stop_recovery() {
    let scene = Scene::new("changed-owner", &["a", "b"]);
    scene.edit("a", "s", "src/lib.rs", "owned by a\n");
    scene.edit("b", "t", "g.txt", "owned by b\n");
    let id = scene.status("b")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = scene.aigit(&scene.dir("b"), &["show", &id]);
    let mut dir = other["dir"].clone();
    assert!(dir["id"].is_string(), "{other}");
    dir.as_object_mut()
        .unwrap()
        .retain(|name, _| matches!(name.as_str(), "id" | "machine" | "path" | "git_dir"));
    fs::write(scene.root.join("other-dir"), dir.to_string()).unwrap();
    let change = scene.status("a")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = stop(&scene, "reattach");
    let moved = scene.aigit(&scene.repo, &["show", &change]);
    assert_eq!(moved["dir"]["id"], dir["id"]);
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(calls(&scene).len(), 1);
    assert!(scene.state("a")["landing"]["pending"].is_null());
    assert!(scene.queue().is_empty());
}

#[test]
fn cancellation_between_last_probe_and_resend_is_final() {
    let scene = edited("cancel-in-gap");
    scene.pre_land("echo waiting; exit 2");
    let _ = stop(&scene, "cancel_in_gap");
    let inter: Value =
        serde_json::from_slice(&fs::read(scene.root.join("intervening")).unwrap()).unwrap();
    assert_eq!(inter["state"], "canceled", "{inter}");
    let log = calls(&scene);
    assert_eq!(log.len(), 2, "{log:?}");
    let q = scene.queue();
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0]["state"], "canceled");
    assert!(scene.agent_status("a")["unconfirmed"].is_null());
}
