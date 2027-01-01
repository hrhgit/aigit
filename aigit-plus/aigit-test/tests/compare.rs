use crate::common::Lab;
use serde_json::Value;
use std::fs;

#[test]
fn same_inputs_only_predict_pass_and_the_test_still_runs() {
    let mut lab = Lab::new("compare-exec");
    let repo = lab.repo();
    let input = repo.join("known");
    let script = "echo ran >> visits; test ! -f hidden || exit 7";
    let args = [
        "compare",
        "--json",
        "--baseline",
        "baseline.json",
        "--input",
        "known",
        "--",
        "sh",
        "-c",
        script,
    ];

    assert_eq!(
        lab.test_cmd(&args).json["comparison"]["status"],
        "no_baseline"
    );
    let same = lab.test_cmd(&args);
    assert_eq!(same.json["comparison"]["command_candidate"], true);
    assert_eq!(same.json["comparison"]["command_mismatch"], false);
    assert!(same.json["comparison"]["candidate_run_ms"].is_number());

    fs::write(repo.join("hidden"), "").unwrap();
    let missed = lab.test_cmd(&args);
    assert_eq!(missed.code, 7, "{missed:?}");
    assert_eq!(missed.json["comparison"]["command_mismatch"], true);
    assert!(missed.json["comparison"]["candidate_run_ms"].is_null());
    assert_eq!(
        lab.test_cmd(&args).json["comparison"]["status"],
        "baseline_failed"
    );

    fs::remove_file(repo.join("hidden")).unwrap();
    fs::write(input, "").unwrap();
    assert_eq!(
        lab.test_cmd(&args).json["comparison"]["status"],
        "inputs_changed"
    );
    lab.env
        .push(("AIGIT_COMPARE_TEST_SETTING".into(), "new".into()));
    assert_eq!(
        lab.test_cmd(&args).json["comparison"]["status"],
        "inputs_changed"
    );
    assert_eq!(
        fs::read_to_string(repo.join("visits"))
            .unwrap()
            .lines()
            .count(),
        6
    );
    assert!(lab.test_status()["last_tested"].is_null());
}

#[test]
fn compares_each_junit_case_and_does_not_read_a_report_left_from_before() {
    let lab = Lab::new("compare-report");
    let repo = lab.repo();
    let report = repo.join("report.xml");
    let fixture = repo.join("fixture");
    let passed = r#"<testsuite><testcase classname="bin" name="one"/><testcase classname="bin" name="two"/></testsuite>"#;
    let changed = r#"<testsuite><testcase classname="bin" name="one"><failure/></testcase><testcase classname="bin" name="three"/></testsuite>"#;
    fs::write(&fixture, passed).unwrap();
    let args = [
        "compare",
        "--json",
        "--baseline",
        "baseline.json",
        "--report",
        "report.xml",
        "--",
        "sh",
        "-c",
        "cp fixture report.xml",
    ];

    assert_eq!(
        lab.test_cmd(&args).json["comparison"]["status"],
        "no_baseline"
    );
    let stale = lab.test_cmd(&args);
    assert_eq!(stale.code, 0);
    assert_eq!(stale.json["comparison"]["status"], "unavailable");
    assert_eq!(stale.json["comparison"]["command_candidate"], false);
    fs::remove_file(&report).unwrap();
    fs::write(&fixture, changed).unwrap();

    let out = lab.test_cmd(&args);
    let observation = &out.json["comparison"];
    assert_eq!(out.code, 0);
    assert_eq!(observation["command_mismatch"], false);
    assert_eq!(observation["case_mismatches"], 2);
    assert_eq!(observation["new_cases"], 1);
    assert_eq!(observation["cases"][0]["actual"], "fail");
    assert_eq!(observation["cases"][1]["actual"], "missing");
    assert_eq!(observation["candidate_run_ms"], Value::Null);

    fs::remove_file(report).unwrap();
    let again = lab.test_cmd(&args);
    assert_eq!(again.json["comparison"]["command_candidate"], false);
    assert_eq!(again.json["comparison"]["case_mismatches"], 0);
    assert_eq!(again.json["comparison"]["new_cases"], 0);
    assert_eq!(again.json["comparison"]["cases"][0]["name"], "three");
}

#[test]
fn named_block_hashes_working_files_using_existing_paths_and_globals() {
    let lab = Lab::new("compare-block");
    let repo = lab.repo();
    lab.config("aigit-test.block.unit.cmd", "true");
    lab.config("aigit-test.block.unit.paths", "a/**");
    lab.config("aigit-test.global", "global.cfg");
    let status = || {
        lab.test_cmd(&[
            "compare",
            "--json",
            "--baseline",
            "baseline.json",
            "--block",
            "unit",
            "--",
            "sh",
            "-c",
            "true",
        ])
        .json["comparison"]["status"]
            .clone()
    };
    assert_eq!(status(), "no_baseline");
    fs::write(repo.join("b/file.txt"), "outside the block").unwrap();
    assert_eq!(status(), "compared");
    fs::write(repo.join("a/file.txt"), "uncommitted block edit").unwrap();
    assert_eq!(status(), "inputs_changed");
    fs::write(repo.join("global.cfg"), "uncommitted global edit").unwrap();
    assert_eq!(status(), "inputs_changed");

    lab.config("aigit-test.autoBlocks", "true");
    lab.config("aigit-test.graphCheck", "false");
    let db = aigit_test::state::StateDb::open(&lab.test_state_dir()).unwrap();
    db.add_reads(
        "block:unit",
        &aigit_test::readset::Touched {
            seen: ["b/file.txt".into()].into(),
            missing: ["b/optional".into()].into(),
        },
    )
    .unwrap();
    assert_eq!(status(), "inputs_changed");
    assert_eq!(status(), "compared");
    fs::write(repo.join("b/file.txt"), "read input changed").unwrap();
    assert_eq!(status(), "inputs_changed");
    fs::write(repo.join("b/optional"), "looked for earlier").unwrap();
    assert_eq!(status(), "inputs_changed");
}

#[test]
fn shadow_records_count_repeats_unless_switched_off() {
    let lab = Lab::new("shadow-exec");
    let repo = lab.repo();
    fs::create_dir_all(repo.join("app/src")).unwrap();
    fs::write(repo.join("app/Cargo.toml"), "").unwrap();
    fs::write(repo.join("app/src/lib.rs"), "one").unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    let outside = lab.root.join("outside");
    let script = format!("test ! -f '{}'", outside.display());
    let args = ["sh", "-c", script.as_str()];
    let report = || lab.test_cmd(&["repeats", "--json"]).json;

    // 默认开着，关掉就不记。
    lab.git(&repo, &["config", "aigit-test.shadow", "false"]);
    assert_eq!(lab.aigit_run(&[], &args).code, 0);
    assert_eq!(report()["runs"], 0);
    lab.git(&repo, &["config", "--unset", "aigit-test.shadow"]);

    assert_eq!(lab.aigit_run(&[], &args).code, 0);
    assert_eq!(lab.aigit_run(&[], &args).code, 0);
    fs::write(repo.join("docs/new.md"), "text").unwrap();
    assert_eq!(lab.aigit_run(&[], &args).code, 0);
    fs::write(repo.join("app/src/lib.rs"), "two").unwrap();
    assert_eq!(lab.aigit_run(&[], &args).code, 0);
    let seen = report();
    assert_eq!(seen["runs"], 4, "{seen}");
    assert_eq!(seen["same"]["runs"], 1, "{seen}");
    assert_eq!(seen["outside_packages"]["runs"], 1, "{seen}");
    assert_eq!(seen["mismatches"].as_array().unwrap().len(), 0, "{seen}");

    // Depends on something the record cannot see.
    fs::write(&outside, "").unwrap();
    assert_eq!(lab.aigit_run(&[], &args).code, 1);
    let seen = report();
    assert_eq!(seen["same"]["wrong"], 1, "{seen}");
    assert_eq!(seen["mismatches"].as_array().unwrap().len(), 1, "{seen}");

    // A command that edits its own input says nothing about either state.
    let edits = ["sh", "-c", "echo x >> app/src/lib.rs"];
    assert_eq!(lab.aigit_run(&[], &edits).code, 0);
    assert_eq!(report()["moved"], 1);
}
