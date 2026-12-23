//! The end of a turn waits for its landing (docs/plus/agent/landing.md,
//! "回合结束等待"); landings in the middle of a turn do not wait, and
//! a failure is a todo hung on the files of that landing.

use crate::common;

use common::{Scene, base, tell, undelivered, wait_for};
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
    assert!(reason.contains("前面的修改没能进主干"), "{reason}");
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
    scene.settle();
    // The result arrives later: visible in status while v1 is still latest, quiet on
    // non-boundary prompt/read, hung and handed over at the next turn end.
    std::fs::write(&flag, "").unwrap();
    scene.aigit(&scene.repo, &["queue", "retry", &entry.to_string()]);
    scene.settle();
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let st = scene.agent_status("a");
    assert_eq!(st["held"], serde_json::json!([]));
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("not good"),
        "{st}"
    );
    let said = Scene::said(&scene.stop("a", "s1", Some(0), false));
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
    // Clean agent commit lands mid-turn without waiting.
    scene.git(&scene.dir("a"), &["commit", "-qam", "mid-turn commit"]);
    scene.bash("a", "s1", "git commit -am 'mid-turn commit'");
    assert!(started.elapsed().as_secs() < 5);
    scene.settle();
    // Not said or hung on read/prompt (non-boundaries); visible in status["rejected"].
    assert!(Scene::said(&scene.read_file("a", "s1", "src/lib.rs")).is_empty());
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let st = scene.agent_status("a");
    assert_eq!(st["held"], serde_json::json!([]), "{st}");
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("lint: trailing space"),
        "{st}"
    );
    // Hung on src/lib.rs and handed over at turn end while v1 is still latest.
    let said = Scene::said(&scene.stop("a", "s1", Some(0), false));
    assert!(said.starts_with("aigit："), "a todo: {said}");
    assert!(said.contains("前面的修改没能进主干"), "{said}");
    assert!(said.contains("lint: trailing space"), "{said}");
    let words = scene.state("a")["inbox"]["notes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let lf = words
        .iter()
        .find(|w| {
            w["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-failed:"))
        })
        .expect("land-failed kept in state");
    assert_eq!(lf["paths"], serde_json::json!(["src/lib.rs"]));
    // Said once.
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
}

#[test]
fn session_start_reminds_to_commit_and_hands_over_nothing() {
    let scene = Scene::new("session", &["a"]);
    let said = Scene::said(&scene.session_start("a", "s1"));
    assert!(said.contains("git commit"), "{said}");
    assert!(
        said.contains("你的改动会自动落到主干"),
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
            "--to",
            "s1",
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
fn failed_turn_end_lands_without_continuing_or_marking_idle() {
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
            "--to",
            "s2",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    scene.write("a", "src/lib.rs", "pub fn x() { 42; }\n");

    // 1. Claude StopFailure (quota / API error): lands, does not continue, stays busy.
    let mut stop_failure = common::base(&dir, "s1", "StopFailure");
    stop_failure["error"] = serde_json::json!("rate_limit_exceeded");
    let out = scene.hook_raw(&stop_failure);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"));
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 42; }\n");
    assert!(scene.agent_status("a")["idle"].is_null());
    scene.settle();

    // 2. Claude Stop with error/rate_limit: lands, does not continue, stays busy.
    scene.write("a", "src/lib.rs", "pub fn x() { 43; }\n");
    let mut claude_err = common::base(&dir, "s1", "Stop");
    claude_err["background_tasks"] = serde_json::json!([]);
    claude_err["stop_reason"] = serde_json::json!("rate_limit");
    let out = scene.hook_raw(&claude_err);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 43; }\n");
    assert!(scene.agent_status("a")["idle"].is_null());
    scene.settle();

    // 3. agy Stop with non-empty error (quota limit): lands, does not continue, stays busy.
    common::wake::agy_session_start(&scene, "a", "agy-1");
    scene.write("a", "src/lib.rs", "pub fn x() { 44; }\n");
    let agy_err = serde_json::json!({
        "hookEventName": "Stop",
        "conversationId": "agy-1",
        "rootConversationId": "agy-1",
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
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 44; }\n");
    assert!(scene.agent_status("a")["idle"].is_null());
    scene.settle();

    // 4. Codex Interrupt and dsh error stop: land without continuing or marking idle.
    scene.host_reply("codex", &base(&dir, "s1", "SessionStart"));
    scene.write("a", "src/lib.rs", "pub fn x() { 45; }\n");
    let codex_int = serde_json::json!({
        "hook_event_name": "Interrupt",
        "session_id": "s1",
        "cwd": dir,
        "background_tasks": []
    });
    let out = scene.host_hook("codex", "Interrupt", &codex_int);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 45; }\n");
    assert!(scene.agent_status("a")["idle"].is_null());
    scene.settle();

    let dsh_start = serde_json::json!({"hook": "agent/created", "session_id": "s1", "cwd": dir});
    let out = scene.host_hook("dsh", "agent/created", &dsh_start);
    assert!(out.status.success(), "{out:?}");
    scene.write("a", "src/lib.rs", "pub fn x() { 46; }\n");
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
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 46; }\n");
    assert!(scene.agent_status("a")["idle"].is_null());
}

/// Even when `TurnDisposition` is `Unverified`, a finished turn end still
/// waits for a landing already enqueued earlier in the turn and hands over its
/// rejection as `Continue`.
#[test]
fn unverified_turn_end_still_waits_for_earlier_enqueued_landing() {
    let scene = Scene::new("turn-wait-unverified", &["a"]);
    scene.pre_land("sleep 0.2; echo 'lint failed'; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 77; }\n");
    // Enqueue mid-turn via clean agent commit (does not wait).
    scene.git(&scene.dir("a"), &["commit", "-qam", "commit 77"]);
    scene.bash("a", "s1", "git commit -am 'commit 77'");
    // Stop with `background_tasks` omitted (`Unverified`): must still wait
    // for the in-flight request and hand over the rejection.
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("没能进主干") && reason.contains("lint failed"),
        "{reason}"
    );
}

/// Followups #78: when `pre-land` fails due to an environment / hook-launch
/// fault (e.g. `Permission denied` on non-executable `hooks/pre-land`, as hit
/// by `docfix`), `Stop` does NOT block in a loop: it emits a one-time notice,
/// raises a `land_env` alarm in `status`, lets the turn end, and does not
/// re-enqueue the identical `(version, main)` on repeated Stops. Fixing the
/// hook and landing a newer version clears the alarm.
#[cfg(unix)]
#[test]
fn env_fault_pre_land_releases_stop_raises_alarm_and_does_not_re_enqueue() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("turn-env-fault", &["a"]);
    let hooks = scene.data().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook_path = hooks.join("pre-land");
    std::fs::write(&hook_path, "#!/bin/sh\nexit 0\n").unwrap();
    // Make pre-land non-executable (`0644`) -> kernel fails with `Permission denied`.
    let mut perms = std::fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o644);
    std::fs::set_permissions(&hook_path, perms).unwrap();

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 88; }\n");

    let mut stop_payload = common::base(&scene.dir("a"), "s1", "Stop");
    stop_payload["stop_hook_active"] = serde_json::json!(false);
    stop_payload["background_tasks"] = serde_json::json!([]);
    let out1 = scene.hook_raw(&stop_payload);
    assert!(out1.status.success(), "{out1:?}");
    assert!(
        String::from_utf8_lossy(&out1.stdout).trim().is_empty(),
        "env fault must let Stop finish instead of blocking: {}",
        String::from_utf8_lossy(&out1.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out1.stderr).contains("环境故障"),
        "expected one-time stderr notice: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(scene.queue().len(), 1, "only one landing entry enqueued");

    let st = scene.agent_status("a");
    let alarms = st["alarms"].as_array().unwrap();
    assert!(
        alarms.iter().any(|a| a["kind"] == "land_env"),
        "status must show land_env alarm for human: {st}"
    );
    assert!(
        st["held"].as_array().unwrap().is_empty(),
        "env fault must not leave a blocking land-failed todo: {st}"
    );

    // Repeating Stop with the exact same `(version, main)` must NOT re-enqueue.
    let out2 = scene.hook_raw(&stop_payload);
    assert!(out2.status.success(), "{out2:?}");
    assert!(String::from_utf8_lossy(&out2.stdout).trim().is_empty());
    assert_eq!(
        scene.queue().len(),
        1,
        "same (version, main) must not be re-enqueued: {:?}",
        scene.queue()
    );

    // Fix hook permissions and make a new edit: lands cleanly and clears `land_env`.
    let mut perms = std::fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&hook_path, perms).unwrap();
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 89; }\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 89; }\n");
    let st_after = scene.agent_status("a");
    assert!(
        st_after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["kind"] != "land_env"),
        "land_env alarm must clear after successful landing: {st_after}"
    );
}

/// Followups #78 dedup: an actionable pre-land denial (`cargo fmt 没过`) blocks
/// `Stop` once, and if the agent stops again unchanged (same `version` and
/// `main`, even when the host sends `continuationActive: false`), `aigit-agent`
/// does NOT re-enqueue the exact same version in a loop.
#[test]
fn actionable_rejection_blocks_once_and_does_not_re_enqueue_unchanged_version() {
    let scene = Scene::new("turn-reject-dedup", &["a"]);
    scene.pre_land("echo 'cargo fmt 没过' >&2; exit 1");
    let dir = scene.dir("a");

    let path = scene.write("a", "src/lib.rs", "pub fn x() { 91; }\n");
    assert!(scene.host_hook("agy","PostToolUse",&serde_json::json!({"cwd":dir,"conversationId":"conv-d","hookEventName":"PostToolUse","toolCall":{"id":"t1","name":"edit_file","args":{"Path":path}}})).status.success());
    let stop_payload = serde_json::json!({
        "hookEventName": "Stop",
        "conversationId": "conv-d",
        "rootConversationId": "conv-d",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    // First Stop: enqueues, pre-land denies -> blocks with `continue`.
    let out1 = scene.host_hook("agy", "Stop", &stop_payload);
    assert!(out1.status.success(), "{out1:?}");
    let v1: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(v1["decision"], "continue", "{v1}");
    assert!(
        v1["reason"]
            .as_str()
            .unwrap_or("")
            .contains("cargo fmt 没过"),
        "{v1}"
    );
    assert_eq!(scene.queue().len(), 1);

    // Second Stop with identical version & main (and continuationActive still false):
    // must NOT re-enqueue and must let turn end instead of looping.
    let out2 = scene.host_hook("agy", "Stop", &stop_payload);
    assert!(out2.status.success(), "{out2:?}");
    let v2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(v2, serde_json::json!({}), "{v2}");
    assert_eq!(
        scene.queue().len(),
        1,
        "unchanged (version, main) must not be re-enqueued"
    );
}

#[test]
fn failed_write_tool_does_not_pollute_state() {
    let scene = Scene::new("failed-write-clean", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 10; }\n");

    let mut failed = base(&scene.dir("a"), "s1", "PostToolUseFailure");
    failed["tool_name"] = serde_json::json!("Edit");
    failed["tool_input"] = serde_json::json!({"file_path": scene.dir("a").join("docs/missing.md")});
    failed["error"] = serde_json::json!("old_string not found");
    scene.hook(&failed);

    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
    let raw = scene.state("a").to_string();
    assert!(!raw.contains("docs/missing.md"), "{raw}");
}

#[test]
fn stale_stop_after_pause_does_not_overwrite_new_session() {
    let scene = Scene::new("stale-stop-pause", &["a"]);
    let started_flag = scene.root.join("hook-started");
    let release_flag = scene.root.join("hook-release");
    scene.pre_land(&format!(
        "touch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexit 0",
        started_flag.display(),
        release_flag.display()
    ));
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 11; }\n");

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let stop_thread = s.spawn(move || scene_ref.stop("a", "s1", Some(0), false));
        wait_for("pre-land hook started", || started_flag.exists());

        scene_ref.session_start("a", "s2");
        tell(
            scene_ref,
            "a",
            &[
                "--key", "s2-todo", "--todo", "--to", "s2", "--text", "for s2",
            ],
        );
        let mut pre_bg = base(&scene_ref.dir("a"), "s2", "PreToolUse");
        pre_bg["tool_name"] = serde_json::json!("Bash");
        pre_bg["tool_input"] =
            serde_json::json!({"command": "sleep 60", "run_in_background": true});
        scene_ref.hook(&pre_bg);

        std::fs::write(&release_flag, "").unwrap();
        let ans = stop_thread.join().unwrap();
        assert!(ans.is_null(), "{ans}");
    });

    let st = scene.agent_status("a");
    assert_eq!(st["session"], "s2", "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert!(
        undelivered(&scene, "a")
            .iter()
            .any(|h| h["key"] == "s2-todo")
    );
    scene.session_end("a", "s2");
}
