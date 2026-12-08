//! End-to-end tests for JUnit XML test-case tracking and "no-regression" (只进不退):
//! - pass -> fail lists specific failed tests in "please fix" and status;
//! - disappeared test sends non-todo note and raises expiring `tests_gone` alarm;
//! - skipped test triggers `tests_gone` and clears when restored;
//! - renamed test lists both removed and newly added tests together;
//! - broken or missing report falls back to exit code, reports reason, and preserves baseline;
//! - blocks without `report` configured behave strictly by exit code, and unrun blocks are skipped.

mod common;

use common::{AIGIT_TEST, Lab};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn norm(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn norm_str(s: &str) -> String {
    s.replace('\\', "/")
}

fn agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(AIGIT_TEST).parent().expect("bin dir");
        let exe = dir.join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .args(["build", "-q", "-p", "aigit-agent"])
                .status()
                .expect("spawn cargo build -p aigit-agent");
            assert!(status.success(), "cargo build -p aigit-agent failed");
        }
        exe
    })
}

fn install_real_agent(lab: &Lab) {
    let dst = lab
        .root
        .join("bin")
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(agent_bin(), &dst).is_err() {
        fs::copy(agent_bin(), &dst).unwrap();
    }
}

/// Shell script that copies `a/report.xml` to `reports/junit.xml` (if non-empty)
/// and exits with the code stored in `a/exit.txt` (default 0).
const COPY_REPORT_CMD: &str = "mkdir -p reports; \
    if [ -s a/report.xml ]; then cp a/report.xml reports/junit.xml; fi; \
    code=0; if [ -f a/exit.txt ]; then code=$(cat a/exit.txt); fi; exit $code";

fn setup_block_a_junit(lab: &Lab) {
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", COPY_REPORT_CMD],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.report", "reports/*.xml"],
    );
}

#[test]
fn test_pass_to_fail_lists_failed_tests_in_please_fix() {
    let lab = Lab::new("junit-pass-to-fail");
    lab.install_mock_agent();
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let pass_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="math">
  <testcase classname="math" name="test_add" file="a/add.rs"/>
  <testcase classname="math" name="test_sub" file="a/sub.rs"/>
</testsuite>"#;
    lab.write(&w1, "a/exit.txt", "0\n");
    lab.land_file(&w1, "a/report.xml", pass_xml);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Next landing breaks `math::test_sub` (with <failure>) while `math::test_add` still passes.
    let fail_xml = r#"<testsuite name="math">
  <testcase classname="math" name="test_add" file="a/add.rs"/>
  <testcase classname="math" name="test_sub" file="a/sub.rs">
    <failure message="assertion failed">1 != 2</failure>
  </testcase>
</testsuite>"#;
    lab.write(&w1, "a/exit.txt", "1\n");
    let culprit = lab.land_keep_change(&w1, "a/report.xml", fail_xml);

    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(
        r["units"][0]["failed_tests"],
        serde_json::json!(["math::test_sub"]),
        "{r}"
    );

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["culprit"]["commit"], culprit, "{st}");
    assert_eq!(
        st["failures"][0]["failed_tests"],
        serde_json::json!(["math::test_sub"]),
        "{st}"
    );

    let status_text = lab.test_cmd(&["status"]).out;
    assert!(status_text.contains("math::test_sub"), "{status_text}");

    let log = norm_str(&lab.agent_log());
    assert!(log.contains(&format!("cwd={}", norm(&w1))), "{log}");
    assert!(log.contains("--key aigit-test --todo"), "{log}");
    assert!(log.contains("math::test_sub"), "{log}");
    assert!(!log.contains("math::test_add"), "{log}");
    assert!(log.contains("a/sub.rs"), "{log}");
}

#[test]
fn test_disappeared_sends_note_raises_alarm_and_expires_after_gone_days() {
    let lab = Lab::new("junit-disappeared");
    install_real_agent(&lab);
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let baseline_xml = r#"<testsuite name="math">
  <testcase classname="math" name="test_add" file="a/add.rs"/>
  <testcase classname="math" name="test_sub" file="a/sub.rs"/>
</testsuite>"#;
    lab.write(&w1, "a/exit.txt", "0\n");
    lab.land_file(&w1, "a/report.xml", baseline_xml);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Landing removes `math::test_sub` while exiting 0.
    let reduced_xml = r#"<testsuite name="math">
  <testcase classname="math" name="test_add" file="a/add.rs"/>
</testsuite>"#;
    let c_gone = lab.land_keep_change(&w1, "a/report.xml", reduced_xml);
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");

    // `aigit test status` records a `tests_gone` alarm.
    let st = lab.test_status();
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "tests_gone");
    assert_eq!(alarms[0]["block"], "a");
    assert_eq!(alarms[0]["culprit_commit"], c_gone);
    assert_eq!(
        alarms[0]["gone_tests"],
        serde_json::json!(["math::test_sub"])
    );
    assert!(
        alarms[0]["text"]
            .as_str()
            .unwrap()
            .contains("math::test_sub"),
        "{st}"
    );

    // Real `aigit-agent` accepted the non-todo note attached to the relevant files (including JUnit `file`).
    let agent_st = lab.aigit_raw(&lab.repo(), &["agent", "status", "--json"], &[], None);
    assert_eq!(agent_st.code, 0, "{} {}", agent_st.out, agent_st.err);
    let w1_top = lab.git(&w1, &["rev-parse", "--show-toplevel"]);
    let words: Vec<&Value> = agent_st.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["dir"] == w1_top.as_str())
        .flat_map(|d| d["held"].as_array().unwrap().iter())
        .collect();
    assert_eq!(words.len(), 1, "{:?}", agent_st.json);
    assert_eq!(words[0]["todo"], false, "{:?}", words[0]);
    assert_eq!(words[0]["key"], "aigit-test-gone:a", "{:?}", words[0]);
    let note_text = words[0]["text"].as_str().unwrap();
    assert!(note_text.contains("math::test_sub"), "{note_text}");
    assert!(
        note_text.contains("是有意删的就不用管，不是就补回来"),
        "{note_text}"
    );
    let paths: Vec<&str> = words[0]["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(paths.contains(&"a/sub.rs"), "{paths:?}");
    assert!(paths.contains(&"a/report.xml"), "{paths:?}");

    // Another passing run with the same single test does NOT duplicate the alarm.
    lab.land_file(&w1, "a/file.txt", "touch\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["alarms"].as_array().unwrap().len(), 1);

    // Backdating `created_at` past `aigit-test.goneDays` makes the alarm expire automatically.
    let db_path = lab.test_state_dir().join("state.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let old_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        - 5 * 86400;
    conn.execute("UPDATE gone_alarms SET created_at = ?1", [old_ts])
        .unwrap();
    drop(conn);

    // Default goneDays is 14 -> 5 days old is still visible.
    assert_eq!(lab.test_status()["alarms"].as_array().unwrap().len(), 1);
    // Lower goneDays to 3 -> 5 days old automatically disappears without manual ack.
    lab.git(&lab.repo(), &["config", "aigit-test.goneDays", "3"]);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());
}

#[test]
fn test_skipped_triggers_tests_gone_and_restoring_clears_alarm() {
    let lab = Lab::new("junit-skipped");
    lab.install_mock_agent();
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let baseline = r#"<testsuite>
  <testcase classname="suite" name="t1"/>
  <testcase classname="suite" name="t2"/>
</testsuite>"#;
    lab.land_file(&w1, "a/report.xml", baseline);
    assert_eq!(lab.test_run(false)["passed"], true);

    let skipped_xml = r#"<testsuite>
  <testcase classname="suite" name="t1"/>
  <testcase classname="suite" name="t2"><skipped message="todo"/></testcase>
</testsuite>"#;
    let c_skip = lab.land_keep_change(&w1, "a/report.xml", skipped_xml);
    assert_eq!(lab.test_run(false)["passed"], true);

    let st = lab.test_status();
    assert_eq!(st["alarms"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["alarms"][0]["kind"], "tests_gone");
    assert_eq!(st["alarms"][0]["culprit_commit"], c_skip);
    assert_eq!(
        st["alarms"][0]["skipped_tests"],
        serde_json::json!(["suite::t2"])
    );

    let log = lab.agent_log();
    assert!(!log.contains("--todo"), "must be a non-todo note:\n{log}");
    assert!(log.contains("suite::t2"), "{log}");
    assert!(log.contains("是有意删的就不用管，不是就补回来"), "{log}");

    // Restoring `suite::t2` to pass clears the `tests_gone` alarm.
    lab.land_file(&w1, "a/report.xml", baseline);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());
}

#[test]
fn test_renamed_lists_both_removed_and_added_together() {
    let lab = Lab::new("junit-renamed");
    lab.install_mock_agent();
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let before = r#"<testsuite>
  <testcase classname="pkg" name="test_old" file="a/pkg.rs"/>
</testsuite>"#;
    lab.land_file(&w1, "a/report.xml", before);
    assert_eq!(lab.test_run(false)["passed"], true);

    let after = r#"<testsuite>
  <testcase classname="pkg" name="test_new" file="a/pkg.rs"/>
</testsuite>"#;
    lab.land_keep_change(&w1, "a/report.xml", after);
    assert_eq!(lab.test_run(false)["passed"], true);

    let st = lab.test_status();
    let alarm = &st["alarms"][0];
    assert_eq!(alarm["kind"], "tests_gone", "{st}");
    assert_eq!(alarm["gone_tests"], serde_json::json!(["pkg::test_old"]));
    assert_eq!(alarm["added_tests"], serde_json::json!(["pkg::test_new"]));
    let alarm_text = alarm["text"].as_str().unwrap();
    assert!(alarm_text.contains("pkg::test_old"), "{alarm_text}");
    assert!(alarm_text.contains("pkg::test_new"), "{alarm_text}");

    let log = lab.agent_log();
    assert!(!log.contains("--todo"), "{log}");
    assert!(log.contains("pkg::test_old"), "{log}");
    assert!(log.contains("pkg::test_new"), "{log}");
    assert!(log.contains("是有意删的就不用管，不是就补回来"), "{log}");
}

#[test]
fn broken_or_missing_report_falls_back_to_exit_code_and_preserves_baseline() {
    let lab = Lab::new("junit-broken");
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let good = r#"<testsuite>
  <testcase classname="s" name="t1"/>
  <testcase classname="s" name="t2"/>
</testsuite>"#;
    lab.write(&w1, "a/exit.txt", "0\n");
    lab.land_file(&w1, "a/report.xml", good);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    // Malformed XML with exit 0 -> passes by exit code, records `report_error` alarm,
    // does NOT emit false `tests_gone`!
    lab.land_file(&w1, "a/report.xml", "<testsuite><testcase name=\"broken\"");
    let r_bad = lab.test_run(false);
    assert_eq!(r_bad["passed"], true, "{r_bad}");
    assert!(
        r_bad["units"][0]["report_error"]
            .as_str()
            .is_some_and(|s| s.contains("解析测试报告")),
        "{r_bad}"
    );
    let st_bad = lab.test_status();
    let alarms = st_bad["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st_bad}");
    assert_eq!(alarms[0]["kind"], "report_error", "{st_bad}");
    assert!(alarms[0]["text"].as_str().unwrap().contains("按退出码判断"));

    // Empty report file (nothing copied to `reports/junit.xml`) + exit 1 ->
    // stale `reports/junit.xml` must have been cleaned before the run, so missing report is
    // reported AND block fails by exit code.
    lab.write(&w1, "a/exit.txt", "1\n");
    lab.land_file(&w1, "a/report.xml", "");
    let r_miss = lab.test_run(false);
    assert_eq!(r_miss["passed"], false, "{r_miss}");
    assert!(
        r_miss["units"][0]["report_error"]
            .as_str()
            .is_some_and(|s| s.contains("找不到匹配的测试报告")),
        "{r_miss}"
    );

    // Valid report returns with `s::t2` missing -> `report_error` clears, and preserved
    // baseline still catches `s::t2` disappearing!
    lab.write(&w1, "a/exit.txt", "0\n");
    lab.land_file(
        &w1,
        "a/report.xml",
        r#"<testsuite><testcase classname="s" name="t1"/></testsuite>"#,
    );
    let r_ok = lab.test_run(false);
    assert_eq!(r_ok["passed"], true, "{r_ok}");
    assert!(r_ok["units"][0]["report_error"].is_null(), "{r_ok}");

    let st_ok = lab.test_status();
    let alarms = st_ok["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st_ok}");
    assert_eq!(alarms[0]["kind"], "tests_gone", "{st_ok}");
    assert_eq!(alarms[0]["gone_tests"], serde_json::json!(["s::t2"]));
}

#[test]
fn unconfigured_report_uses_exit_code_only_and_unrun_blocks_are_not_compared() {
    let lab = Lab::new("junit-unconfigured-and-part");
    setup_block_a_junit(&lab);
    // Block `b` has NO `report` configured at all.
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            "if grep -q bad b/file.txt; then echo 'b bad' >&2; exit 1; fi",
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);

    let w1 = lab.connect("w1");
    lab.land_file(
        &w1,
        "a/report.xml",
        r#"<testsuite><testcase classname="a" name="t1"/></testsuite>"#,
    );
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    // Change only `b/`: block `a` does not run and is not compared; block `b` passes by exit code.
    lab.land_file(&w1, "b/file.txt", "ok-2\n");
    let r_b_ok = lab.test_run(false);
    assert_eq!(r_b_ok["passed"], true, "{r_b_ok}");
    assert_eq!(r_b_ok["units"].as_array().unwrap().len(), 1);
    assert_eq!(r_b_ok["units"][0]["block"], "b");
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    // Break `b/`: fails cleanly by exit code, no report_error.
    lab.land_file(&w1, "b/file.txt", "bad\n");
    let r_b_fail = lab.test_run(false);
    assert_eq!(r_b_fail["passed"], false, "{r_b_fail}");
    assert!(r_b_fail["units"][0]["report_error"].is_null());
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());

    // Also verify top-level `aigit-test.report` with `aigit-test.cmd`.
    let lab2 = Lab::new("junit-top-level-report");
    lab2.git(&lab2.repo(), &["config", "aigit-test.cmd", COPY_REPORT_CMD]);
    lab2.git(
        &lab2.repo(),
        &["config", "aigit-test.report", "reports/junit.xml"],
    );
    let w2 = lab2.connect("w2");
    lab2.land_file(
        &w2,
        "a/report.xml",
        r#"<testsuite><testcase name="t1"/><testcase name="t2"/></testsuite>"#,
    );
    assert_eq!(lab2.test_run(false)["passed"], true);
    lab2.land_file(
        &w2,
        "a/report.xml",
        r#"<testsuite><testcase name="t1"/></testsuite>"#,
    );
    assert_eq!(lab2.test_run(false)["passed"], true);
    let st2 = lab2.test_status();
    assert_eq!(st2["alarms"][0]["kind"], "tests_gone", "{st2}");
    assert_eq!(st2["alarms"][0]["block"], "all");
    assert_eq!(st2["alarms"][0]["gone_tests"], serde_json::json!(["t2"]));
}

#[test]
fn deleting_failing_test_and_batched_landings_and_cached_revert_still_catch_tests_gone() {
    // 1) Breaking a test and then "fixing" by deleting it still triggers `tests_gone`.
    let lab = Lab::new("junit-delete-failing");
    lab.install_mock_agent();
    setup_block_a_junit(&lab);

    let w1 = lab.connect("w1");
    let both = r#"<testsuite>
  <testcase classname="s" name="t1"/>
  <testcase classname="s" name="t2"/>
</testsuite>"#;
    let err_t2 = r#"<testsuite>
  <testcase classname="s" name="t1"/>
  <testcase classname="s" name="t2"><error type="Panic">boom</error></testcase>
</testsuite>"#;
    let only_t1 = r#"<testsuite>
  <testcase classname="s" name="t1"/>
</testsuite>"#;

    lab.write(&w1, "a/exit.txt", "0\n");
    lab.land_file(&w1, "a/report.xml", both);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Note: command exits 0, yet JUnit <error> still marks the run as failed!
    lab.land_keep_change(&w1, "a/report.xml", err_t2);
    let r_err = lab.test_run(false);
    assert_eq!(r_err["passed"], false, "{r_err}");
    assert_eq!(
        r_err["units"][0]["failed_tests"],
        serde_json::json!(["s::t2"])
    );

    // Author "fixes" failure by deleting `s::t2` -> failure clears, `tests_gone` fires!
    let c_del = lab.land_keep_change(&w1, "a/report.xml", only_t1);
    let r_del = lab.test_run(false);
    assert_eq!(r_del["passed"], true, "{r_del}");
    let st = lab.test_status();
    assert!(st["failures"].as_array().unwrap().is_empty(), "{st}");
    assert_eq!(st["alarms"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["alarms"][0]["kind"], "tests_gone");
    assert_eq!(st["alarms"][0]["culprit_commit"], c_del);
    assert_eq!(st["alarms"][0]["gone_tests"], serde_json::json!(["s::t2"]));

    // 2) Batched landings: w1 deletes `s::t1`, w2 edits unrelated file in `a/`.
    //    `tests_gone` must attribute culprit to w1's commit, not w2's!
    let lab2 = Lab::new("junit-batch-culprit");
    lab2.install_mock_agent();
    setup_block_a_junit(&lab2);
    let wa = lab2.connect("wa");
    let wb = lab2.connect("wb");
    lab2.land_file(&wa, "a/report.xml", both);
    assert_eq!(lab2.test_run(false)["passed"], true);

    let c1 = lab2.land_keep_change(&wa, "a/report.xml", only_t1);
    let _c2 = lab2.land_keep_change(&wb, "a/other.txt", "unrelated\n");
    assert_eq!(lab2.test_run(false)["passed"], true);

    let st2 = lab2.test_status();
    assert_eq!(st2["alarms"][0]["kind"], "tests_gone", "{st2}");
    assert_eq!(st2["alarms"][0]["culprit_commit"], c1, "{st2}");
    let log2 = norm_str(&lab2.agent_log());
    assert!(log2.contains(&format!("cwd={}", norm(&wa))), "{log2}");
    assert!(!log2.contains(&format!("cwd={}", norm(&wb))), "{log2}");

    // 3) Cached revert: C0 has [t1, t2], C1 adds t3, C2 reverts back to C0 (cache hit!)
    //    -> `s::t3` disappearing is STILL detected via cached test cases!
    let lab3 = Lab::new("junit-cached-revert");
    setup_block_a_junit(&lab3);
    let wc = lab3.connect("wc");
    let three = r#"<testsuite>
  <testcase classname="s" name="t1"/>
  <testcase classname="s" name="t2"/>
  <testcase classname="s" name="t3"/>
</testsuite>"#;
    lab3.land_file(&wc, "a/report.xml", both);
    assert_eq!(lab3.test_run(false)["passed"], true);
    lab3.land_file(&wc, "a/report.xml", three);
    assert_eq!(lab3.test_run(false)["passed"], true);
    lab3.land_file(&wc, "a/report.xml", both);
    let r_cached = lab3.test_run(false);
    assert_eq!(r_cached["passed"], true, "{r_cached}");
    assert_eq!(r_cached["units"][0]["cached"], true, "{r_cached}");
    let st3 = lab3.test_status();
    assert_eq!(st3["alarms"][0]["kind"], "tests_gone", "{st3}");
    assert_eq!(st3["alarms"][0]["gone_tests"], serde_json::json!(["s::t3"]));
}
