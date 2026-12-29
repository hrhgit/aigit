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
