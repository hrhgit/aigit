//! The "please fix" holds for the main it was seen on (docs/plus/test.md,
//! "往前修"): with the real `aigit-agent`, while a newer main is being
//! tested the end of the agent's turn does not hand the old one over; once
//! the newer main passes it is taken back, and if it still fails it is
//! confirmed and handed over as it was.

mod common;

use common::{AIGIT_TEST, Lab, aigit_bin};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The real `aigit-agent`, built once next to `aigit-test` (it is another
/// package's program): so a lone `cargo test -p aigit-test` tests the
/// current one too.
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

/// A lab with the real `aigit-agent` on its PATH, `aigit-test` installed,
/// and block `a` failing when `a/file.txt` says "bad"; its test passes only
/// once `gate` exists (a slow test, as long as the test wants). The gate.
fn lab_with_agent(name: &str) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    let dst = lab
        .root
        .join("bin")
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(agent_bin(), &dst).is_err() {
        fs::copy(agent_bin(), &dst).unwrap();
    }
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
    held.filter(|w| w["key"] == "aigit-test").collect()
}

/// The agent in `dir` ends its turn (Claude Code's Stop, nothing landed):
/// what the hook hands over, empty when nothing.
fn turn_end(lab: &Lab, dir: &Path) -> String {
    let mut child = Command::new(agent_bin())
        .args(["hook", "claude", "Stop"])
        .current_dir(dir)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("AIGIT_EXE", aigit_bin())
        .env_remove("AIGIT_DIR")
        .env_remove("GIT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent");
    let payload = json!({
        "session_id": "s1",
        "transcript_path": "/dev/null",
        "cwd": dir,
        "hook_event_name": "Stop",
        "stop_hook_active": false,
    });
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(payload.to_string().as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return String::new();
    }
    let answer: Value = serde_json::from_str(text.trim()).expect("hook output is JSON");
    answer["reason"].as_str().unwrap_or("").to_string()
}

/// `w1` lands a change that breaks block `a`; aigit-test tells it, for that main.
fn broken(lab: &Lab) -> (PathBuf, String) {
    let w1 = lab.connect("w1");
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
