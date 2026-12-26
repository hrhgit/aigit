//! End-to-end tests for atomic round commits, error recovery, unrun `part`
//! held retries, `@all` deduplication reporting, and `tests_gone` `--clear`:
//! - review #20: pruned blocks and partial failures before `run_units` error
//! - review #21: `part` mode retrying `held` on both rerun and unrun blocks
//! - arch #18: durable `pending_tells` crash recovery and `@all` summary state
//! - arch #20: `tests_gone` notes cleared on restore, expiry, and block delete

mod common;

use common::{Lab, agent_bin};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn install_real_agent(lab: &Lab) {
    let dst = lab
        .root
        .join("bin")
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(agent_bin(), &dst).is_err() {
        fs::copy(agent_bin(), &dst).unwrap();
    }
}

fn agent_words(lab: &Lab, dir: &Path, key: &str) -> Vec<Value> {
    let st = lab.aigit_raw(&lab.repo(), &["agent", "status", "--json"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    let top = lab.git(dir, &["rev-parse", "--show-toplevel"]);
    st.json["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["dir"] == top.as_str())
        .flat_map(|d| d["held"].as_array().cloned().unwrap_or_default())
        .filter(|w| match key {
            "aigit-test" => w["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("aigit-test:")),
            _ => w["key"] == key,
        })
        .collect()
}

const COPY_REPORT_A: &str = "mkdir -p reports; \
    if [ -s a/report.xml ]; then cp a/report.xml reports/a.xml; fi";
const COPY_REPORT_B: &str = "mkdir -p reports; \
    if [ -s b/report.xml ]; then cp b/report.xml reports/b.xml; fi";

#[test]
fn pruned_block_survives_run_units_error_and_clears_tell_on_next_success() {
    let lab = Lab::new("pruned-err-clear");
    install_real_agent(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "exit 0"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.old.cmd",
            "if grep -q bad b/file.txt; then echo oldfail >&2; exit 1; fi",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.old.paths", "b/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    let m1 = lab.land_keep_change(&w1, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(agent_words(&lab, &w1, "aigit-test").len(), 1);

    // Remove `block.old` AND break `aigit-test.dir` so `run_units` errors on `m2`.
    lab.git(
        &repo,
        &["config", "--remove-section", "aigit-test.block.old"],
    );
    let blocker = lab.root.join("not-a-dir");
    fs::write(&blocker, "block").unwrap();
    lab.git(
        &repo,
        &["config", "aigit-test.dir", blocker.to_str().unwrap()],
    );
    lab.land_file(&w1, "a/file.txt", "v2\n");
    let errored = lab.test_cmd(&["run", "--json"]);
    assert_eq!(errored.code, 2, "{} {}", errored.out, errored.err);

    // `--checking` was released (not stuck 30m) and `m1` remains anchored.
    let mid = agent_words(&lab, &w1, "aigit-test");
    assert_eq!(mid.len(), 1, "{mid:?}");
    assert!(mid[0]["checking"].is_null(), "{mid:?}");
    assert_eq!(mid[0]["main"], m1.as_str(), "{mid:?}");

    // Fix `aigit-test.dir`: next run succeeds, prunes `block.old`, and sends `--clear`!
    lab.git(&repo, &["config", "--unset", "aigit-test.dir"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(
        agent_words(&lab, &w1, "aigit-test").is_empty(),
        "pruned block todo must be cleared after recovery"
    );
}

#[test]
fn partial_pass_before_run_units_error_does_not_tear_db_or_confirm_stale_tell() {
    let lab = Lab::new("partial-err-no-tear");
    install_real_agent(&lab);
    let repo = lab.repo();
    let poison = lab.root.join("poison-lock");
    let cmd_a = format!(
        "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi; \
         if [ -f '{}' ]; then mkdir -p .git/index.lock; fi",
        poison.display()
    );
    let cmd_b = "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi";
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", cmd_b]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Break both block `a` and block `b` from w1 -> independent tells on m1.
    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    lab.write(&w1, "a/file.txt", "bad\n");
    let m1 = lab.land_keep_change(&w1, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    let words = agent_words(&lab, &w1, "aigit-test");
    assert_eq!(words.len(), 2, "{words:?}");
    for (block, other) in [("a", "b"), ("b", "a")] {
        let key = format!("aigit-test:block:{block}:{m1}");
        let word = words.iter().find(|w| w["key"] == key).unwrap();
        assert_eq!(
            word["paths"],
            serde_json::json!([format!("{block}/file.txt")])
        );
        let text = word["text"].as_str().unwrap();
        assert!(text.contains(&format!("{block}fail")), "{word}");
        assert!(!text.contains(&format!("{other}fail")), "{word}");
    }
    let status = lab.test_status();
    assert_eq!(
        status["notifications"].as_array().unwrap().len(),
        2,
        "{status}"
    );

    // Fix `a` with fresh content (not cached) while keeping `b` broken, and poison
    // `.git/index.lock` as a directory right after `a` passes so `checkout_into` for `b` fails.
    fs::write(&poison, "1").unwrap();
    lab.write(&w1, "a/file.txt", "ok-v2\n");
    let m2 = lab.land_keep_change(&w1, "b/file.txt", "still bad\n");
    let errored = lab.test_cmd(&["run", "--json"]);
    assert_eq!(errored.code, 2, "{} {}", errored.out, errored.err);

    // Round rolled back completely: DB still has `last_tested == m1` and both `a` and `b` failing.
    let st_err = lab.test_status();
    assert_eq!(st_err["last_tested"], m1, "{st_err}");
    assert_eq!(st_err["failures"].as_array().unwrap().len(), 2, "{st_err}");
    let words_err = agent_words(&lab, &w1, "aigit-test");
    assert_eq!(words_err.len(), 2);
    for word in words_err {
        assert!(word["checking"].is_null(), "{word}");
        assert_eq!(word["main"], m1.as_str(), "{word}");
    }

    // Remove poison and re-run on `m2`: `a` passes, `b` stays failing, and agent tell
    // is cleanly rewritten to ONLY mention `b` (no stale `a` text)!
    fs::remove_file(&poison).unwrap();
    let _ = fs::remove_dir_all(lab.test_state_dir().join("work/.git/index.lock"));
    assert_eq!(lab.test_run(false)["passed"], false);
    let words_ok = agent_words(&lab, &w1, "aigit-test");
    assert_eq!(words_ok.len(), 1, "{words_ok:?}");
    assert_eq!(words_ok[0]["key"], format!("aigit-test:block:b:{m1}"));
    let notifications = lab.test_status()["notifications"].clone();
    assert_eq!(notifications.as_array().unwrap().len(), 1);
    assert_eq!(notifications[0]["key"], words_ok[0]["key"]);
    assert_eq!(notifications[0]["main"], m2);
    assert_eq!(words_ok[0]["main"], m2.as_str(), "{words_ok:?}");
    let text = words_ok[0]["text"].as_str().unwrap_or("");
    assert!(text.contains("bfail"), "{text}");
    assert!(!text.contains("afail"), "stale block a text leaked: {text}");
}

#[test]
fn part_mode_retries_held_failure_on_unrun_and_rerun_blocks() {
    let lab = Lab::new("retry-held-part");
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.b.cmd",
            "if grep -q bad b/file.txt; then echo bfail >&2; exit 1; fi",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // No `aigit-agent` yet: break `a` from w1 -> held with `no_agent`.
    let w1 = lab.connect("w1");
    lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(lab.test_status()["held"][0]["reason"], "no_agent");

    // Install agent, then land ONLY in `b/**` (block `a` is NOT run in `part` mode!):
    // unrun failing block `a` must still retry its held delivery!
    lab.install_mock_agent();
    let w2 = lab.connect("w2");
    lab.land_file(&w2, "b/file.txt", "ok-2\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"].as_array().unwrap().len(), 1);
    assert_eq!(r["units"][0]["block"], "b");
    assert!(
        lab.test_status()["held"].as_array().unwrap().is_empty(),
        "unrun failing block must flush held failure once agent is available"
    );
    let log = lab.agent_log().replace('\\', "/");
    let w1_s = w1.to_string_lossy().replace('\\', "/");
    assert!(log.contains(&format!("cwd={w1_s}")), "{log}");
    assert!(log.contains("afail"), "{log}");

    // Also verify rerun case: remove agent, break `b` from w2 -> held, reinstall agent,
    // touch `b/` again -> rerun block `b` retries and delivers!
    fs::remove_file(lab.root.join("bin/aigit-agent")).unwrap();
    lab.land_keep_change(&w2, "b/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let pending = lab.test_status();
    assert_eq!(pending["held"][0]["block"], "b");
    assert_eq!(
        pending["notifications"],
        serde_json::json!([]),
        "new main not confirmed"
    );
    lab.install_mock_agent();
    lab.land_file(&w2, "b/file.txt", "still bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(lab.test_status()["held"].as_array().unwrap().is_empty());
    assert!(lab.agent_log().contains("bfail"));
}

#[test]
fn pending_clear_survives_crash_and_flushes_on_same_commit() {
    let lab = Lab::new("pending-crash");
    install_real_agent(&lab);
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            "if grep -q bad a/file.txt; then echo broke >&2; exit 1; fi",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    let m1 = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(agent_words(&lab, &w1, "aigit-test").len(), 1);

    // Simulate a crash right after `commit_round` committed `block:a = ok` and
    // `pending_tells` for `w1`, before `flush_pending_tells` could send `--clear`.
    let w1_top = lab.git(&w1, &["rev-parse", "--show-toplevel"]);
    let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    conn.execute(
        "UPDATE block_state SET state='ok', told_dir=NULL WHERE block_key='block:a'",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO pending_tells(target_dir, tell_key, action, main_commit, new_blocks, payload)
         VALUES(?1, ?3, 'clear', ?2, '[]', NULL)",
        rusqlite::params![w1_top, m1, format!("aigit-test:block:a:{m1}")],
    )
    .unwrap();
    drop(conn);

    // Running on the exact same commit immediately flushes the pending `--clear`!
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(
        agent_words(&lab, &w1, "aigit-test").is_empty(),
        "pending clear from crashed round must flush on next run"
    );
}

#[test]
fn all_dedup_reports_failing_state_not_ok() {
    let lab = Lab::new("all-dedup-state");
    let repo = lab.repo();
    let fail_cmd = "if grep -q bad a/file.txt; then echo broke >&2; exit 1; fi";
    lab.git(&repo, &["config", "aigit-test.cmd", fail_cmd]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", fail_cmd]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&repo, &["config", "aigit-test.global", "global.cfg"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let c1 = lab.land_file(&w1, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(lab.test_status()["failures"][0]["block"], "a");

    // Touch `global.cfg` -> `@all` runs, bisects to the same culprit `c1` as `block:a`.
    lab.land_file(&w1, "global.cfg", "v2\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["block"], "all", "{r}");
    assert_eq!(
        r["units"][0]["state"], "failing",
        "deduped @all must report failing, never ok: {r}"
    );
    assert_eq!(r["units"][0]["culprit"], c1, "{r}");

    // Text output also must not print `all：ok`.
    let txt = lab.test_cmd(&["run", "--all"]);
    assert_eq!(txt.code, 1, "{} {}", txt.out, txt.err);
    assert!(!txt.out.contains("all：ok"), "{}", txt.out);
    assert!(txt.out.contains("all：failing"), "{}", txt.out);
    // And `status["failures"]` still tracks only `block:a` (no duplicate `@all`).
    let st = lab.test_status();
    assert_eq!(st["failures"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["failures"][0]["block"], "a", "{st}");
}

#[test]
fn tests_gone_note_clears_on_restore_keeps_until_all_restored() {
    let lab = Lab::new("gone-clear-restore");
    install_real_agent(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", COPY_REPORT_A]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &repo,
        &["config", "aigit-test.block.a.report", "reports/a.xml"],
    );

    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    let three =
        r#"<testsuite><testcase name="t1"/><testcase name="t2"/><testcase name="t3"/></testsuite>"#;
    let drop_t2 = r#"<testsuite><testcase name="t1"/><testcase name="t3"/></testsuite>"#;
    let drop_both = r#"<testsuite><testcase name="t1"/></testsuite>"#;
    let restore_t2 = r#"<testsuite><testcase name="t1"/><testcase name="t2"/></testsuite>"#;

    lab.land_file(&w1, "a/report.xml", three);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Drop t2, then drop t3 -> two active `gone_alarms` for (block:a, w1).
    lab.land_keep_change(&w1, "a/report.xml", drop_t2);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(agent_words(&lab, &w1, "aigit-test-gone:a").len(), 1);

    lab.land_keep_change(&w1, "a/report.xml", drop_both);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["alarms"].as_array().unwrap().len(), 2);

    // Restore ONLY t2: t3 alarm is still active, so agent note stays!
    lab.land_keep_change(&w1, "a/report.xml", restore_t2);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_status()["alarms"].as_array().unwrap().len(), 1);
    assert_eq!(
        agent_words(&lab, &w1, "aigit-test-gone:a").len(),
        1,
        "note must stay until all gone alarms for (block, dir) are resolved"
    );

    // Restore t3 as well: zero alarms remain -> agent note is `--clear`ed!
    lab.land_keep_change(&w1, "a/report.xml", three);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(lab.test_status()["alarms"].as_array().unwrap().is_empty());
    assert!(
        agent_words(&lab, &w1, "aigit-test-gone:a").is_empty(),
        "restoring all tests must clear aigit-test-gone:a in aigit-agent"
    );
}

#[test]
fn tests_gone_note_clears_on_block_delete_and_expiry() {
    let lab = Lab::new("gone-clear-del-exp");
    install_real_agent(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", COPY_REPORT_A]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &repo,
        &["config", "aigit-test.block.a.report", "reports/a.xml"],
    );
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", COPY_REPORT_B]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);
    lab.git(
        &repo,
        &["config", "aigit-test.block.b.report", "reports/b.xml"],
    );

    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    let two = r#"<testsuite><testcase name="t1"/><testcase name="t2"/></testsuite>"#;
    let one = r#"<testsuite><testcase name="t1"/></testsuite>"#;
    lab.write(&w1, "a/report.xml", two);
    lab.land_file(&w1, "b/report.xml", two);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Trigger `tests_gone` on both block `a` and block `b`.
    lab.write(&w1, "a/report.xml", one);
    lab.land_keep_change(&w1, "b/report.xml", one);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(agent_words(&lab, &w1, "aigit-test-gone:a").len(), 1);
    assert_eq!(agent_words(&lab, &w1, "aigit-test-gone:b").len(), 1);

    // 1) Delete `block.a` from config -> next run sends `--clear` for `aigit-test-gone:a`.
    lab.git(&repo, &["config", "--remove-section", "aigit-test.block.a"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(
        agent_words(&lab, &w1, "aigit-test-gone:a").is_empty(),
        "deleting block must clear its tests_gone note"
    );
    assert_eq!(agent_words(&lab, &w1, "aigit-test-gone:b").len(), 1);

    // 2) Expire `block.b`'s alarm past `goneDays` -> next run prunes it and sends `--clear`.
    let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    let old_ts = aigit_test::now() - 20 * 86400;
    conn.execute("UPDATE gone_alarms SET created_at = ?1", [old_ts])
        .unwrap();
    drop(conn);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(
        agent_words(&lab, &w1, "aigit-test-gone:b").is_empty(),
        "expiring tests_gone alarm must clear its agent note"
    );
}
