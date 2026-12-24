//! Integration tests for `aigit-test.ignore` and `aigit-test.block.<name>.merge`.

mod common;

use common::Lab;
use std::fs;

fn setup_two_blocks(lab: &Lab, log_s: &str, cmd_a: &str, cmd_b: &str) {
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.cmd",
            &format!("echo all >> '{log_s}'"),
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", cmd_b]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);
}

#[test]
fn ignore_skips_unmatched_docs_but_respects_global_and_block_paths() {
    let lab = Lab::new("ignore-paths");
    let log = lab.root.join("runs.log");
    let log_s = log.display().to_string();
    let repo = lab.repo();

    setup_two_blocks(
        &lab,
        &log_s,
        &format!("echo block-a >> '{log_s}'"),
        &format!("echo block-b >> '{log_s}'"),
    );
    lab.git(&repo, &["config", "--add", "aigit-test.ignore", "docs/**"]);
    lab.git(
        &repo,
        &["config", "--add", "aigit-test.ignore", "worklog/**"],
    );
    lab.git(
        &repo,
        &["config", "--add", "aigit-test.global", "docs/contract.md"],
    );
    lab.git(
        &repo,
        &[
            "config",
            "--add",
            "aigit-test.block.a.paths",
            "docs/a-usage.md",
        ],
    );

    // Baseline round.
    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&log, "").unwrap();

    let w = lab.connect("w1");

    // Changing only ignored files runs nothing.
    lab.land_file(&w, "docs/notes.md", "plain note\n");
    lab.land_file(&w, "worklog/day1.md", "log\n");
    let r_ignored = lab.test_run(false);
    assert_eq!(r_ignored["passed"], true, "{r_ignored}");
    assert_eq!(
        r_ignored["units"].as_array().unwrap().len(),
        0,
        "{r_ignored}"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "");

    // Ignored path explicitly listed in a block's `paths` still runs that block.
    lab.land_file(&w, "docs/a-usage.md", "usage v1\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "block-a\n");
    fs::write(&log, "").unwrap();

    // Ignored path explicitly listed in `global` still runs the full suite.
    lab.land_file(&w, "docs/contract.md", "contract v1\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "all\n");
    fs::write(&log, "").unwrap();

    // Unmatched, non-ignored file still falls back to the full suite.
    lab.land_file(&w, "other.txt", "code\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(fs::read_to_string(&log).unwrap(), "all\n");
}

#[test]
fn merge_combines_passing_blocks_and_falls_back_on_failure() {
    let lab = Lab::new("merge-blocks");
    let log = lab.root.join("merge.log");
    let runner = lab.root.join("fake-runner.sh");
    let log_s = log.display().to_string();
    let runner_s = runner.display().to_string();

    // Fake runner: logs full argv, fails if any requested target contains "fail".
    fs::write(
        &runner,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log_s}'\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    a) test ! -f a/fail ;; \n    b) test ! -f b/fail ;; \n  esac || exit 1\ndone\nexit 0\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.readSet", "false"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!("{runner_s} run a"),
        ],
    );
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.merge",
            &format!("{runner_s} run"),
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.b.cmd",
            &format!("{runner_s} run b"),
        ],
    );
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.b.merge",
            &format!("{runner_s} run"),
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);

    // Initial run executes both blocks in a single merged call!
    let r0 = lab.test_run(false);
    assert_eq!(r0["passed"], true, "{r0}");
    let lines0 = fs::read_to_string(&log).unwrap();
    assert_eq!(lines0, "run a b\n", "expected single merged invocation");
    fs::write(&log, "").unwrap();

    // Break only block `b`, touch `a` as well so both run together.
    let w = lab.connect("w1");
    lab.land_file(&w, "a/ok.txt", "ok\n");
    lab.land_file(&w, "b/fail", "boom\n");
    let r1 = lab.test_run(false);
    assert_eq!(r1["passed"], false, "{r1}");

    // Merged run fails, then falls back to individual `a` (pass) and `b` (fail).
    let lines1 = fs::read_to_string(&log).unwrap();
    assert!(
        lines1.starts_with("run a b\nrun a\nrun b\n"),
        "expected merged call followed by individual fallback, got:\n{lines1}"
    );
    let st = lab.test_status();
    assert_eq!(st["failures"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["failures"][0]["block"], "b", "{st}");
}

#[test]
fn merge_rejects_mismatched_prefix_and_shell_operators() {
    let lab = Lab::new("merge-invalid");
    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.block.a.cmd", "pytest tests/a"],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.merge", "cargo test"]);
    let bad_prefix = lab.test_cmd(&["run", "--json"]);
    assert_eq!(bad_prefix.code, 2, "{}", bad_prefix.out);
    assert_eq!(bad_prefix.json["ok"], false, "{}", bad_prefix.out);
    assert_eq!(bad_prefix.json["error"], "config", "{}", bad_prefix.out);

    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            "cargo test -p a && echo ok",
        ],
    );
    let bad_shell = lab.test_cmd(&["run", "--json"]);
    assert_eq!(bad_shell.code, 2, "{}", bad_shell.out);
    assert_eq!(bad_shell.json["ok"], false, "{}", bad_shell.out);
    assert_eq!(bad_shell.json["error"], "config", "{}", bad_shell.out);
}
