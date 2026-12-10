//! Per-check-kind failure tracking and legacy `check_failed: true` compatibility:
//! - Passing a different check kind (`cargo clippy`) does not clear `cargo test` failure;
//! - Multiple failed kinds (`cargo test`, `pytest`) must each pass before auto-landing;
//! - Custom `aigit-agent.check` prefixes participate by their own prefix;
//! - Legacy state files with `landing.check_failed: true` load without corruption and
//!   clear when any check passes.

mod common;

use common::{Scene, base};
use serde_json::{Value, json};
use std::fs;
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
    scene.config("aigit-agent.idleSteps", "2");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn broken_test() {}\n");

    fail_bash(&scene, "a", "s1", "cargo test -p aigit-agent");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );

    // Passing `cargo clippy` must NOT clear `cargo test` failure or land on Signal 3.
    let clippy_reply = scene.checked_bash("a", "s1", "cargo clippy --all-targets");
    assert!(Scene::said(&clippy_reply).is_empty(), "{clippy_reply}");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    assert!(
        scene.queue().is_empty(),
        "passing cargo clippy must not land while cargo test failed: {:?}",
        scene.queue()
    );

    // Signal 5 (idle reads) and TurnEnd still do not land.
    for _ in 0..3 {
        scene.read("a", "s1");
    }
    assert!(scene.queue().is_empty());
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(
        scene.queue().is_empty(),
        "TurnEnd must not land after unrelated check passed"
    );

    // Next edit gets the once-only notice; passing `cargo test` then lands immediately.
    let edit_reply = scene.edit("a", "s1", "src/lib.rs", "pub fn fixed_test() {}\n");
    assert!(
        Scene::said(&edit_reply).contains(EXPECTED_NOTICE),
        "expected once-only notice, got: {edit_reply}"
    );
    let pass_reply = scene.checked_bash("a", "s1", "cargo test");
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
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["./run-checks"])
    );
    scene.checked_bash("a", "s1", "cargo clippy");
    assert_eq!(
        scene.queue().len(),
        1,
        "cargo clippy must not clear custom check"
    );
    scene.checked_bash("a", "s1", "./run-checks --all");
    assert_eq!(scene.queue().len(), 2, "passing custom check must land");
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("custom check\n"));
}

#[test]
fn chained_check_commands_use_the_last_matching_check_segment() {
    let scene = Scene::new("check-kind-chained", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn chained() {}\n");

    fail_bash(&scene, "a", "s1", "cargo fmt && cargo test");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );

    // `cargo test && cargo clippy`: last segment is `cargo clippy`, so `cargo test` remains failed.
    scene.checked_bash("a", "s1", "cargo test && cargo clippy");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    assert!(scene.queue().is_empty());

    // `cargo clippy && cargo test`: last segment is `cargo test` -> clears and lands.
    scene.checked_bash("a", "s1", "cargo clippy && cargo test");
    assert!(!scene.queue().is_empty());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn chained() {}\n")
    );
}

#[test]
fn legacy_bool_check_failed_true_is_readable_and_cleared_by_any_check() {
    let scene = Scene::new("check-kind-legacy-bool", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn legacy_v1() {}\n");

    // Rewrite state file on disk to legacy boolean `check_failed: true`.
    let state_path = scene.state_file("a");
    let mut raw: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    raw["landing"]["check_failed"] = json!(true);
    fs::write(&state_path, serde_json::to_vec(&raw).unwrap()).unwrap();

    // `aigit agent status --json` reads it cleanly without reporting corrupt_state.
    let status = scene.agent(&scene.repo, &["status", "--json"]);
    let corrupt = status["alarms"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|a| a["kind"] == "corrupt_state");
    assert!(
        !corrupt,
        "legacy check_failed: true must not be corrupt: {status}"
    );

    // TurnEnd is blocked by the legacy unknown failure.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(
        scene.queue().is_empty(),
        "legacy check_failed: true must block TurnEnd"
    );
    assert_eq!(scene.state("a")["landing"]["check_failed"], json!([""]));

    // Any passing check clears the legacy unknown failure and lands.
    scene.checked_bash("a", "s1", "cargo clippy");
    assert!(
        !scene.queue().is_empty(),
        "any passing check must clear legacy check_failed: true and land"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn legacy_v1() {}\n")
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());

    // Legacy `check_failed: false` also parses cleanly and does not block TurnEnd.
    scene.edit("a", "s1", "g.txt", "legacy false\n");
    let mut raw2: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    raw2["landing"]["check_failed"] = json!(false);
    fs::write(&state_path, serde_json::to_vec(&raw2).unwrap()).unwrap();
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("legacy false\n"));
}
