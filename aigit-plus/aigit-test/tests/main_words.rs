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

    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    (lab, gate)
}

fn told(lab: &Lab, dir: &Path) -> Vec<Value> {
    let held = lab.fix_messages(dir).into_iter();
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
    let claude = lab
        .bin_dir
        .join(format!("aigit-agent-hook{}", std::env::consts::EXE_SUFFIX));
    let payload = json!({
        "session_id": if dir.ends_with("w2") { "s2" } else { "s1" },
        "transcript_path": "/dev/null",
        "cwd": dir,
        "hook_event_name": "Stop",
        "stop_hook_active": false,
    });
    let out = lab.run_program(&claude, dir, &["claude"], &[], Some(&payload.to_string()));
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
    assert_eq!(lab.fix_job(&t[0])["confirmed"], m1.as_str(), "{t:?}");
    assert_eq!(t[0]["need"], "act", "{t:?}");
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
    lab.wait_until("checking the fix", || {
        let status = lab.test_status();
        let pending = told(&lab, &w1);
        status["running"].is_object()
            && pending.len() == 1
            && lab.fix_job(&pending[0])["checking"] == true
    });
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
        lab.fix_job(&t[0])["confirmed"],
        m2.as_str(),
        "confirmed for the new main: {t:?}"
    );
    assert_ne!(m1, m2);
    assert_eq!(t[0]["state"], "waiting", "{t:?}");
    let said = turn_end(&lab, &w1);
    assert!(
        said.starts_with("[fix · ") && said.contains("] aigit-test："),
        "{said}"
    );
    assert!(said.contains("a broke"), "{said}");
    assert!(!said.contains("可能已经过时"), "{said}");
}

#[test]
fn regression_tells_only_culprit_dir_on_changed_files_and_clears_on_fix() {
    let (lab, _gate) = lab_with_agent("main-words-culprit-only");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.start_session(&w1, "claude", "s1");
    lab.start_session(&w2, "claude", "s2");

    // `w2` lands a clean change; `w1` breaks block `a` by editing `a/file.txt`.
    let _m_ok = lab.land_file(&w2, "other.txt", "innocent\n");
    let m_bad = lab.land_keep_change(&w1, "a/file.txt", "bad\n");
    lab.wait_tested(&m_bad);

    // Only culprit `w1` is told, hung on `a/file.txt`; innocent `w2` gets nothing.
    let t1 = told(&lab, &w1);
    assert_eq!(t1.len(), 1, "culprit w1 must be told: {t1:?}");
    assert_eq!(t1[0]["when"][0]["path"], json!(["a/file.txt"]), "{t1:?}");
    assert_eq!(t1[0]["need"], "act", "{t1:?}");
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
        for event in ["SubagentStart", "PreToolUse", "PostToolUse"] {
            if event == "PostToolUse" {
                lab.write(&dir, &path, "changed");
            }
            let payload = json!({
                "session_id":"s1", "agent_id": block, "cwd":dir, "agent_type":"Explore",
                "hook_event_name":event, "tool_name":"Edit", "tool_use_id":block,
                "tool_input":{"file_path":dir.join(&path)}, "tool_response":{"success":true}
            });
            let out = lab.run_program(&adapter, &dir, &["claude"], &[], Some(&payload.to_string()));
            assert_eq!(out.code, 0, "{out:?}");
        }
    }
    let main = lab.land_keep_change(&dir, "src/b", "changed");
    assert_eq!(lab.test_run(false)["passed"], false);
    // 收件人是各自的子会话，主会话结束一轮时也不能拿走。
    assert!(turn_end(&lab, &dir).is_empty());
    lab.aigit_ok(&dir, &["fix", "_tick"]);
    let words = told(&lab, &dir);
    assert_eq!(words.len(), 2, "{words:?}");
    for block in ["a", "b"] {
        let key = format!("aigit-test:block:{block}:{main}");
        let word = words.iter().find(|w| w["key"] == key).unwrap();
        assert_eq!(word["to"], "claude/s1", "{word}");
        assert_eq!(word["actor"], block, "{word}");
        assert_eq!(word["when"][0]["path"], json!([format!("src/{block}")]));
    }
}
