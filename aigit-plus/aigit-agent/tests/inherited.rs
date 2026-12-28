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
        aigit_plugin_kit::testing::build_bin(
            Path::new(env!("CARGO_BIN_EXE_aigit-agent")),
            "aigit-test",
            "aigit-test",
        );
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
        let path = aigit_plugin_kit::testing::test_path([self.scene.home.clone(), bin_dir()]);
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

    fn fix(&self) -> String {
        self.scene.write("b", "dep/src/lib.rs", GOOD_DEP);
        self.scene.aigit(&self.scene.dir("b"), &["land"]);
        self.scene.settle();
        self.scene
            .git(&self.scene.repo, &["rev-parse", "refs/aigit/main"])
    }

    fn agent(&self, cmd: &str) -> Child {
        let mut run = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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
        ["a", "c"]
            .iter()
            .all(|dir| !s.result(dir)["retry"].is_null())
            .then_some(())
            .ok_or("retry pending")
    });
    for (dir, outcome, code) in [("a", "fail", 101), ("c", "pass", 0)] {
        let result = s.result(dir);
        assert_eq!(result["origin"]["commit"], s.broken, "{result}");
        assert_eq!(
            result["origin"]["dir"],
            s.scene.dir("b").canonicalize().unwrap().to_str().unwrap()
        );
        assert_eq!(result["retry"]["main"], fixed);
        assert_eq!(result["retry"]["state"], outcome);
        assert_eq!(result["retry"]["exit_code"], code);
        let log = fs::read_to_string(result["retry"]["log"].as_str().unwrap()).unwrap();
        if dir == "a" {
            assert!(log.contains("E0277"), "{log}");
        }
        assert!(s.scene.state(dir)["landing"]["checked_version"].is_null());
        let said = Scene::said(&s.scene.checked_bash(dir, dir, "pwd"));
        assert!(
            said.contains("隔离补测") && said.contains("退出码"),
            "{said}"
        );
        s.scene.stop(dir, dir, Some(0), false);
    }
    assert_eq!(s.scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
    assert_eq!(s.scene.queue(), queue);
    assert_eq!(
        s.scene
            .git(&s.scene.repo, &["rev-parse", "refs/aigit/main"]),
        fixed
    );
    let runs = fs::read_to_string(&s.runs).unwrap();
    // One baseline observation plus two boundary confirmations, for both agents combined.
    assert_eq!(
        runs.lines().filter(|r| r.starts_with(&s.broken)).count(),
        3,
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
    let key = format!("aigit-test-fast:@all:{}", s.broken);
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
    s.review();
    assert_eq!(s.result("a")["origin"]["commit"], s.broken);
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
    s.review();
    assert_eq!(s.result("a")["origin"]["commit"], s.broken);
    let state = s.scene.state("a");
    let failed = state["landing"]["check_failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{state}");
    assert!(failed.contains(&json!("cargo test")));
    assert!(state["landing"]["checked_version"].is_null());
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
