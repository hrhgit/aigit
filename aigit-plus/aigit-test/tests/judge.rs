use crate::common::Lab;
use serde_json::{Value, json};
use std::fs;

#[test]
fn judges_detached_commit_once_without_publishing_failure_facts() {
    let lab = Lab::new("judge");
    let repo = lab.repo();
    let runs = lab.root.join("builds");
    let fast = lab.root.join("compile.sh");
    lab.write_exec(
        &fast,
        &format!(
            r#"#!/bin/sh
echo "$AIGIT_TEST_COMMIT" >> '{}'
for file in a/file.txt b/file.txt
do
    if grep -q broken "$file"; then
        printf '{{"reason":"compiler-message","target":{{"name":"app"}},"message":{{"level":"error","message":"broken","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"%s","line_start":1,"column_start":1}}]}}}}\n' "$file"
        printf '{{"reason":"build-finished","success":false}}\n'
        exit 1
    fi
done
"#,
            runs.display()
        ),
    );
    lab.config("aigit-test.fastCmd", fast.to_str().unwrap());
    lab.config("aigit-test.cmd", "exit 127");
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);

    let work = lab.connect("author");
    let bad = lab.land_file(&work, "a/file.txt", "broken\n");
    let fast = lab.test_cmd(&["_fast"]);
    assert_eq!(fast.code, 0, "{fast:?}");
    let before = lab.test_status();
    let item = &before["failures"][0]["items"][0];
    assert_eq!(item["culprit"], bad, "{before}");
    assert_eq!(item["block"], "@all");
    let key = item["key"].as_str().unwrap();

    lab.write(&work, "a/file.txt", "ok\n");
    lab.write(&work, "b/file.txt", "broken\n");
    lab.git(&work, &["add", "-A"]);
    lab.git(&work, &["commit", "-qm", "detached candidate"]);
    let candidate = lab.git(&work, &["rev-parse", "HEAD"]);
    let judge = |request: Value| {
        lab.aigit_raw(
            &repo,
            &["test", "judge", "--json"],
            &[],
            Some(&request.to_string()),
        )
    };
    let request = json!({"version":1, "commit":candidate, "seen":bad, "base":bad, "block":"@all", "keys":[key, key]});
    let report = judge(request.clone());
    assert_eq!(report.code, 0, "{report:?}");
    assert_eq!(report.json["complete"], true);
    assert_eq!(report.json["reproduced"], json!([key]));
    assert_eq!(report.json["verdicts"][key], "unknown");
    assert_eq!(report.json["new"][0]["path"], "b/file.txt");
    assert_eq!(judge(request).json, report.json);
    assert_eq!(
        fs::read_to_string(&runs)
            .unwrap()
            .lines()
            .filter(|line| *line == candidate)
            .count(),
        1
    );
    let good = lab.git(&repo, &["rev-parse", &format!("{bad}^")]);
    let report = judge(
        json!({"version":1, "commit":good, "seen":bad, "base":candidate, "block":"@all", "keys":[key]}),
    );
    assert_eq!(report.json["verdicts"][key], "good", "{report:?}");
    assert_eq!(report.json["new"], json!([]));
    assert_eq!(lab.test_status()["failures"], before["failures"]);
    assert_eq!(lab.main(), bad);
    let bad_version = judge(
        json!({"version":2, "commit":good, "seen":bad, "base":good, "block":"@all", "keys":[key]}),
    );
    assert_eq!(bad_version.json["error"], "protocol", "{bad_version:?}");
    let old = judge(json!({"version":1, "commit":good, "block":"@all", "keys":[key]}));
    assert_ne!(old.code, 0, "{old:?}");
    for field in ["seen", "base", "commit"] {
        let mut input = json!({"version":1, "commit":good, "seen":bad, "base":good, "block":"@all", "keys":[key]});
        input[field] = json!("HEAD");
        assert_eq!(judge(input).json["error"], "bad_commit");
    }
    let report = judge(
        json!({"version":1, "commit":candidate, "seen":good, "base":candidate, "block":"@all", "keys":[key]}),
    );
    assert_eq!(report.json["reproduced"], json!([]));
    assert_eq!(report.json["new"], json!([]));
    assert_eq!(report.json["verdicts"][key], "unknown");
}

#[test]
fn calls_v1_subscribers_on_changed_failure_facts() {
    let lab = Lab::new("changed");
    lab.install_mock_agent();
    let runs = lab.root.join("subscriber.log");
    lab.write_exec(
        lab.root.join("bin").join("aigit-subscriber"),
        &format!("#!/bin/sh\n[ \"$#\" = 1 ] && [ \"$1\" = failures-changed ] || exit 1\necho changed >> '{}'\n", runs.display()),
    );
    lab.config("aigit-test.changed.subscriber", "v1");
    lab.config("aigit-test.cmd", "! grep -q broken a/file.txt");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(!runs.exists());
    let dir = lab.connect("author");
    lab.land_file(&dir, "a/file.txt", "broken\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    lab.wait_until("first failure notification", || runs.is_file());
    assert_eq!(lab.test_run(false)["passed"], false);
    lab.land_file(&dir, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.wait_until("clear notification", || {
        fs::read_to_string(&runs).is_ok_and(|log| log.lines().count() >= 2)
    });
    assert_eq!(fs::read_to_string(&runs).unwrap(), "changed\nchanged\n");
}

/// The checked-in settings run outside this checkout, including on earlier
/// commits that do not yet have the project's current helper scripts.
#[test]
fn repository_checks_have_a_global_compiler_and_require_the_windows_library() {
    let lab = Lab::new("repository-checks");
    let settings = aigit_test_kit::workspace_root().join(".aigit/config");
    let settings = settings.to_str().unwrap();
    let setting = |key: &str| lab.git(&lab.repo(), &["config", "--file", settings, "--get", key]);
    let global = setting("aigit-test.fastCmd");
    assert!(global.contains("--workspace"));
    let windows = setting("aigit-test.block.windows.cmd");
    let bin = lab.root.join("tools");
    fs::create_dir(&bin).unwrap();
    let libs = lab.root.join("target libraries");
    lab.write_exec(
        bin.join("rustc"),
        &format!("#!/bin/sh\necho '{}'\n", libs.display()),
    );
    lab.write_exec(bin.join("cargo"), "#!/bin/sh\nexit 0\n");
    let path = format!("PATH={}:{}", bin.display(), std::env::var("PATH").unwrap());
    lab.config("aigit-test.env", &path);
    lab.config("aigit-test.block.windows.cmd", &windows);
    let missing = lab.test_cmd(&["run", "--fresh", "--json"]);
    assert_eq!(missing.code, 2, "{missing:?}");
    assert_eq!(missing.json["units"][0]["state"], "not_run");
    assert_eq!(lab.test_status()["failures"], json!([]));
    fs::create_dir(&libs).unwrap();
    fs::write(libs.join("libstd-test.rlib"), []).unwrap();
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.write_exec(bin.join("cargo"), "#!/bin/sh\nexit 101\n");
    let broken = lab.test_cmd(&["run", "--fresh", "--json"]);
    assert_eq!(broken.code, 1, "{broken:?}");
}

#[test]
fn nextest_reuses_one_global_compile_for_lookup_and_precheck() {
    let lab = Lab::new("global-compile");
    let settings = aigit_test_kit::workspace_root().join(".aigit/config");
    let settings = settings.to_str().unwrap();
    let key = "aigit-test.block.nextest.useGlobalFast";
    let runs = lab.root.join("builds");
    lab.config(
        key,
        &lab.git(&lab.repo(), &["config", "--file", settings, "--get", key]),
    );
    lab.config("aigit-test.block.nextest.cmd", "true");
    lab.config(
        "aigit-test.fastCmd",
        &format!("echo run >> '{}'", runs.display()),
    );
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    let main = lab.main();
    for block in ["@all", "block:nextest"] {
        let result = lab.test_cmd(&["fast", "--commit", &main, "--block", block]);
        assert_eq!(result.code, 0, "{result:?}");
    }
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
}
