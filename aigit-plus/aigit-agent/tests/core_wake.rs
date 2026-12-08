//! Waking an idle session from outside (docs/plus/agent/wake.md).

mod common;

use common::Scene;
use common::wake::{
    FakeAgy, WAKE_ENDPOINT, agy_edit, agy_hook, agy_session_start, agy_stop, tell_cmd,
    wake_token_raw, write_agy_log,
};
use serde_json::{Value, json};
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
        &["--key", "k1", "--todo", "--text", "aigit-test：忙时来了"],
    );
    assert!(fake.take().is_empty());
    assert!(scene.agent_status("a")["idle"].is_null());

    // 2. Stop with fullyIdle: false (waiting on background work): must NOT
    //    hijack the turn with `continue` (arch #14) and must NOT mark idle.
    assert_eq!(agy_stop(&scene, "a", "sess-busy", false, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(&scene, "a", &["--key", "k1", "--clear"]);
    assert_eq!(agy_stop(&scene, "a", "sess-busy", false, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(
        &scene,
        "a",
        &["--key", "k2", "--todo", "--text", "aigit-test：还在等后台"],
    );
    assert!(fake.take().is_empty());

    // 3. Stop that returned Continue (still busy because we kept it going).
    let stop_cont = agy_stop(&scene, "a", "sess-busy", true, false);
    assert_eq!(stop_cont["decision"], "continue", "{stop_cont}");
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(
        &scene,
        "a",
        &["--key", "k3", "--todo", "--text", "aigit-test：续行中"],
    );
    assert!(fake.take().is_empty());
    assert_eq!(scene.agent_status("a")["held"].as_array().unwrap().len(), 1);

    // 4. A subagent hook after idle clears idle too.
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
            "--text",
            "aigit-bigfile：文件偏大",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "idle stays set: {st}");
    assert!(st["woken"].is_null(), "woken stays unset: {st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1);
}

#[test]
fn wrong_token_or_missing_port_or_no_token_records_failure_and_keeps_word() {
    // 1. No wake-token file yet: fail without creating the token file.
    let scene = Scene::new("wake-no-token", &["a"]);
    let fake = FakeAgy::start("unused");
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-notok", fake.port);
    agy_session_start(&scene, "a", "sess-notok");
    agy_stop(&scene, "a", "sess-notok", true, false);

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k", "--todo", "--text", "aigit-test：请修"],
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
    assert_eq!(st["held"].as_array().unwrap().len(), 1);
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
        &["--key", "k", "--todo", "--text", "aigit-test：401 测"],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(fake.take().len(), 1);
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["woken"]["why"].as_str().unwrap().contains("401"), "{st}");
    assert!(st["idle"].is_u64());
    assert_eq!(st["held"].as_array().unwrap().len(), 1);

    // 3. Port not found in logs.
    let scene = Scene::new("wake-noport", &["a"]);
    let _ = wake_token_raw(&scene, &scene.repo, &[]);
    agy_session_start(&scene, "a", "sess-noport");
    agy_stop(&scene, "a", "sess-noport", true, false);
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k", "--todo", "--text", "aigit-test：缺端口"],
    );
    assert_eq!(code, 0, "{told}");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(!st["woken"]["why"].as_str().unwrap().is_empty(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1);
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

    // Tell for stale v1: unconfirmed -> does not wake.
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "x",
            "--todo",
            "--version",
            &v1,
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

    // Confirm for v2: wakes immediately.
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
        &["--key", "k", "--todo", "--text", "aigit-test：关掉了"],
    );
    assert_eq!(code, 0);
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64());
    assert!(st["woken"].is_null());
    assert_eq!(st["held"].as_array().unwrap().len(), 1);
}

#[test]
fn event_refresh_wakes_idle_session_on_rejected_landing_and_main_conflict() {
    // Part 1: landing rejected after turn end -> on-event refreshes and wakes.
    let scene = Scene::new("wake-event-reject", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.turnEndWait", "0");
    scene.pre_land("sleep 0.3\necho 'lint 没过' >&2\nexit 1");
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-rej", fake.port);

    agy_session_start(&scene, "a", "sess-rej");
    agy_edit(&scene, "a", "sess-rej", "f.txt", "one\nnew-a\nthree\n");
    assert_eq!(agy_stop(&scene, "a", "sess-rej", true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());

    scene.settle();
    scene.aigit(&scene.repo, &["plugin", "run"]);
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

    // Part 2: main conflict discovered via on-event while idle.
    let scene2 = Scene::new("wake-event-conflict", &["a", "b"]);
    scene2.agent(&scene2.repo, &["install", "--json"]);
    let (_, token2) = wake_token_raw(&scene2, &scene2.repo, &[]);
    let fake2 = FakeAgy::start(&token2);
    write_agy_log(&scene2, "cli-20261207_120000.log", "sess-b2", fake2.port);
    agy_session_start(&scene2, "b", "sess-b2");
    assert_eq!(agy_stop(&scene2, "b", "sess-b2", true, false), json!({}));
    // Record a version in b outside a hook so b remains idle with an unlanded change.
    scene2.write("b", "f.txt", "one\ntwo-b\nthree\n");
    scene2.aigit(&scene2.dir("b"), &["publish"]);
    assert!(scene2.agent_status("b")["idle"].is_u64());
    // `a` lands a conflicting edit on f.txt -> main_advanced + conflict_found -> on-event wakes b.
    scene2.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene2.stop("a", "sa", Some(0), false).is_null());
    scene2.aigit(&scene2.repo, &["plugin", "run"]);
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
        &["--key", "first", "--todo", "--text", "aigit-test：第一条"],
    );
    assert_eq!(fake.take().len(), 1);
    assert!(scene.agent_status("a")["idle"].is_null());

    // Now the agent is working again: a second todo must wait, not interrupt.
    tell_cmd(
        &scene,
        "a",
        &["--key", "second", "--todo", "--text", "aigit-test：第二条"],
    );
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["key"], "second");
}

#[test]
fn wake_token_is_stable_has_json_and_600_mode_on_unix() {
    let scene = Scene::new("wake-token-cmd", &["a"]);
    let (c1, t1) = wake_token_raw(&scene, &scene.repo, &[]);
    let (c2, t2) = wake_token_raw(&scene, &scene.dir("a"), &[]);
    assert_eq!(c1, 0);
    assert_eq!(c2, 0);
    assert_eq!(t1, t2, "shared across repo and worktrees");
    assert_eq!(t1.len(), 64, "32 bytes hex: {t1}");
    assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));

    let (cj, raw_json) = wake_token_raw(&scene, &scene.repo, &["--json"]);
    assert_eq!(cj, 0);
    let parsed: Value = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(parsed, json!({"ok": true, "token": t1}));

    // Outside an aigit repo: fails like other commands.
    let (cerr, err_json) = wake_token_raw(&scene, &scene.home, &["--json"]);
    assert_eq!(cerr, 1);
    let err: Value = serde_json::from_str(&err_json).unwrap();
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"], "not_aigit");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(scene.data().join("agent/wake-token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file must be 0600, got {mode:o}");
    }
}

#[test]
fn unknown_host_idle_todo_does_not_wake_or_record_woken() {
    let scene = Scene::new("wake-unknown-host", &["a"]);
    let _ = wake_token_raw(&scene, &scene.repo, &[]);
    scene.session_start("a", "sc");
    assert!(scene.stop("a", "sc", Some(0), false).is_null());
    assert!(scene.agent_status("a")["idle"].is_u64());

    let path = scene.state_file("a");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["session"]["host"] = json!("unknown");
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k", "--todo", "--text", "aigit-test：未知宿主不叫"],
    );
    assert_eq!(code, 0, "{told}");
    let st = scene.agent_status("a");
    assert!(
        st["woken"].is_null(),
        "unknown host must not record woken: {st}"
    );
    assert!(st["idle"].is_u64());
    assert_eq!(st["held"].as_array().unwrap().len(), 1);
}

#[test]
fn unsure_idle_does_not_ring_a_host_that_would_cut_in() {
    let scene = Scene::new("wake-unsure", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-unsure", fake.port);
    agy_session_start(&scene, "a", "sess-unsure");
    // No fullyIdle: agy cannot say the turn is settled.
    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "sess-unsure",
            "cwd": scene.dir("a"),
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
            "continuationActive": false
        }),
    );
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_cmd(&scene, "a", &["--key", "k", "--todo", "--text", "去修"]);
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.take().is_empty(),
        "agy must not be rung on an unsure idle"
    );
    let st = scene.agent_status("a");
    assert!(st["woken"].is_null(), "{st}");
    assert_eq!(st["held"].as_array().map(Vec::len), Some(1), "{st}");
}

/// Arch #27-1: agy derives `<app_data_dir>` from `artifactDirectoryPath` into
/// `wake_to`, so non-default app data dirs (IDE / custom CLI) find their logs.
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
        &["--key", "ide-k", "--todo", "--text", "aigit-test：IDE 叫醒"],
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
