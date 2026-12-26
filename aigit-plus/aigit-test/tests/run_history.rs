//! Tests for `run_history` metrics (duration, CPU time, outcomes, cache hits, merged runs).

mod common;

use common::Lab;
use std::fs;

type HistoryRow = (String, String, i64, String, i64, Option<i64>, Option<i64>);

fn read_history(lab: &Lab) -> Vec<HistoryRow> {
    let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT block_key, phase, merged, outcome, duration_ms, cpu_user_ms, cpu_sys_ms
             FROM run_history ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[test]
fn records_pass_fail_merged_and_cached_metrics_in_state_db() {
    let lab = Lab::new("run-history");
    let runner = lab.root.join("runner.sh");
    let runner_s = runner.display().to_string();
    fs::write(
        &runner,
        "#!/bin/sh\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    a) test ! -f a/fail ;;\n    b) test ! -f b/fail ;;\n  esac || exit 1\ndone\nexit 0\n",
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

    // Initial merged pass.
    assert_eq!(lab.test_run(false)["passed"], true);
    let h1 = read_history(&lab);
    assert_eq!(h1.len(), 1, "{h1:?}");
    assert_eq!(h1[0].0, "merged:a,b");
    assert_eq!(h1[0].2, 1);
    assert_eq!(h1[0].3, "pass");
    assert!(h1[0].4 >= 0);
    #[cfg(unix)]
    assert!(h1[0].5.is_some() && h1[0].6.is_some(), "{h1:?}");

    // Break `b` while touching `a` -> merged fail, individual `a` pass and `b` fail.
    let w = lab.connect("w1");
    lab.land_file(&w, "a/ok.txt", "1\n");
    lab.land_file(&w, "b/fail", "boom\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let h2 = read_history(&lab);
    assert!(
        h2.iter()
            .any(|r| r.0 == "merged:a,b" && r.2 == 1 && r.3 == "fail"),
        "{h2:?}"
    );
    assert!(
        h2.iter()
            .any(|r| r.0 == "block:a" && r.2 == 0 && r.3 == "pass"),
        "{h2:?}"
    );
    assert!(
        h2.iter()
            .any(|r| r.0 == "block:b" && r.2 == 0 && r.3 == "fail"),
        "{h2:?}"
    );
}

#[test]
fn records_cached_hit_and_timeout_in_state_db() {
    let lab = Lab::new("run-history-cache-timeout");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.readSet", "false"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "exit 0"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);

    let w = lab.connect("w1");
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.land_file(&w, "a/f.txt", "v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.land_file(&w, "a/f.txt", "v3\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    lab.land_file(&w, "a/f.txt", "v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    let h = read_history(&lab);
    assert!(
        h.iter()
            .any(|r| r.0 == "block:a" && r.3 == "cached" && r.4 == 0 && r.5.is_none()),
        "{h:?}"
    );

    lab.git(&repo, &["config", "aigit-test.timeout", "1"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "sleep 5"]);
    lab.land_file(&w, "a/f.txt", "v4\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let h_to = read_history(&lab);
    assert!(
        h_to.iter()
            .any(|r| r.0 == "block:a" && r.3 == "timeout" && r.4 >= 500),
        "{h_to:?}"
    );
}
