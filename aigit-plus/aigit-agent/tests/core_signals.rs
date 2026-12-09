//! The five landing signals (docs/plus/agent/README.md, "什么时候落地"):
//! each lands the version of its own moment, not the directory as it is
//! later.

mod common;

use common::Scene;
use std::fs;

/// The newest landing request: its version and state.
fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
}

#[test]
fn edit_records_a_version_and_read_does_not() {
    let scene = Scene::new("record", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let first = scene.version("a");
    scene.read("a", "s1");
    assert_eq!(scene.version("a"), first, "a read records nothing");
    // A shell command: the whole directory is recorded.
    scene.write("a", "made-by-shell.txt", "x\n");
    scene.bash("a", "s1", "echo x > made-by-shell.txt");
    let after = scene.version("a");
    assert_ne!(after, first);
    let tree = scene.git(&scene.dir("a"), &["ls-tree", "-r", "--name-only", &after]);
    assert!(tree.contains("made-by-shell.txt"));
    assert!(scene.queue().is_empty(), "no landing moment yet");
}

#[test]
fn turn_end_lands_when_settled() {
    let scene = Scene::new("turn-end", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "landed: nothing to say, got {answer}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn turn_end_with_unknown_or_unsettled_state_does_not_land() {
    let scene = Scene::new("unsettled", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");
    // `background_tasks` missing: the host cannot tell. Not an end.
    assert!(scene.stop("a", "s1", None, false).is_null());
    // Background work still running: not an end either.
    assert!(scene.stop("a", "s1", Some(1), false).is_null());
    assert!(scene.queue().is_empty());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

#[test]
fn commit_with_clean_directory_lands_that_commit() {
    let scene = Scene::new("commit", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 4; }\n");
    scene.git(&a, &["commit", "-qam", "make x four"]);
    scene.bash("a", "s1", "git commit -am 'make x four'");
    let version = scene.version("a");
    let (asked, _) = newest(&scene).expect("asked to land");
    assert_eq!(asked, version);
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 4; }\n");
    let subject = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    );
    assert_eq!(subject, "make x four");
    // Getting there is not news: nothing is said, nothing waits.
    assert!(Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 44; }\n")).is_empty());
    assert_eq!(scene.agent_status("a")["held"], serde_json::json!([]));
}

#[test]
fn commit_leaving_uncommitted_work_does_not_land() {
    let scene = Scene::new("commit-dirty", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 5; }\n");
    scene.git(&a, &["commit", "-qam", "half"]);
    scene.write("a", "g.txt", "half written\n");
    scene.bash("a", "s1", "git commit -am half");
    assert!(scene.queue().is_empty());
}

#[test]
fn passing_check_lands_the_unchanged_version() {
    let scene = Scene::new("check", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 6; }\n");
    let version = scene.version("a");
    // A check that failed is not a signal.
    let mut failed = common::post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        serde_json::json!({"command": "cargo test"}),
    );
    failed["hook_event_name"] = "PostToolUseFailure".into();
    failed["error"] = "exit 101".into();
    scene.hook(&failed);
    assert!(scene.queue().is_empty());
    let said = Scene::said(&scene.bash("a", "s1", "cd . && cargo test --workspace"));
    assert!(said.is_empty(), "recording check says nothing: {said}");
    // Passing check records verification without racing fmt/commit mid-turn (#97/#103).
    assert!(scene.queue().is_empty(), "check waits until turn end");
    // At TurnEnd (even when settled is unknown), Signal 3 lands the verified version.
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(newest(&scene).expect("asked").0, version);
}

#[test]
fn background_or_nonzero_codex_check_does_not_trigger_signal_3() {
    let scene = Scene::new("codex-bg-check", &["a"]);
    let dir = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 61; }\n");

    // Codex exec_command backgrounded while top-level success=true must NOT land.
    let bg_exec = serde_json::json!({
        "session_id": "s1",
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "tool_name": "exec_command",
        "tool_input": { "cmd": "cargo test" },
        "success": true,
        "tool_response": { "process_id": 4242, "output": "running..." }
    });
    let out = scene.host_hook("codex", "PostToolUse", &bg_exec);
    assert!(out.status.success(), "{out:?}");
    assert!(
        scene.queue().is_empty(),
        "background check must not trigger landing: {:?}",
        scene.queue()
    );

    // Codex Bash with top-level is_error=false but exit_code=1 must NOT land.
    let failed_check = serde_json::json!({
        "session_id": "s1",
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "is_error": false,
        "tool_response": { "exit_code": 1, "stdout": "test failed" }
    });
    let out = scene.host_hook("codex", "PostToolUse", &failed_check);
    assert!(out.status.success(), "{out:?}");
    assert!(
        scene.queue().is_empty(),
        "failed check must not trigger landing: {:?}",
        scene.queue()
    );
}

#[test]
fn check_that_changed_files_or_unknown_command_does_not_land() {
    let scene = Scene::new("check-changed", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 7; }\n");
    // The files changed while it ran: the version is not the one checked.
    scene.write("a", "g.txt", "generated\n");
    scene.bash("a", "s1", "cargo test");
    // The status of a pipe is the last command's.
    scene.bash("a", "s1", "cargo test 2>&1 | tail -3");
    scene.bash("a", "s1", "./run-checks");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(scene.queue().is_empty());
    // Configured as a check: it marks verified and lands at turn end.
    scene.config("aigit-agent.check", "./run-checks");
    scene.bash("a", "s1", "./run-checks --fast");
    assert!(scene.queue().is_empty(), "no premature mid-turn landing");
    let version = scene.version("a");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(newest(&scene).expect("asked").0, version);
}

#[test]
fn moving_to_a_new_place_lands_the_version_before() {
    let scene = Scene::new("new-place", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 8; }\n");
    scene.edit("a", "s1", "src/more.rs", "pub fn more() {}\n");
    let before = scene.version("a");
    assert!(scene.queue().is_empty(), "same place: no landing");
    scene.edit("a", "s1", "docs/x.md", "# x\n");
    assert_eq!(newest(&scene).expect("asked").0, before);
    scene.settle();
    assert_eq!(scene.on_main("src/more.rs").unwrap(), "pub fn more() {}\n");
    assert!(
        scene.on_main("docs/x.md").is_none(),
        "the new place stays out"
    );
}

#[test]
fn moving_into_a_directory_below_does_not_land() {
    let scene = Scene::new("below", &["a"]);
    scene.edit("a", "s1", "pkg/a.py", "def a(): pass\n");
    scene.edit("a", "s1", "pkg/sub/b.py", "def b(): pass\n");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
}

#[test]
fn ten_steps_without_touching_the_files_land_the_current_version() {
    let scene = Scene::new("idle", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 9; }\n");
    let version = scene.version("a");
    for _ in 0..9 {
        scene.read("a", "s1");
    }
    assert!(scene.queue().is_empty(), "nine steps are not enough");
    scene.read("a", "s1");
    assert_eq!(newest(&scene).expect("asked").0, version);
    // Waiting without working is not a step: nothing more is asked.
    let state = scene.state("a");
    assert_eq!(state["landing"]["idle_steps"], 0);
    assert!(
        state["landing"]
            .get("batch")
            .and_then(|v| v.as_array())
            .is_none_or(Vec::is_empty)
    );
}

#[test]
fn a_landing_moment_lands_the_version_of_that_moment_not_later_writes() {
    let scene = Scene::new("exact", &["a"]);
    scene.config("aigit-agent.idleSteps", "2");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 10; }\n");
    let version = scene.version("a");
    // Written but not yet recorded when the landing moment comes.
    fs::write(scene.dir("a").join("g.txt"), "half\n").unwrap();
    scene.read("a", "s1");
    scene.read("a", "s1");
    assert_eq!(newest(&scene).expect("asked").0, version);
    scene.settle();
    assert_eq!(scene.on_main("g.txt").unwrap(), "g\n");
}

#[test]
fn code_then_its_test_does_not_land() {
    let scene = Scene::new("code-test", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 11; }\n");
    scene.edit("a", "s1", "tests/x.rs", "#[test]\nfn x() {}\n");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
}

#[test]
fn test_then_code_does_not_land() {
    let scene = Scene::new("test-code", &["a"]);
    scene.edit("a", "s1", "tests/test_x.py", "def test_x(): pass\n");
    scene.edit("a", "s1", "pkg/x.py", "def x(): pass\n");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
}

#[test]
fn code_and_test_then_code_elsewhere_lands_both() {
    let scene = Scene::new("code-test-code", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 12; }\n");
    scene.edit("a", "s1", "tests/x.rs", "#[test]\nfn x() {}\n");
    let before = scene.version("a");
    assert!(scene.queue().is_empty());
    scene.edit("a", "s1", "tools/y.rs", "fn y() {}\n");
    assert_eq!(newest(&scene).expect("asked").0, before);
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 12; }\n");
    assert_eq!(scene.on_main("tests/x.rs").unwrap(), "#[test]\nfn x() {}\n");
    assert!(
        scene.on_main("tools/y.rs").is_none(),
        "the new place stays out"
    );
    assert_eq!(main_subject(&scene), "a：src/lib.rs、tests/x.rs");
}

/// The subject of main's newest commit.
fn main_subject(scene: &Scene) -> String {
    scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    )
}

#[test]
fn landings_not_from_a_commit_say_the_directory_and_its_files() {
    let scene = Scene::new("message", &["a"]);
    // One file.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 13; }\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "a：src/lib.rs");
    // More than three: the first three by path, and how many in all.
    for name in ["src/d.rs", "src/b.rs", "src/c.rs", "src/a.rs"] {
        scene.edit("a", "s1", name, "fn f() {}\n");
    }
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        main_subject(&scene),
        "a：src/a.rs、src/b.rs、src/c.rs 等 4 个文件"
    );
    // Written where no hook saw it: named all the same, as aigit names
    // what the landing changes on main.
    scene.write("a", "g.txt", "unseen\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.on_main("g.txt").unwrap(), "unseen\n");
    assert_eq!(main_subject(&scene), "a：g.txt");
}

/// Wait until `dir` has fully finished catching up to current `refs/aigit/main`
/// (both the expected file content AND `aigit status` showing `base == main`
/// with no in-progress merge), preventing races with background `finalize` (L-04).
fn wait_caught_up(scene: &Scene, dir_name: &str, file: &str, expected: &str) {
    let dir = scene.dir(dir_name);
    let main = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    common::wait_for("main came into workdir", || {
        if fs::read_to_string(dir.join(file)).ok().as_deref() != Some(expected) {
            return false;
        }
        let st = scene.aigit(&dir, &["status", "--no-plugins"]);
        st["base"].as_str() == Some(main.as_str()) && st["merging"].is_null()
    });
}

#[test]
fn commit_right_after_main_catch_up_still_counts_as_commit() {
    let scene = Scene::new("commit-after-catchup", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 21; }\n");

    // b lands g.txt; a automatically catches up in the background, advancing a's HEAD
    // and leaving `caught_up_from` pending for a's next publish.
    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b\n");

    // Agent in a commits its own change right after main caught up.
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit after catchup"]);
    scene.bash("a", "sa", "git commit -m 'commit after catchup'");
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 21; }\n");
    assert_eq!(main_subject(&scene), "commit after catchup");
}

#[test]
fn commit_followed_by_main_catch_up_still_counts_as_commit() {
    let scene = Scene::new("commit-before-catchup", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 22; }\n");

    // Agent in a commits first, and before the hook runs, b lands g.txt and a catches up
    // with a merge commit (`aigit: 并入主干 ...`) on top of a's commit.
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit before catchup"]);
    scene.edit("b", "sb", "g.txt", "from b2\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b2\n");

    scene.bash("a", "sa", "git commit -m 'commit before catchup'");
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 22; }\n");
    assert_eq!(main_subject(&scene), "commit before catchup");
}

#[test]
fn pure_catch_up_with_prior_local_commit_does_not_count_as_commit() {
    let scene = Scene::new("catchup-only", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    // Local commit with dirty sibling file so it did not land at commit time.
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 23; }\n");
    scene.git(&a, &["commit", "-qam", "wip local"]);
    scene.write("a", "tmp.txt", "dirty\n");
    scene.bash("a", "sa", "git commit -am 'wip local'");
    fs::remove_file(a.join("tmp.txt")).unwrap();

    // b lands g.txt; a catches up with a merge commit (`aigit: 并入主干 ...`), no new commit by a.
    scene.edit("b", "sb", "g.txt", "from b3\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b3\n");
    let entries_before = scene.queue().len();
    scene.bash("a", "sa", "ls");
    assert_eq!(
        scene.queue().len(),
        entries_before,
        "catch-up merge alone must not trigger commit landing"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

/// Followups #77: replay the real `agy` hook sequence from wave4 (`kfix` inv=40
/// and `mdfix` inv=9 -> inv=10): parallel multi-file `edit_file` calls emitted
/// inside a single `PreInvocation` across crates and `docs/` must NOT trigger
/// premature Signal 4 (`new_place`) landings before the agent gets its next
/// model step to run `cargo fmt` / tests. A genuinely new place in a *later*
/// `PreInvocation` still triggers Signal 4 as designed.
#[test]
fn agy_parallel_multi_file_edit_in_one_invocation_does_not_land_prematurely() {
    let scene = Scene::new("agy-multifile", &["a"]);
    let dir = scene.dir("a");
    let conv = "conv-mdfix-replay";

    let agy = |event: &str, payload: serde_json::Value| {
        let out = scene.host_hook("agy", event, &payload);
        assert!(out.status.success(), "{event}: {out:?}");
    };
    let pre_inv = |num: u64| {
        agy(
            "PreInvocation",
            serde_json::json!({
                "hookEventName": "PreInvocation",
                "conversationId": conv,
                "rootConversationId": conv,
                "cwd": dir,
                "workspacePaths": [dir],
                "invocationNum": num,
            }),
        );
    };
    let edit_file = |id: &str, rel: &str, body: &str| {
        let path = scene.write("a", rel, body);
        agy(
            "PostToolUse",
            serde_json::json!({
                "hookEventName": "PostToolUse",
                "conversationId": conv,
                "rootConversationId": conv,
                "cwd": dir,
                "workspacePaths": [dir],
                "toolCall": {"id": id, "name": "edit_file", "args": {"Path": path}},
                "result": "ok",
                "error": "",
            }),
        );
    };

    agy(
        "SessionStart",
        serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir,
            "workspacePaths": [dir],
        }),
    );

    // Replay of kfix inv=40 / mdfix inv=9: one PreInvocation followed by
    // parallel edit_file calls spanning multiple crates and docs/.
    pre_inv(9);
    edit_file("c1", "crates/core/src/migrate.rs", "pub fn m() {}\n");
    edit_file("c2", "crates/core/src/store.rs", "pub fn s() {}\n");
    edit_file("c3", "crates/cli/src/runner.rs", "pub fn r() {}\n");
    edit_file("c4", "docs/storage.md", "# storage\n");
    assert!(
        scene.queue().is_empty(),
        "parallel multi-file edits inside one PreInvocation must not trigger Signal 4: {:?}",
        scene.queue()
    );

    // Next PreInvocation (inv=10): agent runs cargo fmt + cargo test (passing check).
    // Signal 3 marks verified without racing an upcoming `git commit` (#97/#103),
    // and lands when the turn ends (even if settled is unknown).
    pre_inv(10);
    let ver_before_check = scene.version("a");
    agy(
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir,
            "workspacePaths": [dir],
            "toolCall": {
                "id": "c5",
                "name": "run_command",
                "args": {"CommandLine": "cargo fmt -p demo && cargo test -p demo"}
            },
            "result": "Command exited with code 0.\nCommand output:\nok\n",
            "error": "",
        }),
    );
    assert!(
        scene.queue().is_empty(),
        "check does not race commit mid-turn"
    );
    agy(
        "Stop",
        serde_json::json!({
            "hookEventName": "Stop",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir,
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
            "continuationActive": false,
        }),
    );
    assert_eq!(
        newest(&scene).expect("passing check lands at turn end").0,
        ver_before_check
    );
    scene.settle();

    // Separate PreInvocations moving to an unrelated place still trigger Signal 4.
    pre_inv(11);
    edit_file("c6", "crates/core/src/a.rs", "pub fn a() {}\n");
    let before_move = scene.version("a");
    pre_inv(12);
    edit_file("c7", "docs/new_topic.md", "# new\n");
    assert_eq!(
        newest(&scene).expect("later invocation new_place lands").0,
        before_move
    );
    scene.settle();
    assert_eq!(
        scene.on_main("crates/core/src/a.rs").unwrap(),
        "pub fn a() {}\n"
    );
    assert!(scene.on_main("docs/new_topic.md").is_none());
}
