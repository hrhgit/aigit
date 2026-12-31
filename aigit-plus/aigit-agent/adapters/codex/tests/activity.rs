//! A completely silent hook channel cannot create an agent state file.
use aigit_test_kit::{TestRepo, build_bin, cargo_bin};
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn status_detects_completed_work_without_hooks_and_clears_on_receipt() {
    let adapter = Path::new(cargo_bin!("aigit-agent-codex"));
    let mut lab = TestRepo::new("codex", "missing-hooks", adapter);
    lab.link_bin(
        build_bin(adapter, "aigit-agent", "aigit-agent"),
        "aigit-agent",
    );
    let home = lab.root.join("codex");
    fs::create_dir(&home).unwrap();
    lab.set_env("CODEX_HOME", home.to_str().unwrap());
    lab.git(&lab.repo, &["commit", "--allow-empty", "-qm", "init"]);
    lab.init_aigit();
    lab.aigit(&lab.repo, &["agent", "install"]);
    lab.git(
        &lab.repo,
        &[
            "config",
            "aigit-agent.host.codex.path",
            adapter.to_str().unwrap(),
        ],
    );
    let db = Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, archived INTEGER)").unwrap();
    let dir = lab.connect("worker").canonicalize().unwrap();
    let subdir = dir.join("sub");
    fs::create_dir(&subdir).unwrap();
    let done = json!({"type":"task_complete","last_agent_message":"private answer"});
    let change = json!({"type":"item_completed","item":{"type":"FileChange","status":"completed","changes":[{"path":"f"}]}});
    for (id, cwd, source, event) in [
        ("finished", &dir, "exec", done.clone()),
        ("editing", &subdir, "vscode", change),
        ("previous", &dir, "exec", done.clone()),
        ("new", &dir, "exec", json!({"type":"task_started"})),
        (
            "failed",
            &dir,
            "exec",
            json!({"type":"patch_apply_end","success":false}),
        ),
        ("child", &dir, r#"{"subagent":{}}"#, done.clone()),
        ("other", &lab.root, "exec", done),
    ] {
        let log = home.join(format!("{id}.jsonl"));
        let meta = json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}});
        let mut row = json!({"type":"event_msg","payload":event});
        if id == "previous" {
            // Updating an old thread's title must not count as a new turn in a reused directory.
            row["timestamp"] = json!("2020-01-01T00:00:00.000Z");
        }
        fs::write(&log, format!("{meta}\n{row}\n")).unwrap();
        db.execute(
            "INSERT INTO threads VALUES (?1,?2,?3,unixepoch(),?4,0)",
            [id, cwd.to_str().unwrap(), log.to_str().unwrap(), source],
        )
        .unwrap();
    }
    let status = lab.aigit(&dir, &["agent", "status", "--summary"]);
    let alarms = status["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 2, "{status}");
    for session in ["finished", "editing"] {
        let alarm = alarms.iter().find(|row| row["session"] == session).unwrap();
        assert_eq!(alarm["kind"], "missing_hooks");
        assert_eq!(alarm["dir"], json!(dir));
        assert!(alarm["text"].as_str().unwrap().contains("setup --check"));
    }
    assert!(!status.to_string().contains("private answer"));
    let text = lab.aigit_plain(&dir, &["status"], &[], None);
    assert!(text.out.contains("finished"), "{} {}", text.out, text.err);
    let payload = json!({"cwd":dir,"session_id":"finished","hook_event_name":"SessionStart"});
    let received = lab.exec(
        adapter,
        &dir,
        &["hook", "SessionStart"],
        &[],
        Some(payload.to_string().as_bytes()),
    );
    assert_eq!(received.code, 0, "{}", received.err);
    let status = lab.aigit(&dir, &["agent", "status"]);
    let alarms = status["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{status}");
    assert_eq!(alarms[0]["session"], "editing");
}
