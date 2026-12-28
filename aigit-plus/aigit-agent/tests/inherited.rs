//! Verify the native hook -> normalized diagnostics -> landing decision path.
use crate::common::{Scene, base};
use aigit_plugin_kit::diagnostics::{cargo_errors, definition};
use serde_json::{Value, json};
use std::fs;

const CHECK: &str = "cargo check --message-format=json";

fn fail(scene: &Scene, id: &str, cmd: &str, output: &str) -> Value {
    scene.pre_bash("a", "s1", id, cmd);
    let mut post = base(&scene.dir("a"), "s1", "PostToolUseFailure");
    post["tool_name"] = json!("Bash");
    post["tool_use_id"] = json!(id);
    post["tool_input"] = json!({"command":cmd});
    post["tool_response"] = json!({"stdout":output});
    post["error"] = json!("failure");
    scene.hook(&post)
}

fn failure_scene() -> (Scene, Value, String) {
    let scene = Scene::new("inherited", &["a", "b"]);
    let cmd = CHECK;
    let diagnostic = json!({"reason":"compiler-message","target":{"name":"api"},
      "message":{"level":"error","code":{"code":"E0061"},"spans":[
      {"is_primary":true,"file_name":"src/lib.rs","line_start":1,"column_start":3}]}});
    let end = json!({"reason":"build-finished","success":false});
    let output = format!("{diagnostic}\n{end}");
    scene.git(&scene.repo, &["config", "aigit-test.fastCmd", cmd]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "work\n");
    let upstream = scene.status("a")["base"].clone();
    let result = json!({"definition":definition(&scene.dir("a")).unwrap(),"main":upstream,
        "checks":[{"passed":false,"command":cmd,"block":"@all","dir":scene.dir("b"),"culprit":upstream,
        "notified":true,"diagnostics":cargo_errors(output.clone().as_bytes()).unwrap()}]});
    fs::create_dir_all(scene.data().join("test/fast")).unwrap();
    (scene, result, output)
}

#[test]
fn only_an_exact_confirmed_upstream_failure_is_inherited() {
    let (scene, mut result, output) = failure_scene();
    let cmd = CHECK;
    let dir = scene.data().join("test/fast");
    let run = |id: &str, report: &serde_json::Value, output: String| {
        fs::write(dir.join("results.json"), report.to_string()).unwrap();
        fail(&scene, id, cmd, &output)
    };
    let reply = run("same", &result, output.clone());
    assert!(
        scene.state("a")["landing"]["check_failed"].is_null(),
        "{reply}"
    );
    assert!(Scene::said(&reply).contains("主干"), "{reply}");
    fs::rename(
        dir.join("results.json"),
        dir.parent().unwrap().join("results.json"),
    )
    .unwrap();
    let reply = run("regular", &json!(null), output.clone());
    assert!(Scene::said(&reply).contains("主干"), "{reply}");
    fs::remove_file(dir.parent().unwrap().join("results.json")).unwrap();
    let (first, end) = output.split_once('\n').unwrap();
    let mut other: Value = serde_json::from_str(first).unwrap();
    other["message"]["spans"][0]["line_start"] = json!(4);
    run("mixed", &result, format!("{first}\n{other}\n{end}"));
    assert!(scene.state("a")["landing"]["check_failed"].is_array());
    run("again", &result, output.clone());
    assert!(scene.state("a")["landing"]["check_failed"].is_array());
    scene.checked_bash("a", "s1", cmd);
    scene.settle();
    scene.edit("a", "s1", "f.txt", "next\n");
    result["main"] = json!("obsolete");
    run("stale", &result, output.clone());
    assert!(scene.state("a")["landing"]["check_failed"].is_array());
}

#[test]
fn late_diagnosis_allows_the_next_turn_end_without_a_local_rerun() {
    let (scene, report, output) = failure_scene();
    fail(&scene, "early", CHECK, &output);
    scene.stop("a", "s1", Some(0), false);
    assert!(scene.queue().is_empty());
    assert!(scene.state("a")["landing"]["check_failed"].is_array());
    fs::write(
        scene.data().join("test/fast/results.json"),
        report.to_string(),
    )
    .unwrap();
    scene.stop("a", "s1", Some(0), false);
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("work\n"));
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
}

#[test]
fn late_diagnosis_clears_only_the_matching_failure() {
    let (scene, report, output) = failure_scene();
    fail(&scene, "early", CHECK, &output);
    fail(&scene, "again", CHECK, &output);
    fail(&scene, "other", "cargo test", "");
    let path = scene.data().join("test/results.json");
    let mut stale = report.clone();
    stale["main"] = json!("another-commit");
    fs::write(&path, stale.to_string()).unwrap();
    scene.stop("a", "s1", Some(0), false);
    assert_eq!(
        scene.state("a")["landing"]["check_failed"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::write(path, report.to_string()).unwrap();
    scene.stop("a", "s1", Some(0), false);
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    assert!(scene.queue().is_empty());
}

#[test]
fn idle_review_withdraws_the_notice_without_triggering_a_landing() {
    let (scene, report, output) = failure_scene();
    fail(&scene, "early", CHECK, &output);
    scene.stop("a", "s1", Some(0), false);
    let notice = || {
        scene.state("a")["inbox"]["notes"]
            .as_array()
            .is_some_and(|items| items.iter().any(|n| n["key"] == "check-failed"))
    };
    assert!(notice());
    fs::write(
        scene.data().join("test/fast/results.json"),
        report.to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        scene.env(&mut cmd);
        let result = cmd.current_dir(&scene.repo).arg("_tick").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(scene.state("a")["landing"]["check_failed"].is_null());
        assert!(!notice());
        assert!(scene.queue().is_empty());
    }
}

#[test]
fn late_diagnosis_must_match_the_version_and_test_settings() {
    for change_config in [true, false] {
        let (scene, report, output) = failure_scene();
        fail(&scene, "early", CHECK, &output);
        if change_config {
            scene.config(
                "aigit-test.fastCmd",
                "cargo check -p ui --message-format=json",
            );
        } else {
            scene.edit("a", "s1", "f.txt", "later");
        }
        fs::write(
            scene.data().join("test/fast/results.json"),
            report.to_string(),
        )
        .unwrap();
        scene.stop("a", "s1", Some(0), false);
        assert!(scene.state("a")["landing"]["check_failed"].is_array());
        assert!(scene.queue().is_empty());
    }
}

#[test]
fn late_diagnosis_cannot_erase_an_independent_failure_in_the_same_scope() {
    for plain_first in [true, false] {
        let (scene, report, output) = failure_scene();
        let runs = if plain_first {
            ["", output.as_str()]
        } else {
            [output.as_str(), ""]
        };
        fail(&scene, "first", CHECK, runs[0]);
        fail(&scene, "second", CHECK, runs[1]);
        fs::write(
            scene.data().join("test/fast/results.json"),
            report.to_string(),
        )
        .unwrap();
        scene.stop("a", "s1", Some(0), false);
        assert!(scene.state("a")["landing"]["check_failed"].is_array());
        assert!(scene.queue().is_empty());
    }
}

#[test]
fn a_real_fast_compile_explains_a_peers_error_and_leaves_turn_end_free() {
    use std::process::Command;
    let scene = Scene::new("inherited-real", &["a", "b"]);
    let test = aigit_plugin_kit::testing::build_bin(
        std::path::Path::new(env!("CARGO_BIN_EXE_aigit-agent")),
        "aigit-test",
        "aigit-test",
    );
    let author = scene.dir("b");
    let peer = scene.dir("a");
    let command = "cargo check --offline --message-format=json";
    scene.config("aigit-test.block.api.fastCmd", command);
    scene.config("aigit-test.block.api.cmd", command);
    scene.config("aigit-test.block.api.paths", "g.txt");
    scene.config("aigit-test.block.ui.cmd", "true");
    scene.config("aigit-test.block.ui.paths", "ui/**");
    let compile = || {
        let mut cmd = Command::new(&test);
        scene.env(&mut cmd);
        let result = cmd.current_dir(&scene.repo).arg("_fast").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        scene.aigit(&scene.repo, &["test", "status"])["fast"].clone()
    };
    scene.write(
        "b",
        "Cargo.toml",
        "[package]\nname='peer'\nversion='0.1.0'\nedition='2021'\n\n[workspace]\n",
    );
    scene.write("b", ".gitignore", "Cargo.lock\ntarget/\n");
    scene.aigit(&author, &["land"]);
    scene.settle();
    let healthy = compile();
    assert_eq!(healthy["checks"][0]["passed"], true, "{healthy}");
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() -> u32 { false }\n");
    scene.stop("b", "sb", Some(0), false);
    scene.settle();
    scene.aigit(&peer, &["sync"]);
    let broken = compile();
    assert_eq!(
        broken["checks"][0]["dir"],
        author.canonicalize().unwrap().to_str().unwrap(),
        "{broken}"
    );
    assert_eq!(broken["checks"][0]["notified"], true, "{broken}");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "g.txt", "peer work\n");
    scene.pre_bash("a", "sa", "real", command);
    let output = Command::new("cargo")
        .current_dir(&peer)
        .env("CARGO_TARGET_DIR", scene.root.join("peer-target"))
        .args(["check", "--offline", "--message-format=json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let mut post = base(&peer, "sa", "PostToolUseFailure");
    post["tool_name"] = json!("Bash");
    post["tool_use_id"] = json!("real");
    post["tool_input"] = json!({"command":command});
    post["tool_response"] = json!({"stdout":String::from_utf8(output.stdout).unwrap()});
    let reply = scene.hook(&post);
    assert!(
        Scene::said(&reply).contains("主干已有相同编译错误"),
        "{reply} {broken}"
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    verify_local_failure(&scene, &test);
    scene.stop("a", "sa", Some(0), false);
    scene.settle();
    assert_eq!(scene.on_main("g.txt").unwrap(), "peer work\n");
}

fn verify_local_failure(scene: &Scene, test: &std::path::Path) {
    let peer = scene.dir("a");
    let command = "aigit test local";
    scene.pre_bash("a", "sa", "local", command);
    let mut cmd = std::process::Command::new(test);
    scene.env(&mut cmd);
    let output = cmd
        .current_dir(&peer)
        .arg("local")
        .env("CARGO_TARGET_DIR", scene.root.join("peer-target"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let mut post = base(&peer, "sa", "PostToolUseFailure");
    post["tool_name"] = json!("Bash");
    post["tool_use_id"] = json!("local");
    post["tool_input"] = json!({"command":command});
    post["tool_response"] = json!({"stdout":String::from_utf8(output.stdout).unwrap()});
    let reply = scene.hook(&post);
    assert!(
        Scene::said(&reply).contains("主干已有相同编译错误"),
        "{reply}"
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
}
