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
