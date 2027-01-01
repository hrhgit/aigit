//! The "please fix" holds for the main it was seen on (docs/plus/test.md,
//! "往前修"): with the real `aigit-agent`, while a newer main is being
//! tested the end of the agent's turn does not hand the old one over; once
//! the newer main passes it is taken back, and if it still fails it is
//! confirmed and handed over as it was.

use crate::common::{Lab, agent_bin};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// A lab with the real `aigit-agent` on its PATH, `aigit-test` installed,
/// and block `a` failing when `a/file.txt` says "bad"; its test passes only
/// once `gate` exists (a slow test, as long as the test wants). The gate.
fn lab_with_agent(name: &str) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    lab.link_bin(agent_bin(), "aigit-agent");
    let gate = lab.root.join("gate");
    fs::write(&gate, "").unwrap();
    let cmd = format!(
        "if grep -q bad a/file.txt; then echo 'a broke' >&2; exit 1; fi; \
         n=0; while [ ! -f '{g}' ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done",
        g = gate.display()
    );
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&repo, &["config", "aigit-agent.confirmWait", "1"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    (lab, gate)
}

/// What waits in `dir` from aigit-test (`aigit agent status --json`).
fn told(lab: &Lab, dir: &Path) -> Vec<Value> {
    let r = lab.aigit_raw(&lab.repo(), &["agent", "status", "--json"], &[], None);
    assert_eq!(r.code, 0, "agent status: {} {}", r.out, r.err);
    let status = r.json;
    let dir = lab.git(dir, &["rev-parse", "--show-toplevel"]);
    let found = status["dirs"].as_array().into_iter().flatten();
    let found = found.filter(|d| d["dir"] == dir.as_str());
    let held = found.flat_map(|d| d["held"].as_array().cloned().unwrap_or_default());
    held.filter(|w| {
        w["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("aigit-test:"))
    })
    .collect()
}

/// The agent in `dir` ends its turn (Claude Code's Stop, nothing landed):
/// what the hook hands over, empty when nothing.
fn turn_end(lab: &Lab, dir: &Path) -> String {
    let claude = lab.bin_dir.join(format!(
        "aigit-agent-claude{}",
        std::env::consts::EXE_SUFFIX
    ));
    let payload = json!({
        "session_id": "s1",
        "transcript_path": "/dev/null",
        "cwd": dir,
        "hook_event_name": "Stop",
        "stop_hook_active": false,
    });
    let out = lab.run_program(
        &claude,
        dir,
        &["hook", "Stop"],
        &[],
        Some(&payload.to_string()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    let text = out.out;
    if text.trim().is_empty() {
        return String::new();
    }
    let answer: Value = serde_json::from_str(text.trim()).expect("hook output is JSON");
    answer["reason"].as_str().unwrap_or("").to_string()
}

/// `w1` lands a change that breaks block `a`; aigit-test tells it, for that main.
fn broken(lab: &Lab) -> (PathBuf, String) {
    let w1 = lab.connect("w1");
    lab.start_session(&w1, "claude", "s1");
    let m1 = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    lab.wait_tested(&m1);
    let t = told(lab, &w1);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(t[0]["main"], m1.as_str(), "{t:?}");
    assert_eq!(t[0]["todo"], true, "{t:?}");
    (w1, m1)
}

#[test]
fn while_the_fix_is_tested_the_old_please_fix_is_not_handed_over() {
    let (lab, gate) = lab_with_agent("main-words-fixed");
    let (w1, _) = broken(&lab);
    // The fix lands (not the content tested before: no result to reuse);
    // its test runs until the gate opens.
    fs::remove_file(&gate).unwrap();
    let m2 = lab.land_keep_change(&w1, "a/file.txt", "fixed\n");
    lab.wait_until("aigit-test to check its words again", || {
        told(&lab, &w1)
            .first()
            .is_some_and(|w| w["checking"].is_u64())
    });
    let t = told(&lab, &w1);
    assert_eq!(t[0]["reason"], "unconfirmed", "{t:?}");
    // The turn ends past the confirmation wait: still being tested, so the
    // old "please fix" is not handed over.
    let said = turn_end(&lab, &w1);
    assert!(said.is_empty(), "{said}");
    assert!(lab.test_status()["running"].is_object(), "still testing");
    // The test passes: taken back, never handed over.
    fs::write(&gate, "").unwrap();
    lab.wait_tested(&m2);
    assert!(told(&lab, &w1).is_empty());
    assert!(turn_end(&lab, &w1).is_empty());
}

#[test]
fn a_newer_main_still_failing_confirms_the_please_fix() {
    let (lab, _gate) = lab_with_agent("main-words-still");
    let (w1, m1) = broken(&lab);
    // Something else lands; main still fails.
    let w2 = lab.connect("w2");
    let m2 = lab.land_file(&w2, "other.txt", "v2\n");
    lab.wait_tested(&m2);
    let t = told(&lab, &w1);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(
        t[0]["main"],
        m2.as_str(),
        "confirmed for the new main: {t:?}"
    );
    assert_ne!(m1, m2);
    assert_eq!(t[0]["reason"], "waiting", "{t:?}");
    let said = turn_end(&lab, &w1);
    assert!(said.starts_with("aigit 转交：aigit-test："), "{said}");
    assert!(said.contains("a broke"), "{said}");
    assert!(!said.contains("可能已经过时"), "{said}");
}

#[test]
fn regression_tells_only_culprit_dir_on_changed_files_and_clears_on_fix() {
    let (lab, _gate) = lab_with_agent("main-words-culprit-only");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.register_host("claude");
    // Ensure both directories have active agent states before the failure.
    assert!(turn_end(&lab, &w1).is_empty());
    assert!(turn_end(&lab, &w2).is_empty());

    // `w2` lands a clean change; `w1` breaks block `a` by editing `a/file.txt`.
    let _m_ok = lab.land_file(&w2, "other.txt", "innocent\n");
    let m_bad = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    lab.wait_tested(&m_bad);

    // Only culprit `w1` is told, hung on `a/file.txt`; innocent `w2` gets nothing.
    let t1 = told(&lab, &w1);
    assert_eq!(t1.len(), 1, "culprit w1 must be told: {t1:?}");
    assert_eq!(t1[0]["paths"], json!(["a/file.txt"]), "{t1:?}");
    assert_eq!(t1[0]["todo"], true, "{t1:?}");
    assert!(
        told(&lab, &w2).is_empty(),
        "non-culprit w2 must NOT be pushed regression: {:?}",
        told(&lab, &w2)
    );
    assert!(
        turn_end(&lab, &w2).is_empty(),
        "non-culprit w2 TurnEnd must stay silent"
    );

    // Once `w1` lands a fix and main turns green, `w1`'s word is withdrawn.
    let m_fixed = lab.land_file(&w1, "a/file.txt", "fixed\n");
    lab.wait_tested(&m_fixed);
    assert!(
        told(&lab, &w1).is_empty(),
        "culprit word must clear once fixed: {:?}",
        told(&lab, &w1)
    );
    assert!(turn_end(&lab, &w1).is_empty());
}

#[test]
fn two_authors_in_one_landing_receive_only_their_own_block() {
    let lab = Lab::new("main-words-two-authors");
    lab.link_bin(agent_bin(), "aigit-agent");
    for block in ["a", "b"] {
        let cmd = format!("if test -e src/{block}; then echo broken-{block}; exit 1; fi");
        let prefix = format!("aigit-test.block.{block}");
        lab.git(&lab.repo(), &["config", &format!("{prefix}.cmd"), &cmd]);
        lab.git(
            &lab.repo(),
            &[
                "config",
                &format!("{prefix}.paths"),
                &format!("src/{block}"),
            ],
        );
    }
    assert_eq!(lab.test_run(false)["passed"], true);
    let dir = lab.connect("shared");
    let adapter = lab.start_session(&dir, "claude", "s1");
    for block in ["a", "b"] {
        let path = format!("src/{block}");
        lab.write(&dir, &path, "changed");
        let payload = json!({
            "session_id":"s1", "agent_id": block, "cwd":dir,
            "hook_event_name":"PostToolUse", "tool_name":"Edit",
            "tool_input":{"file_path":dir.join(path)}, "tool_response":{"success":true}
        });
        let out = lab.run_program(
            &adapter,
            &dir,
            &["hook", "PostToolUse"],
            &[],
            Some(&payload.to_string()),
        );
        assert_eq!(out.code, 0, "{out:?}");
    }
    let main = lab.land_keep_change(&dir, "src/b", "changed");
    assert_eq!(lab.test_run(false)["passed"], false);
    // Even with dispatch disabled, wait for the author to finish the turn.
    assert!(told(&lab, &dir).is_empty());
    turn_end(&lab, &dir);
    lab.aigit_ok(&dir, &["fix", "_tick"]);
    let words = told(&lab, &dir);
    assert_eq!(words.len(), 2, "{words:?}");
    for block in ["a", "b"] {
        let key = format!("aigit-test:block:{block}:{main}");
        let word = words.iter().find(|w| w["key"] == key).unwrap();
        assert_eq!(word["to"]["ids"], json!([block]), "{word}");
        assert_eq!(word["paths"], json!([format!("src/{block}")]));
    }
}
