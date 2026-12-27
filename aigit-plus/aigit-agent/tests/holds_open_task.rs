//! A background task is open from the host's report that it went to the
//! background until its report that it ended: meanwhile the directory does not
//! follow main, only commits and turn ends land, and the command's check result
//! waits for the end report (agy: the late `PostToolUse` with `Command exited with code N`).
//! Scenarios follow two real agy sessions: kmain (`task-353`, a check landed
//! by Signal 5 while it still ran) and upreq2 (`task-346`, a 4m40s test run
//! that ended with code 1).

use crate::common;

use common::{Scene, WAIT_LIMIT, kernel_holds as held, wait_center_idle, wait_for};
use serde_json::{Value, json};
use std::path::Path;

const CONV: &str = "8143e2b6-843c-4268-90e5-45da33cb2c9e";

fn agy(scene: &Scene, name: &str, payload: &Value) {
    let out = scene.host_hook("agy", name, payload);
    assert!(out.status.success(), "{name}: {out:?}");
}

fn base(dir: &Path, name: &str) -> Value {
    json!({
        "hookEventName": name,
        "conversationId": CONV,
        "rootConversationId": CONV,
        "cwd": dir,
        "workspacePaths": [dir],
    })
}

fn call(dir: &Path, name: &str, step: u64, tool: &str, args: Value) -> Value {
    let mut p = base(dir, name);
    p["stepIdx"] = json!(step);
    p["toolCall"] = json!({"id": format!("call_{step}"), "name": tool, "args": args});
    p
}

/// The model wrote `file` with `write_file` (step `step`).
fn write(scene: &Scene, step: u64, file: &str, text: &str) {
    let path = scene.write("a", file, text);
    let mut p = call(
        &scene.dir("a"),
        "PostToolUse",
        step,
        "write_file",
        json!({"Path": path}),
    );
    p["error"] = json!("");
    p["result"] = json!("Created file");
    agy(scene, "PostToolUse", &p);
}

/// `run_command` starts and outlives `WaitMsBeforeAsync`: agy sends no
/// `PostToolUse`, only the next `PreInvocation`.
fn start_background(scene: &Scene, step: u64, command: &str) {
    let dir = scene.dir("a");
    let args = json!({"CommandLine": command, "WaitMsBeforeAsync": 10000});
    agy(
        scene,
        "PreToolUse",
        &call(&dir, "PreToolUse", step, "run_command", args),
    );
    let mut inv = base(&dir, "PreInvocation");
    inv["invocationNum"] = json!(1);
    inv["initialNumSteps"] = json!(step + 1);
    agy(scene, "PreInvocation", &inv);
}

/// The task ends: agy sends the command's own `PostToolUse` with the result.
fn end_background(scene: &Scene, step: u64, command: &str, code: i32) {
    let args = json!({"CommandLine": command, "WaitMsBeforeAsync": 10000});
    let mut p = call(&scene.dir("a"), "PostToolUse", step, "run_command", args);
    p["error"] = json!("");
    p["result"] = json!(format!(
        "Duration: 4m40s\nCommand exited with code {code}.\n\nCommand output:\nrunning 16 tests\r\n"
    ));
    agy(scene, "PostToolUse", &p);
}

fn read(scene: &Scene, step: u64) {
    let path = scene.dir("a").join("src/lib.rs");
    let mut p = call(
        &scene.dir("a"),
        "PostToolUse",
        step,
        "read_file",
        json!({"AbsolutePath": path}),
    );
    p["error"] = json!("");
    p["result"] = json!("Showing lines 1-1 of 1\n1: x\n");
    agy(scene, "PostToolUse", &p);
}

fn stop(scene: &Scene, fully_idle: bool) {
    let mut p = base(&scene.dir("a"), "Stop");
    p["terminationReason"] = json!("NO_TOOL_CALL");
    p["fullyIdle"] = json!(fully_idle);
    p["error"] = json!("");
    p["continuationActive"] = json!(false);
    agy(scene, "Stop", &p);
}

fn asked_from(scene: &Scene, file: &str, text: &str) -> bool {
    scene.settle();
    scene.on_main(file).as_deref() == Some(text)
}

/// Another directory lands `g.txt`; whether it reached `a`.
fn b_lands_and_a_follows(scene: &Scene, text: &str) -> bool {
    scene.edit("b", "sb", "g.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("g.txt").unwrap(), text);
    wait_center_idle(&scene.data(), &[], WAIT_LIMIT);
    std::fs::read_to_string(scene.dir("a").join("g.txt"))
        .ok()
        .as_deref()
        == Some(text)
}

#[test]
fn open_task_keeps_main_out_and_its_check_lands_when_it_ends_with_code_0() {
    let scene = Scene::new("open-task-code0", &["a", "b"]);
    scene.config("aigit-agent.idleSteps", "3");
    write(&scene, 1, "src/lib.rs", "pub fn x() { 1; }\n");
    start_background(&scene, 3, "cargo test");
    assert!(held(&scene, "a"));

    // kmain: steps that touch nothing would land by Signal 5.
    for step in 5..10 {
        read(&scene, step);
    }
    assert!(
        scene.queue().is_empty(),
        "idle steps do not land while the task is open"
    );
    assert!(held(&scene, "a"));

    // Main moves on meanwhile: the directory does not follow it.
    assert!(!b_lands_and_a_follows(
        &scene,
        "from b while the test runs\n"
    ));
    assert_ne!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");

    // The end report with code 0: the check passed, it lands at that moment.
    end_background(&scene, 3, "cargo test", 0);
    assert!(asked_from(&scene, "src/lib.rs", "pub fn x() { 1; }\n"));
    assert!(!held(&scene, "a"));
    let read_g = || std::fs::read_to_string(scene.dir("a").join("g.txt")).ok();
    wait_for("a follows main once the task ended", || {
        read_g().as_deref() == Some("from b while the test runs\n")
    });
}

#[test]
fn end_report_with_code_1_is_a_failed_check_and_does_not_land() {
    let scene = Scene::new("open-task-code1", &["a"]);
    write(&scene, 1, "src/lib.rs", "pub fn x() { 2; }\n");
    start_background(&scene, 3, "cargo test -p aigit-core");

    end_background(&scene, 3, "cargo test -p aigit-core", 1);
    assert!(!held(&scene, "a"));
    assert!(scene.queue().is_empty(), "a failed check does not land");
    assert!(scene.state("a")["landing"]["checked_version"].is_null());

    // The latest check failed: turn end must not auto-land until a subsequent
    // check passes or the agent commits, whether another task is open or not.
    start_background(&scene, 4, "sleep 300");
    stop(&scene, false);
    assert!(held(&scene, "a"));
    assert!(
        scene.queue().is_empty(),
        "turn end past an open task still honours the failed check"
    );
    stop(&scene, true);
    assert!(
        scene.queue().is_empty(),
        "turn end after failed check must not land"
    );
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p aigit-core"])
    );

    // Re-running the check and passing lands the version as usual.
    start_background(&scene, 5, "cargo test -p aigit-core");
    end_background(&scene, 5, "cargo test -p aigit-core", 0);
    assert!(asked_from(&scene, "src/lib.rs", "pub fn x() { 2; }\n"));
}

#[test]
fn first_of_two_background_tasks_ending_leaves_the_directory_held() {
    let scene = Scene::new("open-task-two", &["a"]);
    write(&scene, 1, "src/lib.rs", "pub fn x() { 3; }\n");
    start_background(&scene, 3, "cargo test");
    start_background(&scene, 5, "sleep 300");

    // The check ends first and passes; the other task is still open.
    end_background(&scene, 3, "cargo test", 0);
    assert!(
        held(&scene, "a"),
        "the second task still holds the directory"
    );
    assert!(scene.queue().is_empty());
    assert!(scene.state("a")["landing"]["checked_version"].is_string());

    // The last open task ends: the version the check passed on lands then.
    end_background(&scene, 5, "sleep 300", 0);
    assert!(!held(&scene, "a"));
    assert!(asked_from(&scene, "src/lib.rs", "pub fn x() { 3; }\n"));
}

#[test]
fn failed_check_after_idle_reads_and_truncated_output_does_not_land() {
    let scene = Scene::new("open-task-code1-idle", &["a"]);
    scene.config("aigit-agent.idleSteps", "3");
    write(&scene, 1, "src/lib.rs", "pub fn x() { 4; }\n");
    let cmd = "cargo test -p aigit-core -p aigit -p aigit-agent";
    start_background(&scene, 346, cmd);
    for step in 348..353 {
        read(&scene, step);
    }
    assert!(scene.queue().is_empty());

    // upreq2 L410: truncated PostToolUse preview carrying `Command exited with code 1.`
    let args = json!({"CommandLine": cmd, "WaitMsBeforeAsync": 10000});
    let mut p = call(&scene.dir("a"), "PostToolUse", 346, "run_command", args);
    p["error"] = json!("");
    p["result"] = json!(
        "The tool's output was truncated due to being too long. You can find the full output in a file at file:///tmp/output.txt.\n\nHere is a preview with the middle of the output truncated:\nDuration: 4m40s\nCommand exited with code 1.\n\nCommand output:\nrunning 16 tests\r\n"
    );
    agy(&scene, "PostToolUse", &p);

    assert!(!held(&scene, "a"));
    assert!(
        scene.queue().is_empty(),
        "failed check must not land via Signal 5 even after idle reads"
    );
    assert!(scene.state("a")["landing"]["checked_version"].is_null());
}

#[test]
fn manage_task_closing_last_open_task_lands_passed_check() {
    let scene = Scene::new("open-task-manage-done", &["a"]);
    write(&scene, 1, "src/lib.rs", "pub fn x() { 5; }\n");
    start_background(&scene, 3, "cargo test");
    start_background(&scene, 5, "sleep 300");

    end_background(&scene, 3, "cargo test", 0);
    assert!(held(&scene, "a"));
    assert!(scene.queue().is_empty());

    // Closing the second task via `manage_task(status -> DONE)` frees the dir
    // and lands the already-verified version at that hook.
    let task_id = format!("{CONV}/task-5");
    let mut p = call(
        &scene.dir("a"),
        "PostToolUse",
        7,
        "manage_task",
        json!({"Action": "status", "TaskId": task_id}),
    );
    p["error"] = json!("");
    p["result"] = json!(format!("Task: {CONV}/task-5\nStatus: DONE\n"));
    agy(&scene, "PostToolUse", &p);

    assert!(!held(&scene, "a"));
    assert!(asked_from(&scene, "src/lib.rs", "pub fn x() { 5; }\n"));
    assert!(scene.state("a")["landing"]["checked_version"].is_null());
}

#[test]
fn manage_task_closing_last_task_clears_stale_checked_version_after_external_publish() {
    let scene = Scene::new("open-task-stale-checked", &["a"]);
    write(&scene, 1, "src/lib.rs", "pub fn x() { 51; }\n");
    start_background(&scene, 3, "cargo test");
    start_background(&scene, 5, "sleep 300");

    // Check passes on v1 while task 5 is still open.
    end_background(&scene, 3, "cargo test", 0);
    assert!(held(&scene, "a"));
    assert!(scene.queue().is_empty());
    assert!(scene.state("a")["landing"]["checked_version"].is_string());

    // An external edit + publish moves the workdir to v2 while task 5 is still open.
    scene.write("a", "src/lib.rs", "pub fn x() { 52; }\n");
    assert_eq!(scene.aigit(&scene.dir("a"), &["publish"])["ok"], true);

    // Closing the last open task must NOT land unchecked v2, and MUST clear stale checked_version.
    let task_id = format!("{CONV}/task-5");
    let mut p = call(
        &scene.dir("a"),
        "PostToolUse",
        7,
        "manage_task",
        json!({"Action": "status", "TaskId": task_id}),
    );
    p["error"] = json!("");
    p["result"] = json!(format!("Task: {CONV}/task-5\nStatus: DONE\n"));
    agy(&scene, "PostToolUse", &p);

    assert!(!held(&scene, "a"));
    assert!(
        scene.queue().is_empty(),
        "stale checked_version from v1 must not land unchecked v2: {:?}",
        scene.queue()
    );
    assert!(
        scene.state("a")["landing"]["checked_version"].is_null(),
        "stale checked_version must be cleared once task closes on newer version: {}",
        scene.state("a")["landing"]
    );
}

/// Regression for upfinish L273–L277 (`aca76bc26`): two `run_command` calls
/// start in parallel in one model batch; the first finishes (`PostToolUse`
/// with exit 0) BEFORE `PreInvocation` arrives while the sibling `run_command`
/// is still running (and not yet promoted from `ForegroundTool` to
/// `Background`). Nothing may land until the sibling also finishes and passes.
#[test]
fn parallel_command_still_running_before_pre_invocation_holds_landing() {
    let scene = Scene::new("open-task-parallel-pre-inv", &["a"]);
    let dir = scene.dir("a");
    write(&scene, 223, "src/lib.rs", "pub fn x() { 6; }\n");

    let cmd_a = "cargo test -p aigit-agent --test flow";
    let cmd_b = "cargo test -p aigit-agent --test mailbox";
    agy(
        &scene,
        "PreToolUse",
        &call(
            &dir,
            "PreToolUse",
            225,
            "run_command",
            json!({"CommandLine": cmd_a, "WaitMsBeforeAsync": 10000}),
        ),
    );
    agy(
        &scene,
        "PreToolUse",
        &call(
            &dir,
            "PreToolUse",
            226,
            "run_command",
            json!({"CommandLine": cmd_b, "WaitMsBeforeAsync": 10000}),
        ),
    );
    assert!(held(&scene, "a"));

    // First command finishes BEFORE `PreInvocation`: sibling 226 is still open.
    end_background(&scene, 225, cmd_a, 0);
    assert!(
        held(&scene, "a"),
        "sibling command 226 still holds the directory"
    );
    assert!(
        scene.queue().is_empty(),
        "must not land while sibling command 226 is still running before PreInvocation: {:?}",
        scene.queue()
    );
    assert!(scene.state("a")["landing"]["checked_version"].is_string());

    // `PreInvocation` promotes 226 to background.
    let mut inv = base(&dir, "PreInvocation");
    inv["invocationNum"] = json!(35);
    inv["initialNumSteps"] = json!(227);
    agy(&scene, "PreInvocation", &inv);
    assert!(
        scene.queue().is_empty(),
        "the passed check must not land while 226 runs in background"
    );
    assert!(held(&scene, "a"));

    // Sibling 226 finishes with exit 0: now the verified version lands.
    end_background(&scene, 226, cmd_b, 0);
    assert!(!held(&scene, "a"));
    assert!(asked_from(&scene, "src/lib.rs", "pub fn x() { 6; }\n"));
}

#[test]
fn parallel_sibling_passing_then_other_failing_blocks_both_and_turn_end() {
    let scene = Scene::new("open-task-parallel-pass-then-fail", &["a"]);
    let dir = scene.dir("a");
    write(&scene, 1, "src/lib.rs", "pub fn x() { 7; }\n");

    let cmd_a = "cargo clippy -p aigit-agent";
    let cmd_b = "cargo test -p aigit-agent";
    for (step, cmd) in [(10, cmd_a), (11, cmd_b)] {
        agy(
            &scene,
            "PreToolUse",
            &call(
                &dir,
                "PreToolUse",
                step,
                "run_command",
                json!({"CommandLine": cmd, "WaitMsBeforeAsync": 10000}),
            ),
        );
    }

    // First command passes while sibling 11 is still open: must hold, not land.
    end_background(&scene, 10, cmd_a, 0);
    assert!(held(&scene, "a"));
    assert!(scene.queue().is_empty());

    // Sibling 11 fails: clears `checked_version`, marks `check_failed`, does not land.
    end_background(&scene, 11, cmd_b, 1);
    assert!(!held(&scene, "a"));
    assert!(scene.queue().is_empty());
    assert!(scene.state("a")["landing"]["checked_version"].is_null());
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p aigit-agent"])
    );

    // TurnEnd afterwards must also not land because the latest check failed.
    stop(&scene, true);
    assert!(
        scene.queue().is_empty(),
        "TurnEnd must not land when the later sibling check failed"
    );
}
