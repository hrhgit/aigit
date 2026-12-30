//! Per-check-kind failure tracking and compound `&&` command chains:
//! - Passing a different check kind (`cargo clippy`) does not clear `cargo test` failure;
//! - Multiple failed kinds (`cargo test`, `pytest`) must each pass before auto-landing;
//! - Foreground `cargo test && cargo clippy` (in either order) clears both failed kinds;
//! - Ambiguous compound failure does not blame an unproved kind or land, while repeated
//!   single-kind chains (`cargo test -p a && cargo test -p b`) prove that kind failed;
//! - Pipes, conditionals, quotes, comments, background commands, and unknown outcomes
//!   never clear failed checks or trigger check-pass landing;
//! - Custom `aigit-agent.check` prefixes participate by their own prefix.

use crate::common;

use common::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

const EXPECTED_NOTICE: &str = "最近一次检查失败，这一版先不自动落，提交或检查通过后落";

fn fail_bash(scene: &Scene, dir: &str, session: &str, command: &str) -> Value {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = format!("fail-kind-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    scene.pre_bash(dir, session, &id, command);
    let mut payload = base(&scene.dir(dir), session, "PostToolUseFailure");
    payload["tool_name"] = json!("Bash");
    payload["tool_use_id"] = json!(id);
    payload["tool_input"] = json!({"command": command});
    payload["error"] = json!("exit status 1");
    scene.hook(&payload)
}

#[test]
fn other_check_kind_passing_does_not_land_until_failed_kind_passes() {
    let scene = Scene::new("check-kind-clippy-vs-test", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn broken_test() {}\n");

    fail_bash(&scene, "a", "s1", "cargo test -p aigit-agent");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p aigit-agent"])
    );

    // Passing `cargo clippy` must NOT clear `cargo test` failure or land on Signal 3.
    let clippy_reply = scene.checked_bash("a", "s1", "cargo clippy --all-targets");
    assert!(Scene::said(&clippy_reply).is_empty(), "{clippy_reply}");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p aigit-agent"])
    );
    assert!(
        scene.queue().is_empty(),
        "passing cargo clippy must not land while cargo test failed: {:?}",
        scene.queue()
    );

    // Reads and TurnEnd still do not land.
    for _ in 0..3 {
        scene.read("a", "s1");
    }
    assert!(scene.queue().is_empty());
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(
        scene.queue().is_empty(),
        "TurnEnd must not land after unrelated check passed"
    );

    // A different package must not clear the original failure.
    scene.checked_bash("a", "s1", "cargo test -p aigit-test");
    assert!(scene.queue().is_empty());

    // Next edit gets the once-only notice; the passing workspace run covers the package.
    let edit_reply = scene.edit("a", "s1", "src/lib.rs", "pub fn fixed_test() {}\n");
    assert!(
        Scene::said(&edit_reply).contains(EXPECTED_NOTICE),
        "expected once-only notice, got: {edit_reply}"
    );
    let pass_reply = scene.checked_bash("a", "s1", "cargo test --workspace");
    assert!(Scene::said(&pass_reply).is_empty(), "{pass_reply}");
    assert!(
        !scene.queue().is_empty(),
        "passing the failed check kind must land"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn fixed_test() {}\n")
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
}

#[test]
fn multiple_failed_check_kinds_stay_blocked_until_every_kind_passes() {
    let scene = Scene::new("check-kind-multi", &["a"]);
    scene.config("aigit-agent.check", "./run-checks");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn multi_v1() {}\n");

    fail_bash(&scene, "a", "s1", "cargo test");
    fail_bash(&scene, "a", "s1", "pytest -q");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test", "pytest"])
    );

    // Passing only `cargo test` leaves `pytest` in the failed set -> still does not land.
    scene.checked_bash("a", "s1", "cargo test");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["pytest"])
    );
    assert!(
        scene.queue().is_empty(),
        "passing only cargo test must not land while pytest is still failed"
    );
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());

    // Passing `pytest` clears the last failed kind and lands.
    scene.checked_bash("a", "s1", "pytest");
    assert!(!scene.queue().is_empty());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn multi_v1() {}\n")
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());

    // Custom `aigit-agent.check` prefix tracks independently from built-in checks.
    scene.edit("a", "s1", "g.txt", "custom check\n");
    fail_bash(&scene, "a", "s1", "./run-checks --unit");
    assert!(
        scene.state("a")["landing"]["check_failed"][0]
            .as_str()
            .unwrap()
            .starts_with("./run-checks ")
    );
    scene.checked_bash("a", "s1", "cargo clippy");
    assert_eq!(
        scene.queue().len(),
        1,
        "cargo clippy must not clear custom check"
    );
    scene.checked_bash("a", "s1", "./run-checks --other");
    assert_eq!(scene.queue().len(), 1);
    scene.checked_bash("a", "s1", "./run-checks --unit");
    assert_eq!(scene.queue().len(), 2, "passing custom check must land");
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("custom check\n"));
}

fn unknown_ok_bash(scene: &Scene, dir: &str, session: &str, command: &str) -> Value {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = format!("unk-ok-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    scene.pre_bash(dir, session, &id, command);
    let mut payload = post_tool(
        &scene.dir(dir),
        session,
        "Bash",
        json!({"command": command}),
    );
    payload["tool_use_id"] = json!(id);
    payload["tool_response"] = json!({});
    scene.hook(&payload)
}

fn bg_bash(scene: &Scene, dir: &str, session: &str, command: &str) -> Value {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = format!("bg-chk-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    let mut pre = base(&scene.dir(dir), session, "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!(id);
    pre["tool_input"] = json!({"command": command, "run_in_background": true});
    scene.hook(&pre);
    let mut post = post_tool(
        &scene.dir(dir),
        session,
        "Bash",
        json!({"command": command, "run_in_background": true}),
    );
    post["tool_use_id"] = json!(id);
    post["tool_response"] = json!({"backgroundTaskId": format!("task-{id}")});
    scene.hook(&post)
}

#[test]
fn foreground_and_chain_clears_both_failed_kinds_in_either_order() {
    let scene = Scene::new("check-kind-and-order", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn order_a() {}\n");

    fail_bash(&scene, "a", "s1", "cargo test");
    fail_bash(&scene, "a", "s1", "cargo clippy");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo clippy", "cargo test"])
    );

    // `cargo test && cargo clippy` passing clears BOTH failed kinds and lands.
    scene.checked_bash("a", "s1", "cargo test && cargo clippy");
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert_eq!(scene.queue().len(), 1);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn order_a() {}\n")
    );

    // Swapped order `cargo clippy && cargo test` gives the exact same result.
    scene.edit("a", "s1", "src/lib.rs", "pub fn order_b() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    fail_bash(&scene, "a", "s1", "cargo clippy");
    scene.checked_bash("a", "s1", "cargo clippy && cargo test");
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert_eq!(scene.queue().len(), 2);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn order_b() {}\n")
    );

    // Partial clearance: a third failed kind (`pytest`) still blocks until it passes.
    scene.edit("a", "s1", "src/lib.rs", "pub fn order_c() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    fail_bash(&scene, "a", "s1", "cargo clippy");
    fail_bash(&scene, "a", "s1", "pytest");
    scene.checked_bash("a", "s1", "cargo test && cargo clippy");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["pytest"])
    );
    assert_eq!(scene.queue().len(), 2);
    scene.checked_bash("a", "s1", "pytest");
    assert_eq!(scene.queue().len(), 3);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn order_c() {}\n")
    );
}

#[test]
fn compound_failure_stays_diagnostic_while_repeated_single_kind_blocks() {
    let scene = Scene::new("check-kind-compound-fail", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn comp_v1() {}\n");

    // Ambiguous compound failures do NOT record unproved kinds and do NOT land on this call.
    for cmd in [
        "cargo test && cargo clippy",
        "cargo clippy && cargo test",
        "cargo fmt && cargo test",
        "cd . && cargo test",
    ] {
        fail_bash(&scene, "a", "s1", cmd);
        assert!(
            scene.state("a")["landing"]["check_failed"].is_null(),
            "ambiguous compound failure must not record unproved kind: {cmd}"
        );
        assert!(scene.queue().is_empty(), "compound failure must not land");
    }
    // Because no specific failure was proved, TurnEnd still lands.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn comp_v1() {}\n")
    );

    // Repeated same-kind chain failing DOES prove that kind failed.
    scene.edit("a", "s1", "src/lib.rs", "pub fn comp_v2() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test -p a && cargo test -p b");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p a", "cargo test -p b"])
    );
    // Subsequent compound failure keeps proved `cargo test` and does not add `cargo clippy`.
    fail_bash(&scene, "a", "s1", "cargo test && cargo clippy");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p a", "cargo test -p b"])
    );
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.queue().len(), 1);

    // Repeated same-kind chain passing clears `cargo test` and lands.
    scene.checked_bash("a", "s1", "cargo test -p a && cargo test -p b");
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert_eq!(scene.queue().len(), 2);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn comp_v2() {}\n")
    );
}

#[test]
fn non_proved_syntax_never_clears_checks_while_env_and_cd_chains_do() {
    let scene = Scene::new("check-kind-guards", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn guarded() {}\n");

    fail_bash(&scene, "a", "s1", "cargo test");
    fail_bash(&scene, "a", "s1", "cargo clippy");
    let both = json!(["cargo clippy", "cargo test"]);

    // Pipes, conditionals, quotes, comments, background `&`, and unknown commands never clear.
    for cmd in [
        "cargo test | tail -20 && cargo clippy",
        "cargo test && cargo clippy | tail -20",
        "cargo test || true",
        "cargo test && cargo clippy || true",
        "true || (echo a; cargo test )",
        "! cargo test",
        "echo $(echo a; cargo test )",
        "echo \"cargo test && cargo clippy\"",
        "echo 'cargo test && cargo clippy'",
        "sh -c \"cargo test && cargo clippy\"",
        "echo ok # && cargo test",
        "cargo test && cargo clippy &",
        "cargo test & cargo clippy",
        "exit 0; cargo test",
        "./unknown-check",
    ] {
        scene.checked_bash("a", "s1", cmd);
        assert_eq!(
            scene.state("a")["landing"]["check_failed"],
            both,
            "unproved command must not clear checks: {cmd}"
        );
        assert!(scene.queue().is_empty(), "must not land for: {cmd}");
    }

    // Unknown tool exit status (`ok == None`) and host-reported background never clear.
    unknown_ok_bash(&scene, "a", "s1", "cargo test && cargo clippy");
    assert_eq!(scene.state("a")["landing"]["check_failed"], both);
    bg_bash(&scene, "a", "s1", "cargo test && cargo clippy");
    assert_eq!(scene.state("a")["landing"]["check_failed"], both);
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());

    // An environment override cannot prove the original check passed.
    scene.checked_bash("a", "s1", "FOO=\"a && cargo clippy\" cargo test");
    assert_eq!(scene.state("a")["landing"]["check_failed"], both);
    assert!(scene.queue().is_empty());

    // Re-fail `cargo test`; `;` only proves the last statement (`cargo clippy`).
    fail_bash(&scene, "a", "s1", "cargo test");
    scene.checked_bash("a", "s1", "cargo test; cargo clippy");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    assert!(scene.queue().is_empty());

    // Re-fail `cargo clippy`; `cd` + quoted env only clears the matching clippy check.
    fail_bash(&scene, "a", "s1", "cargo clippy");
    scene.checked_bash(
        "a",
        "s1",
        "cd . && RUSTFLAGS=\"-D warnings\" env -u AIGIT_AGENT cargo test && cargo clippy",
    );
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    scene.checked_bash("a", "s1", "aigit test exec -- cargo test");
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert_eq!(scene.queue().len(), 1);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn guarded() {}\n")
    );
}

/// The words say everything, the receipt of `aigit test exec` says one package.
#[test]
fn a_narrowed_run_answers_only_for_what_it_ran() {
    let scene = Scene::new("narrowed-coverage", &["a"]);
    scene.session_start("a", "s");
    scene.edit("a", "s", "f.txt", "work");
    let dir = scene.dir("a");
    let gitdir = scene.git(&dir, &["rev-parse", "--absolute-git-dir"]);
    let receipt = std::path::Path::new(gitdir.trim()).join("aigit-test-exec.json");
    let command = "aigit test exec -- cargo test --workspace";
    let run = |id: &str, passed: bool, ran: Option<&[&str]>| {
        scene.pre_bash("a", "s", id, command);
        if let Some(ran) = ran {
            let ran = (!ran.is_empty()).then_some(ran);
            let asked = ["cargo", "test", "--workspace"];
            let record = json!({"run_id": id, "asked": asked, "ran": ran});
            std::fs::write(&receipt, record.to_string()).unwrap();
        }
        let mut payload = post_tool(&dir, "s", "Bash", json!({"command": command}));
        payload["tool_use_id"] = json!(id);
        if passed {
            payload["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
        } else {
            payload["hook_event_name"] = json!("PostToolUseFailure");
            payload["error"] = json!("exit status 101");
        }
        scene.hook(&payload);
        scene.state("a")["landing"]["check_failed"].clone()
    };
    let one = json!(["cargo test -p one"]);
    assert_eq!(run("1", false, Some(&["cargo", "test", "-p", "one"])), one);
    assert_eq!(run("2", true, Some(&["cargo", "test", "-p", "two"])), one);
    // Nothing ran at all.
    assert_eq!(run("3", true, Some(&[])), one);
    assert!(scene.queue().is_empty());
    let both = ["cargo", "test", "-p", "one", "-p", "two"];
    assert!(run("4", true, Some(&both)).is_null());
    assert_eq!(scene.queue().len(), 1);
    scene.settle();

    // The receipt of an earlier run says nothing about one that was not cut.
    scene.edit("a", "s", "f.txt", "more");
    assert_eq!(run("5", false, Some(&["cargo", "test", "-p", "one"])), one);
    assert!(run("6", true, None).is_null());
}

#[test]
fn local_result_must_be_fresh_and_cover_the_failed_block() {
    let scene = Scene::new("local-coverage", &["a"]);
    scene.session_start("a", "s");
    scene.edit("a", "s", "f.txt", "work");
    let dir = scene.dir("a");
    let gitdir = scene.git(&dir, &["rev-parse", "--absolute-git-dir"]);
    let result = std::path::Path::new(gitdir.trim()).join("aigit-test-local.json");
    let commit = scene.aigit(&dir, &["status", "--no-plugins"])["base"].clone();
    let run = |id: &str, results: &[(&str, bool)]| {
        let passed = results.iter().all(|(_, ok)| *ok);
        let cmd = "aigit test local";
        scene.pre_bash("a", "s", id, cmd);
        let units:Vec<_> = results.iter().map(|(block,ok)| json!({"cmd":format!("cargo test -p {block}"),"block":block,"passed":ok})).collect();
        let record = json!({"run_id":id,"workdir":dir,"base":commit,"passed":passed,
            "plan":false,"executed":true,"units":units});
        std::fs::write(&result, record.to_string()).unwrap();
        let mut payload = post_tool(&dir, "s", "Bash", json!({"command":cmd}));
        payload["tool_use_id"] = json!(id);
        if passed {
            payload["tool_response"] = json!({"stdout":"","stderr":"","interrupted":false});
        } else {
            payload["hook_event_name"] = json!("PostToolUseFailure");
            payload["error"] = json!("exit status 1");
        }
        scene.hook(&payload);
    };
    scene.checked_bash("a", "s", "aigit test local --plan");
    assert!(scene.queue().is_empty());
    run("fail", &[("api", false)]);
    let failures = scene.state("a")["landing"]["check_failed"].clone();
    assert_eq!(failures.as_array().unwrap().len(), 1);
    run("other", &[("ui", true)]);
    scene.checked_bash("a", "s", "aigit test local");
    assert_eq!(scene.state("a")["landing"]["check_failed"], failures);
    assert!(scene.queue().is_empty());
    run("mixed", &[("api", true), ("ui", false)]);
    let mixed = scene.state("a")["landing"]["check_failed"].clone();
    assert_ne!(mixed, failures);
    assert_eq!(mixed.as_array().unwrap().len(), 1);
    run("pass", &[("ui", true)]);
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert_eq!(scene.queue().len(), 1);
}

#[test]
fn exec_failure_only_clears_with_matching_targets() {
    let scene = Scene::new("exec-scope", &["a"]);
    scene.session_start("a", "s");
    scene.edit("a", "s", "f.txt", "work");
    fail_bash(
        &scene,
        "a",
        "s",
        "aigit test exec -- cargo test -p api filtered",
    );
    for command in [
        "cargo test -p ui",
        "cargo test -p api other",
        "cargo test -p api --no-run",
        "cargo test --workspace --features new",
    ] {
        scene.checked_bash("a", "s", command);
        assert!(scene.queue().is_empty(), "{command}");
    }
    scene.checked_bash("a", "s", "cargo test -p api filtered");
    assert_eq!(scene.queue().len(), 1);
}
