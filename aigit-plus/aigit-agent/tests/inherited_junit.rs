//! Foreground JUnit reports through the real hook, test plugin and landing queue.
#![cfg(unix)]

use crate::common::{Scene, base, bin_dir};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

const CHECK: &str = "sh checks.sh";
const EXEC: &str = "aigit test exec -- sh checks.sh --all";
const LOCAL: &str = "aigit test local";
const RERUN: &str = "sh checks.sh {class} {name}";

struct JunitScene(Scene);

impl JunitScene {
    fn new(label: &str, block: bool, rerun: bool) -> Self {
        let scene = Scene::new(label, &["a", "b", "c"]);
        for name in ["aigit-test", "aigit-run"] {
            aigit_test_kit::build_bin(
                Path::new(aigit_test_kit::cargo_bin!("aigit-agent")),
                name,
                name,
            );
        }
        scene.config("aigit.follow", "false");
        scene.config("aigit-agent.check", CHECK);
        let scope = if block {
            "aigit-test.block.app"
        } else {
            "aigit-test"
        };
        scene.config(&format!("{scope}.cmd"), CHECK);
        scene.config(&format!("{scope}.report"), "test-reports/*.xml");
        if rerun {
            scene.config(&format!("{scope}.rerun"), RERUN);
        }
        if block {
            scene.config("aigit-test.block.app.paths", "app/**");
            scene.config("aigit-test.block.other.cmd", "true");
            scene.config("aigit-test.block.other.paths", "other/**");
        }
        scene.write("b", ".gitignore", "test-reports/\n");
        scene.write(
            "b",
            "checks.sh",
            &format!(
                r#"
set -eu
mkdir -p test-reports
printf '%s:%s\n' "${{AIGIT_TEST_COMMIT:-active}}" "$*" >> '{}'
failed=0
report=test-reports/junit.xml
printf '<testsuite>' > "$report"
for class in alpha beta; do
    if [ "$#" -gt 0 ] && [ "$1" != '--all' ] && [ "$1" != "$class" ]; then continue; fi
    printf '<testcase classname="%s" name="same">' "$class" >> "$report"
    if [ -f "app/$class.bad" ] || [ -f "app/$class-again.bad" ]; then
        printf '<failure/>' >> "$report"
        failed=1
    fi
    printf '</testcase>' >> "$report"
done
printf '</testsuite>' >> "$report"
exit "$failed"
"#,
                scene.root.join("runs").display()
            ),
        );
        scene.aigit(&scene.dir("b"), &["land"]);
        scene.settle();
        let this = Self(scene);
        this.run_main(true);
        this
    }

    fn main(&self) -> String {
        self.0.git(&self.0.repo, &["rev-parse", "refs/aigit/main"])
    }

    fn run_main(&self, passed: bool) {
        let mut cmd = Command::new(bin_dir().join("aigit-test"));
        self.0.env(&mut cmd);
        let out = cmd
            .current_dir(&self.0.repo)
            .args(["run", "--fresh", "--json"])
            .output()
            .unwrap();
        let report: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        assert_eq!(report["passed"], passed, "{report}");
        assert_eq!(report["commit"], self.main(), "{report}");
    }

    fn break_main(&self, dir: &str, class: &str) -> String {
        self.0.aigit(&self.0.dir(dir), &["sync"]);
        self.0.write(dir, &format!("app/{class}.bad"), "broken\n");
        self.0.aigit(&self.0.dir(dir), &["land"]);
        self.0.settle();
        self.main()
    }

    fn fix_main(&self, dir: &str, class: &str) -> String {
        self.0.aigit(&self.0.dir(dir), &["sync"]);
        fs::remove_file(self.0.dir(dir).join(format!("app/{class}.bad"))).unwrap();
        self.0.aigit(&self.0.dir(dir), &["land"]);
        self.0.settle();
        self.main()
    }

    fn start(&self, dir: &str) {
        self.0.aigit(&self.0.dir(dir), &["sync"]);
        self.0.session_start(dir, dir);
    }

    fn edit(&self, dir: &str) {
        self.start(dir);
        self.0.edit(dir, dir, "app/edit.txt", "edit\n");
    }

    fn fail(&self, dir: &str, command: &str) {
        self.0.pre_bash(dir, dir, "check", command);
        let mut cmd = if command == CHECK {
            let mut cmd = Command::new("sh");
            cmd.arg("checks.sh");
            cmd
        } else {
            let mut cmd = Command::new(bin_dir().join("aigit"));
            cmd.args(command.split_whitespace().skip(1));
            cmd
        };
        self.0.env(&mut cmd);
        let out = cmd.current_dir(self.0.dir(dir)).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        self.fail_report(dir, command);
    }

    fn fail_report(&self, dir: &str, command: &str) {
        let mut post = base(&self.0.dir(dir), dir, "PostToolUseFailure");
        post["tool_name"] = json!("Bash");
        post["tool_use_id"] = json!("check");
        post["tool_input"] = json!({"command": command});
        post["error"] = json!("command failed");
        self.0.hook(&post);
    }

    fn review(&self) {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        self.0.env(&mut cmd);
        let out = cmd
            .current_dir(&self.0.repo)
            .arg("_review-checks")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }

    fn blocked_review(&self, dir: &str) -> Value {
        let state = self.0.state(dir);
        assert!(state["landing"]["check_failed"].is_array(), "{state}");
        assert!(state["landing"]["unverified"].is_null(), "{state}");
        let entry = state["landing"]["review"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        entry.clone()
    }

    fn message(&self) -> String {
        self.0.git(
            &self.0.repo,
            &["log", "-1", "--format=%B", "refs/aigit/main"],
        )
    }
}

#[test]
fn all_published_matches_land_unverified_after_turn_end() {
    let s = JunitScene::new("junit-all-matches", false, false);
    s.break_main("c", "alpha");
    let broken = s.break_main("b", "beta");
    s.run_main(false);
    s.edit("a");
    s.fail("a", EXEC);
    let captured = s.blocked_review("a");
    let state = s.0.state("a");
    let scope = state["landing"]["check_failed"][0].as_str().unwrap();
    assert_eq!(
        captured["request"]["tests"].as_array().unwrap().len(),
        2,
        "{captured}"
    );
    // Later writes to the worktree's report cannot change what is reviewed.
    s.0.write("a", "test-reports/junit.xml", "<testsuite/>");
    s.0.stop("a", "a", Some(0), false);
    assert_eq!(s.main(), broken);
    s.review();
    s.0.settle();
    assert_eq!(s.0.on_main("app/edit.txt").as_deref(), Some("edit\n"));
    let body = s.message();
    assert!(
        body.contains(&format!(
            "没验证：{scope}（主干 {} 的错挡住）",
            aigit_plugin_kit::short_id(&broken)
        )),
        "{body}"
    );
    assert!(s.0.state("a")["landing"]["checked_version"].is_null());
}

#[test]
fn same_test_name_in_another_class_does_not_release_the_scope() {
    let s = JunitScene::new("junit-partial", false, false);
    let broken = s.break_main("b", "alpha");
    s.run_main(false);
    s.start("a");
    s.0.edit("a", "a", "app/beta.bad", "new failure\n");
    s.fail("a", CHECK);
    s.review();
    let review = s.blocked_review("a");
    let matched = review["result"]["tests"]
        .as_array()
        .unwrap_or_else(|| panic!("{review}"));
    assert_eq!(matched.len(), 1, "{review}");
    assert_eq!(matched[0]["test"], json!({"class":"alpha", "name":"same"}));
    assert_eq!(matched[0]["commit"], broken);
    s.0.stop("a", "a", Some(0), false);
    assert_eq!(s.main(), broken);
}

#[test]
fn any_origin_from_this_directory_keeps_the_failure_blocked() {
    let s = JunitScene::new("junit-own", false, true);
    let other = s.break_main("c", "alpha");
    let own = s.break_main("b", "beta");
    s.edit("b");
    s.fail("b", CHECK);
    s.review();
    let review = s.blocked_review("b");
    let matched = review["result"]["tests"].as_array().unwrap();
    assert_eq!(matched.len(), 2, "{review}");
    assert_eq!(matched[0]["commit"], other);
    assert_eq!(matched[1]["commit"], own);
    s.0.stop("b", "b", Some(0), false);
    assert_eq!(s.main(), own);
}

#[test]
fn fixed_main_retries_only_failed_cases_for_a_single_local_block() {
    let s = JunitScene::new("junit-fixed", true, true);
    s.break_main("b", "alpha");
    s.edit("a");
    s.fail("a", LOCAL);
    let captured = s.blocked_review("a");
    assert_eq!(captured["request"]["block"], "block:app", "{captured}");
    let fixed = s.fix_main("b", "alpha");
    s.0.aigit(&s.0.dir("a"), &["sync"]);
    s.review();
    let state = s.0.state("a");
    assert!(state["landing"]["check_failed"].is_null(), "{state}");
    assert!(state["landing"]["unverified"].is_null(), "{state}");
    assert!(state["landing"]["checked_version"].is_null(), "{state}");
    let runs = fs::read_to_string(s.0.root.join("runs")).unwrap();
    assert!(
        runs.lines()
            .any(|line| line == format!("{fixed}:alpha same")),
        "{runs}"
    );
    assert!(
        runs.lines()
            .filter(|line| line.contains(":alpha same"))
            .count()
            > 1,
        "{runs}"
    );
    assert!(!runs.contains(":beta same"), "{runs}");
    s.0.stop("a", "a", Some(0), false);
    s.0.settle();
    assert_eq!(s.0.on_main("app/edit.txt").as_deref(), Some("edit\n"));
    assert!(!s.message().contains("没验证："));
}

#[test]
fn a_partial_fix_requires_a_passing_retry_and_keeps_the_rest_unverified() {
    let s = JunitScene::new("junit-partial-fix", false, true);
    s.break_main("b", "alpha");
    s.break_main("b", "beta");
    s.run_main(false);
    s.edit("a");
    s.fail("a", CHECK);
    s.start("c");
    s.0.edit("c", "c", "app/alpha-again.bad", "still fails\n");
    s.fail("c", CHECK);

    let latest = s.fix_main("b", "alpha");
    s.run_main(false);
    s.review();
    let rejected = s.blocked_review("c");
    assert_eq!(rejected["result"]["retry"]["state"], "fail", "{rejected}");
    assert_eq!(rejected["result"]["retry"]["main"], latest, "{rejected}");
    let state = s.0.state("a");
    assert!(state["landing"]["check_failed"].is_null(), "{state}");
    assert_eq!(state["landing"]["unverified"][CHECK], latest, "{state}");
    assert!(state["landing"]["checked_version"].is_null(), "{state}");
    s.0.stop("c", "c", Some(0), false);
    assert_eq!(s.main(), latest);
    s.0.stop("a", "a", Some(0), false);
    s.0.settle();
    assert_eq!(s.0.on_main("app/edit.txt").as_deref(), Some("edit\n"));
    assert!(s.message().contains("没验证："));
}

#[test]
fn a_report_older_than_the_command_does_not_review_a_failure() {
    let s = JunitScene::new("junit-stale", false, true);
    let broken = s.break_main("b", "alpha");
    s.run_main(false);
    s.edit("a");
    s.0.write(
        "a",
        "test-reports/junit.xml",
        "<testsuite><testcase classname=\"alpha\" name=\"same\"><failure/></testcase></testsuite>",
    );
    s.0.pre_bash("a", "a", "check", CHECK);
    s.fail_report("a", CHECK);
    s.review();
    let state = s.0.state("a");
    assert!(state["landing"]["check_failed"].is_array(), "{state}");
    assert!(state["landing"]["review"].is_null(), "{state}");
    s.0.stop("a", "a", Some(0), false);
    assert_eq!(s.main(), broken);
}
