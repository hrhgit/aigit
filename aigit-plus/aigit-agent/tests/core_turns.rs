use crate::common::{Scene, base};
use serde_json::{Value, json};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn turns(scene: &Scene, args: &[&str]) -> Vec<Value> {
    let mut command = vec!["turns", "--json"];
    command.extend_from_slice(args);
    let answer = scene.agent(&scene.repo, &command);
    assert_eq!(answer["ok"], true, "{answer}");
    answer["turns"].as_array().unwrap().clone()
}

fn native(scene: &Scene, host: &str, event: &str, fields: Value) -> Value {
    let mut payload = base(&scene.dir("a"), "session-1", event);
    payload
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    scene.host_reply(host, &payload)
}

#[test]
fn claude_and_codex_record_original_prompt_and_reply() {
    for host in ["claude", "codex"] {
        let scene = Scene::new(host, &["a"]);
        let before = now();
        native(&scene, host, "SessionStart", json!({"source":"startup"}));
        native(
            &scene,
            host,
            "UserPromptSubmit",
            json!({"prompt":"  请检查\n  "}),
        );
        native(
            &scene,
            host,
            "Stop",
            json!({"last_assistant_message":"  检查完毕\n", "background_tasks":[]}),
        );
        let after = now();
        let rows = turns(&scene, &[]);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!(row["agent"], host);
        assert_eq!(row["session"], "session-1");
        assert_eq!(row["dir"], json!(scene.dir("a").canonicalize().unwrap()));
        assert_eq!(row["state"], "done");
        assert_eq!(row["text"], "  请检查\n  ");
        assert_eq!(row["reply"], "  检查完毕\n");
        assert_eq!(row["text_cut"], false);
        assert_eq!(row["reply_cut"], false);
        let start = row["start"].as_u64().unwrap();
        let end = row["end"].as_u64().unwrap();
        assert!(before <= start && start <= end && end <= after, "{row}");
        assert!(row["last_seen"].as_u64().unwrap() >= end);
        assert_eq!(turns(&scene, &["--since", &end.to_string()]), rows);
        assert!(turns(&scene, &["--since", &(after + 1).to_string()]).is_empty());
        println!(
            "aigit agent turns --json: {}",
            json!({"ok":true,"turns":rows})
        );
    }
}

#[test]
fn continue_defers_end_until_the_real_stop() {
    let scene = Scene::new("turn-continue", &["a"]);
    scene.pre_land("echo 'unit tests failed'; exit 1");
    scene.prompt("a", "session-1");
    scene.edit("a", "session-1", "src/lib.rs", "pub fn x() { 1; }\n");
    assert_eq!(
        scene.stop("a", "session-1", Some(0), false)["decision"],
        "block"
    );
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "running");
    assert!(rows[0]["end"].is_null());
    native(&scene, "claude", "PostToolBatch", json!({}));
    native(
        &scene,
        "claude",
        "Stop",
        json!({
            "last_assistant_message":"最后的回复", "background_tasks":[], "stop_hook_active":true
        }),
    );
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["reply"], "最后的回复");
    assert_eq!(rows[0]["state"], "done");
}

#[test]
fn last_stop_replaces_waiting_and_failure_takes_precedence() {
    let scene = Scene::new("turn-waiting", &["a"]);
    assert!(scene.stop("a", "session-1", Some(0), false).is_null());
    assert!(!scene.data().join("agent/turns").exists(), "no orphan end");
    scene.prompt("a", "session-1");
    scene.stop("a", "session-1", Some(1), false);
    let rows = turns(&scene, &[]);
    assert_eq!(rows[0]["state"], "waiting");
    assert!(rows[0]["end"].is_number());
    native(
        &scene,
        "claude",
        "StopFailure",
        json!({"background_tasks":[{"id":"one"}]}),
    );
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "failed");
}

#[test]
fn replaced_and_closed_requests_are_lost_and_only_prompt_reopens() {
    let scene = Scene::new("turn-lost", &["a"]);
    scene.prompt("a", "session-1");
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({"prompt":"下一条"}),
    );
    scene.session_end("a", "session-1");
    native(&scene, "claude", "PostToolBatch", json!({}));
    scene.stop("a", "session-1", Some(0), false);
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1]["text"], "下一条");
    for row in &rows {
        assert_eq!(row["state"], "lost");
        assert!(row["end"].is_null());
    }
    scene.session_start("a", "session-1");
    native(&scene, "claude", "PostToolBatch", json!({}));
    assert_eq!(turns(&scene, &[]).len(), 2);
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({"prompt":"又开始了"}),
    );
    assert_eq!(turns(&scene, &[])[2]["state"], "running");
}

#[test]
fn no_child_turns_and_no_extra_rows_for_tool_hooks() {
    let scene = Scene::new("turn-child", &["a"]);
    scene.prompt("a", "session-1");
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({"agent_id":"child","prompt":"子任务"}),
    );
    native(
        &scene,
        "claude",
        "SubagentStop",
        json!({"agent_id":"child","last_assistant_message":"子任务好了"}),
    );
    scene.pre_read("a", "session-1");
    scene.read_file("a", "session-1", "f.txt");
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["text"], "go on");
    assert_eq!(rows[0]["state"], "running");
}

#[test]
fn before_model_reconstructs_missing_start_for_agy_and_claude() {
    let scene = Scene::new("turn-model", &["a", "b"]);
    for invocation in [1, 2] {
        let output = scene.host_hook(
            "agy",
            "PreInvocation",
            &json!({
                "hookEventName":"PreInvocation", "conversationId":"agy-1", "cwd":scene.dir("b"),
                "invocationNum":invocation, "lastUserInput":"不读取这个字段"
            }),
        );
        assert!(output.status.success(), "{output:?}");
    }
    let output = scene.host_hook(
        "agy",
        "Stop",
        &json!({
            "hookEventName":"Stop", "conversationId":"agy-1", "cwd":scene.dir("b"),
            "terminationReason":"NO_TOOL_CALL", "fullyIdle":true
        }),
    );
    assert!(output.status.success(), "{output:?}");
    native(&scene, "claude", "PostToolBatch", json!({}));
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 2);
    let agy = rows.iter().find(|row| row["agent"] == "agy").unwrap();
    assert_eq!(agy["state"], "done");
    assert!(agy["text"].is_null() && agy["reply"].is_null());
    assert!(agy["start"].is_number() && agy["end"].is_number());
    let claude = rows.iter().find(|row| row["agent"] == "claude").unwrap();
    assert_eq!(claude["state"], "running");
    assert!(claude["text"].is_null());
}

#[test]
fn original_text_is_truncated_by_char_and_blank_or_task_notification_is_null() {
    let scene = Scene::new("turn-text", &["a"]);
    let text = "汉".repeat(4001);
    let reply = "答".repeat(4001);
    native(&scene, "claude", "UserPromptSubmit", json!({"prompt":text}));
    native(
        &scene,
        "claude",
        "Stop",
        json!({"last_assistant_message":reply}),
    );
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({
            "prompt":"\n<task-notification>\n<task-id>one</task-id>\n</task-notification>\n"
        }),
    );
    native(
        &scene,
        "claude",
        "Stop",
        json!({"last_assistant_message":" \n\t "}),
    );
    native(&scene, "codex", "SessionStart", json!({"source":"startup"}));
    native(
        &scene,
        "codex",
        "UserPromptSubmit",
        json!({"prompt":" \n\t "}),
    );
    let rows = turns(&scene, &[]);
    let claude: Vec<_> = rows.iter().filter(|row| row["agent"] == "claude").collect();
    assert_eq!(claude[0]["text"], "汉".repeat(4000));
    assert_eq!(claude[0]["reply"], "答".repeat(4000));
    assert_eq!(claude[0]["text_cut"], true);
    assert_eq!(claude[0]["reply_cut"], true);
    assert!(claude[1]["text"].is_null() && claude[1]["reply"].is_null());
    assert!(!claude[1]["text_cut"].as_bool().unwrap());
    assert!(rows.iter().find(|row| row["agent"] == "codex").unwrap()["text"].is_null());
}

#[test]
fn unusable_directory_state_does_not_prevent_start_or_end() {
    let scene = Scene::new("turn-bad-state", &["a"]);
    scene.session_start("a", "session-1");
    let state_path = scene.state_file("a");
    fs::write(&state_path, br#"{"format":99}"#).unwrap();
    for event in ["UserPromptSubmit", "Stop"] {
        let output = scene.hook_raw(&base(&scene.dir("a"), "session-1", event));
        assert!(!output.status.success(), "{output:?}");
    }
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "done");
    assert!(rows[0]["end"].is_number());
    assert_eq!(fs::read(&state_path).unwrap(), br#"{"format":99}"#);
}

#[test]
fn scoped_turns_and_revision_follow_session_logs_and_last_hook() {
    let scene = Scene::new("turn-query", &["a", "b"]);
    scene.prompt("a", "session-1");
    scene.prompt("b", "another-session");
    let dir = scene.dir("a").canonicalize().unwrap();
    let args = [
        "--agent",
        "claude/session-1",
        "--dir",
        dir.to_str().unwrap(),
        "--last",
        "1",
    ];
    let query = |revision: Option<&str>| {
        let mut command = vec!["turns", "--json"];
        command.extend(args);
        if let Some(rev) = revision {
            command.extend(["--if-revision", rev]);
        }
        scene.agent(&scene.repo, &command)
    };
    let initial = query(None);
    assert_eq!(initial["turns"].as_array().unwrap().len(), 1);
    let rev = initial["revision"].as_str().unwrap();
    let same = query(Some(rev));
    assert_eq!(same["unchanged"], true);
    assert!(same.get("turns").is_none());
    let mut state = scene.state("a");
    let at = now() + 60;
    state["session"]["last_hook"] = json!(at);
    fs::write(scene.state_file("a"), state.to_string()).unwrap();
    let updated = query(Some(rev));
    assert_eq!(updated["turns"][0]["last_seen"], at);
    assert_ne!(updated["revision"], rev);
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({"prompt":"最后一条"}),
    );
    let latest = query(updated["revision"].as_str());
    assert_eq!(latest["turns"].as_array().unwrap().len(), 1);
    assert_eq!(latest["turns"][0]["text"], "最后一条");
    assert!(
        turns(
            &scene,
            &["--agent", "claude/session-1", "--dir", "elsewhere"]
        )
        .is_empty()
    );
}

#[test]
fn delta_only_replaces_changed_sessions_and_removes_missing_logs() {
    use crate::common::{bin_dir, write_stdin};
    use std::process::{Command, Stdio};

    let scene = Scene::new("turn-delta", &["a", "b"]);
    let delta = |known: &Value| -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        scene.env(&mut cmd);
        let mut child = cmd
            .current_dir(&scene.repo)
            .args(["agent", "turns", "--delta", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        write_stdin(&mut child, known.to_string().as_bytes(), false);
        let out = child.wait_with_output().unwrap();
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer["ok"], true, "{answer}");
        answer
    };
    scene.prompt("a", "session-1");
    scene.prompt("b", "session-2");
    let first = delta(&json!({}));
    assert_eq!(first["updates"].as_object().unwrap().len(), 2);
    let same = delta(&first["sources"]);
    assert_eq!(same["revision"], first["revision"]);
    assert_eq!(same["updates"], json!({}));
    let cache = scene.data().join("agent/turn-activity");
    assert!(cache.is_file());
    fs::write(&cache, b"truncated").unwrap();
    assert_eq!(delta(&first["sources"]), same);
    let mut state = scene.state("a");
    state["session"]["last_hook"] = json!(now() + 60);
    fs::write(scene.state_file("a"), state.to_string()).unwrap();
    let updated = delta(&first["sources"]);
    let updates = updated["updates"].as_object().unwrap();
    assert_eq!(updates.len(), 1, "{updated}");
    let (key, rows) = updates.iter().next().unwrap();
    assert_eq!(rows[0]["session"], "session-1");
    assert_eq!(rows[0]["last_seen"], state["session"]["last_hook"]);
    fs::remove_file(scene.data().join("agent/turns").join(key)).unwrap();
    let removed = delta(&updated["sources"]);
    assert_eq!(removed["updates"], json!({}));
    assert_eq!(removed["sources"].as_object().unwrap().len(), 1);
    assert!(removed["sources"].get(key).is_none());
}

#[test]
fn since_filters_each_request_and_skips_old_log_files() {
    let scene = Scene::new("turn-since", &["a"]);
    scene.prompt("a", "session-1");
    let root = scene.data().join("agent/turns");
    let path = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let start = json!({"kind":"start", "at":10, "agent":"claude", "session":"session-1",
        "dir":scene.dir("a"), "text":null, "text_cut":false});
    let end = json!({"kind":"end", "at":20, "outcome":"normal", "background":false,
        "reply":null, "reply_cut":false});
    let mut later = start.clone();
    later["at"] = json!(30);
    fs::write(&path, format!("{start}\n{end}\n{later}\n")).unwrap();
    assert_eq!(turns(&scene, &["--since", "20"]).len(), 2);
    let recent = turns(&scene, &["--since", "21"]);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0]["start"], 30);
    let selected = turns(
        &scene,
        &[
            "--agent",
            "claude/session-1",
            "--last",
            "1",
            "--since",
            "21",
        ],
    );
    assert_eq!(selected, recent);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(15))
        .unwrap();
    assert!(turns(&scene, &["--since", "21"]).is_empty());
}

#[test]
fn tail_reads_through_an_interrupted_row_without_opening_a_new_request() {
    use std::io::Write;

    let scene = Scene::new("turn-interrupted", &["a"]);
    native(
        &scene,
        "claude",
        "UserPromptSubmit",
        json!({"prompt":"汉".repeat(4000)}),
    );
    let path = fs::read_dir(scene.data().join("agent/turns"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(br#"{"kind":"end","at":"#)
        .unwrap();
    native(&scene, "claude", "PostToolBatch", json!({}));
    assert_eq!(turns(&scene, &[]).len(), 1);
    scene.stop("a", "session-1", Some(0), false);
    let rows = turns(&scene, &[]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "done");
    assert_eq!(fs::read_to_string(path).unwrap().lines().count(), 3);
}

#[test]
fn last_seen_uses_only_matching_host_and_session_state() {
    let scene = Scene::new("turn-last-seen", &["a", "b"]);
    scene.prompt("a", "session-1");
    scene.prompt("b", "another-session");
    let a = scene.state_file("a");
    let expected = now() + 60;
    let mut state = scene.state("a");
    state["session"]["last_hook"] = json!(expected);
    fs::write(a, state.to_string()).unwrap();
    let mut state = scene.state("b");
    state["session"]["last_hook"] = json!(expected + 1);
    fs::write(scene.state_file("b"), state.to_string()).unwrap();
    let rows = turns(&scene, &[]);
    let row = rows
        .iter()
        .find(|row| row["session"] == "session-1")
        .unwrap();
    assert_eq!(row["last_seen"], expected);
}
