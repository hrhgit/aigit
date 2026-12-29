//! Waking an idle agy session from outside (docs/plus/agent/wake.md).

use crate::common;
#[path = "agy_wake/transport.rs"]
mod transport;
use crate::wake_server;

use common::wake::{
    FakeAgy, WAKE_ENDPOINT, agy_edit, agy_hook, agy_session_start, agy_stop, tell_cmd,
    wake_token_raw, write_agy_log,
};
use common::{Scene, undelivered};
use serde_json::json;
use std::fs;
use std::process::Command;

fn status_text(scene: &Scene) -> String {
    let mut cmd = Command::new(common::bin_dir().join("aigit-agent"));
    cmd.arg("status").current_dir(&scene.repo);
    scene.env(&mut cmd);
    let out = cmd.output().expect("run status");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Prepare an idle agy session in `a` wired to a running `FakeAgy` and a token.
fn idle_agy_scene(label: &str, session: &str) -> (Scene, FakeAgy, String) {
    let scene = Scene::new(label, &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", session, fake.port);
    agy_session_start(&scene, "a", session);
    assert_eq!(agy_stop(&scene, "a", session, true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());
    (scene, fake, token)
}

#[test]
fn idle_tell_todo_wakes_agy_with_same_text_as_turn_end() {
    let (scene, fake, token) = idle_agy_scene("wake-ok", "sess-idle-1");

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "test-fail",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：主干坏了，请修",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");

    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "expected one wake request: {reqs:?}");
    let req = &reqs[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, WAKE_ENDPOINT);
    assert_eq!(
        req.headers
            .get("x-antigravity-csrf-token")
            .map(String::as_str),
        Some(token.as_str())
    );
    assert_eq!(req.body["cascadeId"], "sess-idle-1");
    assert_eq!(req.body["deliveryStrategy"], "DELIVERY_STRATEGY_WHEN_IDLE");
    assert_eq!(
        req.body["items"][0]["text"],
        "aigit 转交：aigit-test：主干坏了，请修"
    );

    let st = scene.agent_status("a");
    assert_eq!(st["held"], json!([]), "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");
    assert!(st["woken"]["at"].is_u64(), "{st}");
}

#[test]
fn busy_session_is_not_woken() {
    let scene = Scene::new("wake-busy", &["a"]);
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-busy", fake.port);
    agy_session_start(&scene, "a", "sess-busy");

    // 1. Last hook is PostToolUse (mid-turn).
    agy_edit(&scene, "a", "sess-busy", "f.txt", "one\nchanged\nthree\n");
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：忙时来了",
        ],
    );
    assert!(fake.take().is_empty());
    assert!(scene.agent_status("a")["idle"].is_null());

    // 2. Stop with fullyIdle: false: the model has stopped, so it takes the todo
    //    at this stop. Idle stays unconfirmed, which never wakes agy from outside.
    let handed = agy_stop(&scene, "a", "sess-busy", false, false);
    assert_eq!(handed["decision"], "continue", "{handed}");
    assert!(handed["reason"].as_str().unwrap().contains("忙时来了"));
    assert_eq!(agy_stop(&scene, "a", "sess-busy", false, false), json!({}));
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["idle_confirmed"], false, "{st}");
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k2",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：还在等后台",
        ],
    );
    assert!(fake.take().is_empty());

    // 3. Stop that returned Continue (still busy because we kept it going).
    let stop_cont = agy_stop(&scene, "a", "sess-busy", true, false);
    assert_eq!(stop_cont["decision"], "continue", "{stop_cont}");
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k3",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：续行中",
        ],
    );
    assert!(fake.take().is_empty());
    assert_eq!(undelivered(&scene, "a").len(), 1);

    // 4. A live subagent does not clear main's idle flag, but still blocks
    //    waking agy (`checks_idle: false`); main's own hook flips idle to Busy.
    tell_cmd(&scene, "a", &["--key", "k3", "--clear"]);
    assert_eq!(agy_stop(&scene, "a", "sess-busy", true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "sub-1",
            "rootConversationId": "sess-busy",
            "cwd": scene.dir("a")
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_u64());
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k4",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：子 agent 正在干活",
        ],
    );
    assert!(fake.take().is_empty());
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 1,
            "conversationId": "sess-busy",
            "rootConversationId": "sess-busy",
            "cwd": scene.dir("a")
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_null());
}

#[test]
fn idle_note_does_not_wake() {
    let (scene, fake, _) = idle_agy_scene("wake-note", "sess-note");

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "aigit-bigfile：文件偏大",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "idle stays set: {st}");
    assert!(st["woken"].is_null(), "woken stays unset: {st}");
    assert_eq!(undelivered(&scene, "a").len(), 1);
}

#[test]
fn wrong_token_or_missing_port_or_no_token_records_failure_and_keeps_note() {
    // 1. No wake-token file yet: fail without creating the token file.
    let scene = Scene::new("wake-no-token", &["a"]);
    let fake = FakeAgy::start("unused");
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-notok", fake.port);
    agy_session_start(&scene, "a", "sess-notok");
    agy_stop(&scene, "a", "sess-notok", true, false);

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：请修",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true);
    assert!(fake.take().is_empty());
    assert!(!scene.data().join("agent/wake-token").exists());
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("wake-token"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "idle stays on failure: {st}");
    assert_eq!(undelivered(&scene, "a").len(), 1);
    let human = status_text(&scene);
    assert!(human.contains("叫醒失败"), "{human}");

    // 2. Wrong token -> 401.
    let scene = Scene::new("wake-401", &["a"]);
    let _ = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start("different-secret");
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-401", fake.port);
    agy_session_start(&scene, "a", "sess-401");
    agy_stop(&scene, "a", "sess-401", true, false);
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：401 测",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(fake.take().len(), 1);
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["woken"]["why"].as_str().unwrap().contains("401"), "{st}");
    assert!(st["idle"].is_u64());
    assert_eq!(undelivered(&scene, "a").len(), 1);

    // 3. Port not found in logs.
    let scene = Scene::new("wake-noport", &["a"]);
    let _ = wake_token_raw(&scene, &scene.repo, &[]);
    agy_session_start(&scene, "a", "sess-noport");
    agy_stop(&scene, "a", "sess-noport", true, false);
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：缺端口",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(!st["woken"]["why"].as_str().unwrap().is_empty(), "{st}");
    assert_eq!(undelivered(&scene, "a").len(), 1);
}

#[test]
fn unconfirmed_version_todo_waits_and_wakes_once_confirmed() {
    let scene = Scene::new("wake-premise", &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-prem", fake.port);

    agy_session_start(&scene, "a", "sess-prem");
    agy_edit(&scene, "a", "sess-prem", "f.txt", "v1\n");
    let v1 = scene.version("a");
    agy_edit(&scene, "a", "sess-prem", "f.txt", "v2\n");
    let v2 = scene.version("a");
    assert_ne!(v1, v2);
    assert_eq!(agy_stop(&scene, "a", "sess-prem", true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "x",
            "--todo",
            "--version",
            &v1,
            "--to-responsible",
            "--text",
            "aigit-crosscheck：改一下 g.txt",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "{st}");
    assert!(st["woken"].is_null(), "{st}");
    assert_eq!(st["held"][0]["reason"], "unconfirmed", "{st}");

    let (code, conf) = tell_cmd(&scene, "a", &["--key", "x", "--version", &v2]);
    assert_eq!(code, 0, "{conf}");
    assert_eq!(conf["confirmed"], true, "{conf}");
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    assert_eq!(
        reqs[0].body["items"][0]["text"],
        "aigit 转交：aigit-crosscheck：改一下 g.txt"
    );
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["held"], json!([]));
}

#[test]
fn wake_config_false_disables_waking() {
    let (scene, fake, _) = idle_agy_scene("wake-disabled", "sess-off");
    scene.config("aigit-agent.wake", "false");

    let (code, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：关掉了",
        ],
    );
    assert_eq!(code, 0);
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64());
    assert!(st["woken"].is_null());
    assert_eq!(undelivered(&scene, "a").len(), 1);
}

#[test]
fn event_refresh_wakes_idle_session_on_rejected_landing_and_main_conflict() {
    let scene = Scene::new("wake-event-reject", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.turnEndWait", "0");
    let gate = scene.root.join("reject-go");
    scene.pre_land(&format!(
        "while [ ! -f '{}' ]; do sleep 0.05; done\necho 'lint 没过' >&2\nexit 1",
        gate.display()
    ));
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-rej", fake.port);

    agy_session_start(&scene, "a", "sess-rej");
    agy_edit(&scene, "a", "sess-rej", "f.txt", "one\nnew-a\nthree\n");
    assert_eq!(agy_stop(&scene, "a", "sess-rej", true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());
    fs::write(&gate, "go").unwrap();

    scene.settle();
    scene.drain_plugins();
    common::wait_for("rejected landing wake", || {
        fake.count() > 0 && scene.agent_status("a")["woken"].is_object()
    });

    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "rejected landing should wake: {reqs:?}");
    let text = reqs[0].body["items"][0]["text"].as_str().unwrap();
    assert!(text.contains("没能进主干"), "{text}");
    assert!(text.contains("lint 没过"), "{text}");
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["held"], json!([]), "{st}");

    let scene2 = Scene::new("wake-event-conflict", &["a", "b"]);
    scene2.agent(&scene2.repo, &["install", "--json"]);
    let (_, token2) = wake_token_raw(&scene2, &scene2.repo, &[]);
    let fake2 = FakeAgy::start(&token2);
    write_agy_log(&scene2, "cli-20261207_120000.log", "sess-b2", fake2.port);
    agy_session_start(&scene2, "b", "sess-b2");
    assert_eq!(agy_stop(&scene2, "b", "sess-b2", true, false), json!({}));
    scene2.write("b", "f.txt", "one\ntwo-b\nthree\n");
    scene2.aigit(&scene2.dir("b"), &["publish"]);
    assert!(scene2.agent_status("b")["idle"].is_u64());
    scene2.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene2.stop("a", "sa", Some(0), false).is_null());
    scene2.settle();
    scene2.drain_plugins();
    common::wait_for("main conflict wake", || {
        fake2.count() > 0 && scene2.agent_status("b")["woken"].is_object()
    });

    let reqs2 = fake2.take();
    assert_eq!(reqs2.len(), 1, "main conflict event should wake: {reqs2:?}");
    let text2 = reqs2[0].body["items"][0]["text"].as_str().unwrap();
    assert!(text2.contains("`f.txt` 冲突"), "{text2}");
    assert_eq!(scene2.agent_status("b")["woken"]["ok"], true);
    assert!(scene2.agent_status("b")["idle"].is_null());
}

#[test]
fn second_tell_immediately_after_wake_does_not_wake_again() {
    let (scene, fake, _) = idle_agy_scene("wake-once", "sess-once");

    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "first",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：第一条",
        ],
    );
    assert_eq!(fake.take().len(), 1);
    assert!(scene.agent_status("a")["idle"].is_null());

    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "second",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：第二条",
        ],
    );
    assert!(fake.take().is_empty());
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["key"], "second");
}

#[test]
fn unconfirmed_idle_does_not_wake_a_host_that_would_cut_in() {
    let scene = Scene::new("wake-unconfirmed", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-unconf", fake.port);
    agy_session_start(&scene, "a", "sess-unconf");
    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "sess-unconf",
            "cwd": scene.dir("a"),
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
            "continuationActive": false
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k", "--todo", "--to-responsible", "--text", "去修"],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.take().is_empty(),
        "agy must not be woken on an unconfirmed idle"
    );
    let st = scene.agent_status("a");
    assert!(st["woken"].is_null(), "{st}");
    assert_eq!(undelivered(&scene, "a").len(), 1, "{st}");
}

#[test]
fn agy_wake_uses_app_data_dir_from_artifact_directory_path() {
    let scene = Scene::new("wake-agy-appdir", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);

    let custom_app = scene.root.join("custom-agy-ide");
    let custom_log = custom_app.join("log");
    fs::create_dir_all(&custom_log).unwrap();
    fs::write(
        custom_log.join("ide-server.log"),
        format!(
            "server.go:1427] Language server listening on random port at {} for HTTP\n\
             cascadeId: sess-ide-1\n",
            fake.port
        ),
    )
    .unwrap();

    agy_hook(
        &scene,
        "SessionStart",
        &json!({
            "hookEventName": "SessionStart",
            "conversationId": "sess-ide-1",
            "cwd": scene.dir("a"),
            "artifactDirectoryPath": custom_app.join("brain/sess-ide-1")
        }),
    );
    assert_eq!(agy_stop(&scene, "a", "sess-ide-1", true, false), json!({}));

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "ide-k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：IDE 叫醒",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let reqs = fake.take();
    assert_eq!(
        reqs.len(),
        1,
        "expected wake via custom app_data_dir: {reqs:?}"
    );
    assert_eq!(reqs[0].body["cascadeId"], "sess-ide-1");
}

#[test]
fn subagent_stop_after_idle_keeps_idle_and_still_wakes() {
    let (scene, fake, _) = idle_agy_scene("wake-agy-substop", "sess-agy-sub");

    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "sub-away",
            "rootConversationId": "sess-agy-sub",
            "cwd": scene.dir("a"),
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "error": "",
            "continuationActive": false
        }),
    );
    assert!(
        scene.agent_status("a")["idle"].is_u64(),
        "subagent stop must not clear main idle: {}",
        scene.agent_status("a")
    );

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "dispatch-done",
            "--todo",
            "--to",
            "sess-agy-sub",
            "--text",
            "aigit-card：派工完成",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "expected wake after subagent stop: {reqs:?}");
    assert_eq!(reqs[0].body["cascadeId"], "sess-agy-sub");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}

#[test]
fn live_subagent_blocks_agy_wake_until_subagent_stops() {
    let (scene, fake, _) = idle_agy_scene("wake-agy-sublive", "sess-agy-live");

    // Subagent starts working: main idle stays set, but agy must not be interrupted.
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "sub-work",
            "rootConversationId": "sess-agy-live",
            "cwd": scene.dir("a")
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_u64());
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k-live",
            "--todo",
            "--to",
            "sess-agy-live",
            "--text",
            "aigit-card：子 agent 干活时别插话",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.take().is_empty(),
        "agy must not be woken while its subagent is working"
    );

    // Subagent pauses with fullyIdle: false (still has background work): still must not wake.
    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "sub-work",
            "rootConversationId": "sess-agy-live",
            "cwd": scene.dir("a"),
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "error": "",
            "continuationActive": false
        }),
    );
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k-bg",
            "--todo",
            "--to",
            "sess-agy-live",
            "--text",
            "aigit-card：子 agent 还在等后台",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.take().is_empty(),
        "agy must not be woken while its subagent is waiting on background work"
    );

    // Subagent finishes cleanly: next todo wakes agy and hands over all pending todos.
    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "sub-work",
            "rootConversationId": "sess-agy-live",
            "cwd": scene.dir("a"),
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "error": "",
            "continuationActive": false
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_u64());
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k-done",
            "--todo",
            "--to",
            "sess-agy-live",
            "--text",
            "aigit-card：子 agent 收尾后叫醒",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "expected wake once subagent ends: {reqs:?}");
    assert_eq!(reqs[0].body["cascadeId"], "sess-agy-live");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}
