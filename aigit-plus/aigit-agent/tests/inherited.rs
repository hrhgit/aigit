//! Native hook -> active compiler output -> background comparison and retry.
#![cfg(unix)] // The instrumented Cargo launcher is a shell executable.
use crate::common::{Scene, base, bin_dir, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Child, Command};

const CHECK: &str = "cargo check --offline --message-format=json";
const GOOD_DEP: &str = "pub fn dep() -> u32 { 1 }\n";
const BAD_DEP: &str = "pub fn dep() -> u32 { false }\n";
const BAD_EDIT: &str = "pub fn x() -> u32 { dep::dep() + false }\n";
const GOOD_EDIT: &str = "pub fn x() -> u32 { dep::dep() + 3 }\n";

struct ReviewScene {
    scene: Scene,
    runs: std::path::PathBuf,
    broken: String,
}

impl ReviewScene {
    fn new(label: &str) -> Self {
        let scene = Scene::new(label, &["a", "b", "c"]);
        for name in ["aigit-test", "aigit-run"] {
            aigit_test_kit::build_bin(
                Path::new(aigit_test_kit::cargo_bin!("aigit-agent")),
                name,
                name,
            );
        }
        scene.config("aigit.follow", "false");
        scene.config("aigit-test.fastCmd", CHECK);
        scene.config("aigit-test.runner", "0123456789abcdef0123456789abcdef");
        let runs = scene.root.join("runs");
        let cargo = aigit_plugin_kit::platform::on_path("cargo").unwrap();
        write_exec(
            scene.home.join("cargo"),
            &format!(
                "#!/bin/sh\nif [ \"$1\" = check ]; then\n  echo \"${{AIGIT_TEST_COMMIT:-active}}:$PWD\" >> '{}'\n  if [ -n \"$AIGIT_TEST_COMMIT\" ] && grep -q 'hold_retry' src/lib.rs; then\n    touch '{}'\n    while [ ! -f '{}' ]; do sleep 0.02; done\n  fi\nfi\nexec '{}' \"$@\"\n",
                runs.display(),
                scene.root.join("started").display(),
                scene.root.join("release").display(),
                cargo.display(),
            ),
        );
        scene.write("b", ".gitignore", "Cargo.lock\ntarget/\n");
        scene.write("b", "Cargo.toml",
            "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n[dependencies]\ndep={path='dep'}\n[workspace]\n");
        scene.write(
            "b",
            "dep/Cargo.toml",
            "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
        );
        scene.write("b", "dep/src/lib.rs", GOOD_DEP);
        scene.aigit(&scene.dir("b"), &["land"]);
        scene.settle();
        scene.session_start("b", "b");
        scene.edit("b", "b", "dep/src/lib.rs", BAD_DEP);
        scene.aigit(&scene.dir("b"), &["land"]);
        scene.settle();
        let broken = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
        for dir in ["a", "c"] {
            scene.aigit(&scene.dir(dir), &["sync"]);
            scene.session_start(dir, dir);
        }
        Self {
            scene,
            runs,
            broken,
        }
    }

    fn env(&self, cmd: &mut Command) {
        self.scene.env(cmd);
        let path = aigit_test_kit::test_path([self.scene.home.clone(), bin_dir()]);
        cmd.env("PATH", path);
    }

    fn hook(&self, payload: &Value) -> Value {
        // Use the same tool lookup environment on both sides of the hook.
        use std::io::Write;
        use std::process::Stdio;
        let name = payload["hook_event_name"].as_str().unwrap();
        let mut cmd = crate::common::hook_command("claude", name);
        self.env(&mut cmd);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    fn fail(&self, dir: &str, id: &str, command: &str, mixed: bool) {
        let cwd = self.scene.dir(dir);
        let mut pre = base(&cwd, dir, "PreToolUse");
        pre["tool_name"] = json!("Bash");
        pre["tool_use_id"] = json!(id);
        pre["tool_input"] = json!({"command": command});
        self.hook(&pre);
        let mut cmd = if command == CHECK {
            let mut cmd = Command::new(self.scene.home.join("cargo"));
            cmd.args(["check", "--offline", "--message-format=json"]);
            cmd
        } else {
            let mut cmd = Command::new(bin_dir().join("aigit"));
            cmd.args(command.split_whitespace().skip(1));
            cmd
        };
        self.env(&mut cmd);
        let out = cmd.current_dir(&cwd).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        let mut stdout = String::from_utf8(out.stdout).unwrap();
        if mixed {
            let extra = json!({"reason":"compiler-message","target":{"name":"app"},
                "message":{"level":"error","message":"extra","code":{"code":"E0425"},"spans":[
                {"is_primary":true,"file_name":"src/lib.rs","line_start":1,"column_start":3}]}});
            stdout = format!("{extra}\n{stdout}");
        }
        let mut post = base(&cwd, dir, "PostToolUseFailure");
        post["tool_name"] = json!("Bash");
        post["tool_use_id"] = json!(id);
        post["tool_input"] = json!({"command":command});
        post["tool_response"] = json!({"stdout":stdout});
        post["error"] = json!("command failed");
        self.hook(&post);
    }

    fn pass(&self, dir: &str, id: &str, command: &str) {
        let cwd = self.scene.dir(dir);
        let mut pre = base(&cwd, dir, "PreToolUse");
        pre["tool_name"] = json!("Bash");
        pre["tool_use_id"] = json!(id);
        pre["tool_input"] = json!({"command": command});
        self.hook(&pre);
        let mut cmd = Command::new(self.scene.home.join("cargo"));
        cmd.args(["check", "--offline", "--message-format=json"]);
        self.env(&mut cmd);
        let out = cmd.current_dir(&cwd).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let mut post = base(&cwd, dir, "PostToolUse");
        post["tool_name"] = json!("Bash");
        post["tool_use_id"] = json!(id);
        post["tool_input"] = json!({"command": command});
        post["tool_response"] = json!({
            "stdout": String::from_utf8(out.stdout).unwrap(),
            "stderr": String::from_utf8(out.stderr).unwrap(),
            "interrupted": false,
        });
        self.hook(&post);
    }

    fn main_message(&self, format: &str) -> String {
        self.scene
            .git(&self.scene.repo, &["log", "-1", format, "refs/aigit/main"])
    }

    fn status_text(&self, dir: &str) -> String {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        self.env(&mut cmd);
        let out = cmd
            .current_dir(self.scene.dir(dir))
            .arg("status")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn fix(&self) -> String {
        self.scene.write("b", "dep/src/lib.rs", GOOD_DEP);
        self.scene.aigit(&self.scene.dir("b"), &["land"]);
        self.scene.settle();
        self.scene
            .git(&self.scene.repo, &["rev-parse", "refs/aigit/main"])
    }

    fn agent(&self, cmd: &str) -> Child {
        let mut run = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        self.env(&mut run);
        run.current_dir(&self.scene.repo).arg(cmd).spawn().unwrap()
    }

    fn review(&self) {
        assert!(self.agent("_review-checks").wait().unwrap().success());
    }

    fn result(&self, dir: &str) -> Value {
        let state = self.scene.state(dir);
        state["landing"]["review"]
            .as_object()
            .and_then(|values| values.values().next())
            .map(|value| value["result"].clone())
            .unwrap_or_default()
    }

    fn fast(&self) {
        let mut cmd = Command::new(bin_dir().join("aigit-test"));
        self.env(&mut cmd);
        let output = cmd
            .current_dir(&self.scene.repo)
            .arg("_fast")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn skipped_b_is_shared_and_fixed_c_retries_both_exact_changes() {
    let s = ReviewScene::new("review-skipped");
    s.scene.edit("a", "a", "src/lib.rs", BAD_EDIT);
    s.scene.edit("c", "c", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "bad-edit", CHECK, false);
    s.fail(
        "c",
        "good-edit",
        "aigit test exec -- cargo check --offline --message-format=json",
        false,
    );
    let old_version = s.scene.status("c")["status"]["version"]["commit"].clone();
    let fixed = s.fix();
    s.scene.aigit(&s.scene.dir("c"), &["sync"]);
    assert_ne!(
        s.scene.status("c")["status"]["version"]["commit"],
        old_version
    );
    let queue = s.scene.queue();
    s.fast();
    assert!(s.agent("_tick").wait().unwrap().success());
    crate::common::wait_for_ok("background compiler reviews", || {
        (!s.result("a")["retry"].is_null()
            && s.scene.state("c")["landing"]["check_failed"].is_null()
            && s.scene.state("c")["landing"]["review"].is_null())
        .then_some(())
        .ok_or("retry pending")
    });
    assert_eq!(s.scene.queue(), queue);

    let a_result = s.result("a");
    assert_eq!(a_result["origin"]["commit"], s.broken, "{a_result}");
    assert_eq!(
        a_result["origin"]["dir"],
        s.scene.dir("b").canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(a_result["retry"]["main"], fixed);
    assert_eq!(a_result["retry"]["state"], "fail");
    assert_eq!(a_result["retry"]["exit_code"], 101);
    let log = fs::read_to_string(a_result["retry"]["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("E0277"), "{log}");
    assert!(s.scene.state("a")["landing"]["checked_version"].is_null());
    let a_said = Scene::said(&s.scene.checked_bash("a", "a", "pwd"));
    assert!(
        a_said.contains("隔离补测") && a_said.contains("退出码"),
        "{a_said}"
    );
    s.scene.stop("a", "a", Some(0), false);
    assert_eq!(s.scene.queue(), queue);

    assert!(s.scene.state("c")["landing"]["checked_version"].is_null());
    assert!(s.scene.state("c")["landing"]["unverified"].is_null());
    let c_said = Scene::said(&s.scene.checked_bash("c", "c", "pwd"));
    let fixed_short = aigit_plugin_kit::short_id(&fixed);
    assert!(
        c_said.contains(&format!(
            "已在主干 {fixed_short} 上补测通过，改动照常落地。"
        )),
        "{c_said}"
    );
    s.scene.stop("c", "c", Some(0), false);
    s.scene.settle();
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), GOOD_EDIT);
    assert_eq!(s.scene.queue().len(), queue.len() + 1);
    assert!(!s.main_message("--format=%B").contains("没验证："));
    assert_ne!(
        s.scene
            .git(&s.scene.repo, &["rev-parse", "refs/aigit/main"]),
        fixed
    );
    let runs = fs::read_to_string(&s.runs).unwrap();
    // Compiler errors are deterministic: one observation serves both agents.
    assert_eq!(
        runs.lines().filter(|r| r.starts_with(&s.broken)).count(),
        1,
        "{runs}"
    );
    assert_eq!(
        runs.lines().filter(|r| r.starts_with(&fixed)).count(),
        1,
        "{runs}"
    );
    assert_eq!(runs.lines().filter(|r| r.starts_with("active:")).count(), 2);
}

#[test]
fn mixed_errors_and_independent_scopes_remain_failed() {
    let s = ReviewScene::new("review-mixed");
    s.scene.edit("a", "a", "src/lib.rs", BAD_EDIT);
    s.fast();
    s.fail("a", "mixed", CHECK, true);
    s.review();
    let result = s.result("a");
    assert_eq!(result["origin"]["commit"], s.broken, "{result}");
    assert_eq!(result["origin"]["all_errors"], false);
    // Fast and full checks share the same repair note for a block and origin.
    let key = format!("aigit-test:@all:{}", s.broken);
    let responsible = s.scene.state("b");
    assert!(
        responsible["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note["key"] == key),
        "{responsible}"
    );
    assert!(result["retry"].is_null());
    assert!(s.scene.state("a")["landing"]["check_failed"].is_array());
    let queue = s.scene.queue();
    s.scene.stop("a", "a", Some(0), false);
    assert_eq!(s.scene.queue(), queue);
}

#[test]
fn edit_during_retry_cannot_receive_the_old_result() {
    let s = ReviewScene::new("review-editing");
    s.scene.edit(
        "a",
        "a",
        "src/lib.rs",
        &format!("{GOOD_EDIT}// hold_retry\n"),
    );
    s.fail("a", "early", CHECK, false);
    let fixed = s.fix();
    let mut background = s.agent("_review-checks");
    crate::common::wait_for_ok("isolated retry started", || {
        s.scene
            .root
            .join("started")
            .exists()
            .then_some(())
            .ok_or("not running")
    });
    s.scene.edit("a", "a", "src/lib.rs", BAD_EDIT);
    fs::write(s.scene.root.join("release"), "").unwrap();
    assert!(background.wait().unwrap().success());
    assert!(s.result("a")["retry"].is_null());
    assert!(s.scene.state("a")["landing"]["check_failed"].is_array());
    assert!(s.scene.state("a")["landing"]["unverified"].is_null());
    assert!(s.scene.state("a")["landing"]["checked_version"].is_null());
    assert_eq!(
        s.scene
            .git(&s.scene.repo, &["rev-parse", "refs/aigit/main"]),
        fixed
    );
    assert_eq!(
        fs::read_to_string(s.scene.dir("a").join("src/lib.rs")).unwrap(),
        BAD_EDIT
    );
}

#[test]
fn a_single_local_block_keeps_its_own_check_and_an_independent_failure() {
    let s = ReviewScene::new("review-local");
    s.scene.config("aigit-test.block.app.cmd", CHECK);
    s.scene.config("aigit-test.block.app.fastCmd", CHECK);
    s.scene.config("aigit-test.block.app.paths", "src/**");
    s.scene.config("aigit-test.block.other.cmd", "false");
    s.scene.config("aigit-test.block.other.paths", "dep/**");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.scene.pre_bash("a", "a", "independent", "cargo test");
    let mut failed = base(&s.scene.dir("a"), "a", "PostToolUseFailure");
    failed["tool_name"] = json!("Bash");
    failed["tool_use_id"] = json!("independent");
    failed["tool_input"] = json!({"command":"cargo test"});
    failed["error"] = json!("failed");
    s.scene.hook(&failed);
    s.fail("a", "named", "aigit test local", false);
    let queue = s.scene.queue();
    s.review();
    let state = s.scene.state("a");
    assert_eq!(state["landing"]["check_failed"], json!(["cargo test"]));
    assert!(state["landing"]["review"].is_null());
    let unverified = state["landing"]["unverified"].as_object().unwrap();
    assert_eq!(unverified.len(), 1, "{state}");
    assert_eq!(unverified.values().next().unwrap(), &json!(s.broken));
    assert!(state["landing"]["checked_version"].is_null());
    s.scene.stop("a", "a", Some(0), false);
    assert_eq!(s.scene.queue(), queue);
}

#[test]
fn changed_test_definition_cannot_explain_a_previous_failure() {
    let s = ReviewScene::new("review-config");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "old-config", CHECK, false);
    s.scene.config("aigit-test.jobs", "2");
    s.review();
    assert!(s.result("a")["origin"].is_null());
    assert!(s.scene.state("a")["landing"]["check_failed"].is_array());
    let runs = fs::read_to_string(&s.runs).unwrap();
    assert_eq!(runs.lines().count(), 1, "{runs}");
}

#[test]
fn other_dirs_main_failure_releases_as_unverified_and_lands_at_turn_end() {
    let s = ReviewScene::new("review-unverified-turn-end");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "other-fail", CHECK, false);
    let queue = s.scene.queue();
    s.review();

    let state = s.scene.state("a");
    assert!(state["landing"]["check_failed"].is_null(), "{state}");
    assert!(state["landing"]["review"].is_null(), "{state}");
    assert!(state["landing"]["checked_version"].is_null(), "{state}");
    let unverified = state["landing"]["unverified"].as_object().unwrap();
    assert_eq!(unverified.len(), 1, "{state}");
    let (scope, commit) = unverified.iter().next().unwrap();
    assert_eq!(commit, &json!(s.broken));
    assert_eq!(s.scene.queue(), queue);

    let st = s.scene.agent_status("a");
    assert_eq!(
        st["unverified"],
        json!([{"scope": scope, "main_commit": s.broken}]),
        "{st}"
    );
    let broken_short = aigit_plugin_kit::short_id(&s.broken);
    let expected_line = format!("没验证：{scope}（主干 {broken_short} 的错挡住）");
    assert!(s.status_text("a").contains(&expected_line));

    let said = Scene::said(&s.scene.checked_bash("a", "a", "pwd"));
    assert!(
        said.contains("这个错不是你的，不用处理。改动照常落地，主干修好后会补测。"),
        "{said}"
    );
    assert!(!said.contains("最近一次检查失败，这一版先不自动落"));

    s.scene.stop("a", "a", Some(0), false);
    s.scene.settle();
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), GOOD_EDIT);
    assert_eq!(s.main_message("--format=%s"), "a：src/lib.rs");
    let body = s.main_message("--format=%B");
    assert!(body.contains(&format!("\n\n{expected_line}")), "{body}");
    assert!(s.scene.state("a")["landing"]["checked_version"].is_null());
    assert!(s.scene.state("a")["landing"]["unverified"].is_null());
    assert_eq!(s.scene.agent_status("a")["unverified"], json!([]));
}

#[test]
fn review_after_turn_end_lands_skipped_version_once_in_background() {
    let s = ReviewScene::new("review-after-turn-end");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "after-stop", CHECK, false);
    let scope = s.scene.state("a")["landing"]["check_failed"][0]
        .as_str()
        .unwrap()
        .to_string();
    let queue = s.scene.queue();

    s.scene.stop("a", "a", Some(0), false);
    assert_eq!(s.scene.queue(), queue);
    let before = s.scene.state("a");
    assert!(before["landing"]["skipped_version"].is_string(), "{before}");
    assert!(
        before["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "check-failed"),
        "{before}"
    );

    s.review();
    s.scene.settle();
    assert_eq!(s.scene.queue().len(), queue.len() + 1);
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), GOOD_EDIT);
    let broken_short = aigit_plugin_kit::short_id(&s.broken);
    assert_eq!(s.main_message("--format=%s"), "a：src/lib.rs");
    assert!(s.main_message("--format=%B").contains(&format!(
        "\n\n没验证：{scope}（主干 {broken_short} 的错挡住）"
    )));
    let after = s.scene.state("a");
    assert!(after["landing"]["skipped_version"].is_null(), "{after}");
    assert!(after["landing"]["checked_version"].is_null(), "{after}");
    assert!(
        !after["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "check-failed"),
        "{after}"
    );

    s.review();
    s.scene.settle();
    assert_eq!(s.scene.queue().len(), queue.len() + 1);
    let said = Scene::said(&s.scene.checked_bash("a", "a", "pwd"));
    assert!(
        said.contains("这个错不是你的，不用处理。改动照常落地，主干修好后会补测。"),
        "{said}"
    );
    assert!(!said.contains("最近一次检查失败，这一版先不自动落"));
}

#[test]
fn own_broken_landing_remains_blocked() {
    let s = ReviewScene::new("review-own-broken");
    s.scene.edit("b", "b", "src/lib.rs", GOOD_EDIT);
    s.fail("b", "own-fail", CHECK, false);
    let queue = s.scene.queue();
    s.review();

    assert_eq!(s.result("b")["origin"]["commit"], s.broken);
    let state = s.scene.state("b");
    assert!(state["landing"]["check_failed"].is_array(), "{state}");
    assert!(state["landing"]["unverified"].is_null(), "{state}");
    assert_eq!(s.scene.agent_status("b")["unverified"], json!([]));
    let said = Scene::said(&s.scene.checked_bash("b", "b", "pwd"));
    assert!(!said.contains("这个错不是你的"), "{said}");

    s.scene.stop("b", "b", Some(0), false);
    assert_eq!(s.scene.queue(), queue);
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

#[test]
fn active_pass_after_release_clears_unverified_before_landing() {
    let s = ReviewScene::new("review-active-pass");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "before-pass", CHECK, false);
    s.review();
    assert!(s.scene.state("a")["landing"]["unverified"].is_object());

    s.fix();
    s.scene.aigit(&s.scene.dir("a"), &["sync"]);
    let updated = "pub fn x() -> u32 { dep::dep() + 4 }\n";
    s.scene.edit("a", "a", "src/lib.rs", updated);
    assert!(
        s.scene.state("a")["landing"]["unverified"].is_object(),
        "unverified must survive edits until checked or landed"
    );

    s.pass("a", "active-pass", CHECK);
    s.scene.settle();
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), updated);
    assert!(s.scene.state("a")["landing"]["unverified"].is_null());
    assert_eq!(s.scene.agent_status("a")["unverified"], json!([]));
    assert!(!s.main_message("--format=%B").contains("没验证："));
}

#[test]
fn external_hold_defers_background_landing_until_next_timing() {
    let s = ReviewScene::new("review-external-hold");
    s.scene.edit("a", "a", "src/lib.rs", GOOD_EDIT);
    s.fail("a", "held-fail", CHECK, false);
    let a = s.scene.dir("a");
    s.scene
        .aigit_quiet(&a, &["hold", "external-task", "--for", "600"]);
    let queue = s.scene.queue();

    s.scene.stop("a", "a", Some(0), false);
    assert_eq!(s.scene.queue(), queue);
    s.review();
    assert_eq!(s.scene.queue(), queue);
    let state = s.scene.state("a");
    assert!(state["landing"]["check_failed"].is_null(), "{state}");
    assert!(state["landing"]["unverified"].is_object(), "{state}");

    s.scene
        .aigit_quiet(&a, &["hold", "--release", "external-task"]);
    assert_eq!(s.scene.queue(), queue);
    s.scene.stop("a", "a", Some(0), false);
    s.scene.settle();
    assert_eq!(s.scene.queue().len(), queue.len() + 1);
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), GOOD_EDIT);
    assert!(s.main_message("--format=%B").contains("没验证："));
}
