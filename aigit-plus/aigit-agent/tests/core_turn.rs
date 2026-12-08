//! The end of a turn waits for its landing (docs/plus/agent/README.md,
//! "回合结束时等结果"); landings in the middle of a turn do not wait, and
//! a failure is a todo hung on the files of that landing.

mod common;

use common::Scene;
use std::time::Instant;

#[test]
fn turn_end_not_landed_keeps_the_turn_going_once() {
    let scene = Scene::new("turn-rejected", &["a"]);
    scene.pre_land("echo 'unit tests: 3 failed'; exit 1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let answer = scene.stop("a", "s1", Some(0), false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.starts_with("aigit："), "{reason}");
    assert!(reason.contains("上一轮的修改没能进主干"), "{reason}");
    assert!(
        reason.contains("转述的资料") && reason.contains("3 failed"),
        "{reason}"
    );
    assert!(!reason.contains("改动") && !reason.contains("版本") && !reason.contains("队列"));
    // The continued turn ends again, still not landing: it is not kept
    // going a second time.
    let again = scene.stop("a", "s1", Some(0), true);
    assert!(again.is_null(), "{again}");
    // Said already: not again at the next start.
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
}

#[test]
fn turn_end_gives_up_waiting_and_says_it_later() {
    let scene = Scene::new("turn-wait", &["a"]);
    scene.config("aigit-agent.turnEndWait", "1");
    // The hook says "wait": the landing does not finish in time.
    let flag = scene.root.join("go");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then echo 'not good'; exit 1; fi\necho '{{\"decision\":\"pending\",\"reason\":\"later\"}}'",
        flag.display()
    ));
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    let started = Instant::now();
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "{answer}");
    assert!(
        started.elapsed().as_secs() < 8,
        "waited about the configured time"
    );
    let entry = scene.queue()[0]["entry"].as_i64().unwrap();
    // The result arrives later: said when the agent changes those files.
    std::fs::write(&flag, "").unwrap();
    scene.aigit(&scene.repo, &["queue", "retry", &entry.to_string()]);
    scene.settle();
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    let said = Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 22; }\n"));
    assert!(
        said.contains("没能进主干") && said.contains("not good"),
        "{said}"
    );
}

#[test]
fn landing_mid_turn_does_not_wait_and_its_failure_hangs_on_its_files() {
    let scene = Scene::new("mid-turn", &["a"]);
    scene.pre_land("echo 'lint: trailing space'; exit 1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");
    let started = Instant::now();
    scene.bash("a", "s1", "cargo check");
    assert!(started.elapsed().as_secs() < 5);
    scene.settle();
    // Not said when the agent only reads, nor when it changes another file.
    assert!(Scene::said(&scene.read_file("a", "s1", "src/lib.rs")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    let held = &scene.agent_status("a")["held"];
    assert_eq!(
        held[0]["paths"],
        serde_json::json!(["src/lib.rs"]),
        "{held}"
    );
    assert_eq!(held[0]["todo"], true, "{held}");
    let said = Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 33; }\n"));
    assert!(said.starts_with("aigit："), "a todo: {said}");
    assert!(said.contains("刚才通过检查的修改没能进主干"), "{said}");
    assert!(said.contains("lint: trailing space"), "{said}");
    // Said once.
    let said = Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 34; }\n"));
    assert!(!said.contains("没能进主干"), "{said}");
}

#[test]
fn session_start_reminds_to_commit_and_hands_over_nothing() {
    let scene = Scene::new("session", &["a"]);
    let said = Scene::said(&scene.session_start("a", "s1"));
    assert!(said.contains("git commit"), "{said}");
    assert!(
        said.contains("提交会自动进主干（`aigit/main`）"),
        "followups #10 reminder missing: {said}"
    );
    // Once per session.
    assert!(Scene::said(&scene.session_start("a", "s1")).is_empty());
    scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "k",
            "--todo",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    // Not at the start of a turn either: at its end.
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let said = Scene::said(&scene.stop("a", "s1", None, false));
    assert_eq!(said, "aigit 转交：aigit-test：主干坏了");
}

#[test]
fn failed_turn_end_publishes_only_without_landing_or_continuing() {
    let scene = Scene::new("turn-failed", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.agent(
        &dir,
        &[
            "tell",
            "--key",
            "t",
            "--todo",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    scene.write("a", "src/lib.rs", "pub fn x() { 42; }\n");

    // 1. Claude StopFailure (quota / API error): publishes, does not land, does not continue.
    let mut stop_failure = common::base(&dir, "s1", "StopFailure");
    stop_failure["error"] = serde_json::json!("rate_limit_exceeded");
    let out = scene.hook_raw(&stop_failure);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"));
    let v1 = scene.version("a");
    assert_eq!(
        scene.git(&scene.repo, &["show", &format!("{v1}:src/lib.rs")]),
        "pub fn x() { 42; }"
    );
    assert!(scene.queue().is_empty());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");

    // 2. Claude Stop with error/rate_limit even when background_tasks is []: does not land.
    scene.write("a", "src/lib.rs", "pub fn x() { 43; }\n");
    let mut claude_err = common::base(&dir, "s1", "Stop");
    claude_err["background_tasks"] = serde_json::json!([]);
    claude_err["stop_reason"] = serde_json::json!("rate_limit");
    let out = scene.hook_raw(&claude_err);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert!(scene.queue().is_empty());

    // 3. agy Stop with non-empty error (quota limit) even with fullyIdle=true:
    //    publishes, does not land, and does not force-continue the errored turn.
    scene.write("a", "src/lib.rs", "pub fn x() { 44; }\n");
    let agy_err = serde_json::json!({
        "hookEventName": "Stop",
        "conversationId": "s1",
        "rootConversationId": "s1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "quota exceeded",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &agy_err);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!({})
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"));
    let v3 = scene.version("a");
    assert_eq!(
        scene.git(&scene.repo, &["show", &format!("{v3}:src/lib.rs")]),
        "pub fn x() { 44; }"
    );
    assert!(scene.queue().is_empty());

    // 4. Codex Interrupt and dsh error stop: publish only, do not land.
    let codex_int = serde_json::json!({
        "hook_event_name": "Interrupt",
        "session_id": "s1",
        "cwd": dir,
        "background_tasks": []
    });
    let out = scene.host_hook("codex", "Interrupt", &codex_int);
    assert!(out.status.success(), "{out:?}");
    let dsh_err = serde_json::json!({
        "hook": "agent/turn-stopping",
        "session_id": "s1",
        "cwd": dir,
        "stop_reason": "max-tokens",
        "active_jobs": 0,
        "active_subagents": 0
    });
    let out = scene.host_hook("dsh", "agent/turn-stopping", &dsh_err);
    assert!(out.status.success(), "{out:?}");
    assert!(scene.queue().is_empty());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

/// Arch #14: even when `settled` is unknown (`None`), a finished turn end still
/// waits for a landing already enqueued earlier in the turn and hands over its
/// rejection as `Continue`.
#[test]
fn unknown_settled_turn_end_still_waits_for_earlier_enqueued_landing() {
    let scene = Scene::new("turn-wait-unknown-settled", &["a"]);
    scene.pre_land("sleep 0.2; echo 'lint failed'; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 77; }\n");
    // Enqueue mid-turn via Signal 3 (does not wait).
    scene.bash("a", "s1", "cargo check");
    // Stop with `background_tasks` omitted (`settled == None`): must still wait
    // for the in-flight request and hand over the rejection.
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("没能进主干") && reason.contains("lint failed"),
        "{reason}"
    );
}
