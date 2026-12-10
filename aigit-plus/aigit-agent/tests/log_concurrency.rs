//! Concurrent `AIGIT_AGENT_LOG` writes from multiple real `aigit-agent` hook
//! processes must produce one complete JSON object per line with no interleaved
//! lines or stray blank lines.

mod common;

use common::TempDirGuard;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;

#[test]
fn concurrent_hook_processes_append_complete_json_lines_to_log() {
    let tmp = TempDirGuard::new("aigit-agent-log-proc");
    let log_path = Arc::new(tmp.path().join("hooks.jsonl"));
    let cwd = Arc::new(tmp.path().to_path_buf());
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    let workers = 8usize;
    let per_worker = 10usize;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for w in 0..workers {
        let log_path = Arc::clone(&log_path);
        let cwd = Arc::clone(&cwd);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            for i in 0..per_worker {
                let tag = format!("p{w}-i{i}");
                let payload = json!({
                    "session_id": tag,
                    "transcript_path": "/dev/null",
                    "cwd": &*cwd,
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Read",
                    "tool_input": {"file_path": cwd.join("f.txt"), "pad": "y".repeat(2048)},
                    "tool_response": {"success": true},
                });
                let mut child = Command::new(bin)
                    .args(["hook", "claude", "PostToolUse"])
                    .env("AIGIT_AGENT_LOG", &*log_path)
                    .env("AIGIT_AGENT_REPLY", r#"{"kind":"nothing"}"#)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn aigit-agent");
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(payload.to_string().as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap();
                assert!(out.status.success(), "hook failed: {out:?}");
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    let content = fs::read_to_string(&*log_path).expect("read AIGIT_AGENT_LOG");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), workers * per_worker);
    let mut seen = BTreeSet::new();
    for (idx, line) in lines.iter().enumerate() {
        assert!(!line.is_empty(), "empty line at {idx}");
        let val: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("corrupt JSON line {idx}: {e}\nline={line}"));
        let session = val["session"].as_str().expect("session string").to_string();
        assert!(seen.insert(session.clone()), "duplicate session {session}");
    }
    assert_eq!(seen.len(), workers * per_worker);
}
