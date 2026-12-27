//! Codex background commands the model never polls: Codex records their end in
//! the session's rollout file but sends no `PostToolUse`. The fixture is the
//! hook and rollout order of a real 0.180.0 session (2026-12-27) whose two
//! commits and turn end did not land.

use crate::common;

use common::{Scene, hold_keys, kernel_holds as held};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FILE: &str = "src/lib.rs";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn rows() -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex_unpolled.jsonl");
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

struct Codex<'a> {
    scene: &'a Scene,
    rollout: PathBuf,
}

impl<'a> Codex<'a> {
    fn new(scene: &'a Scene) -> Self {
        let rollout = scene.data().join("../rollout-test.jsonl");
        fs::write(&rollout, "{\"type\":\"session_meta\",\"payload\":{}}\n").unwrap();
        Self { scene, rollout }
    }

    fn hook(&self, mut row: Value) {
        row["cwd"] = json!(self.scene.dir("a"));
        row["transcript_path"] = json!(self.rollout);
        let event = row["hook_event_name"].as_str().unwrap().to_string();
        let out = self.scene.host_hook("codex", &event, &row);
        assert!(out.status.success(), "{event}: {out:?}");
    }

    fn record(&self, mut record: Value) {
        record["payload"]["completed_at_ms"] = json!(now_ms());
        let mut file = OpenOptions::new().append(true).open(&self.rollout).unwrap();
        writeln!(file, "{record}").unwrap();
    }

    fn ended(&self, id: &str) {
        self.record(
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "type":"CommandExecution","id":id,"status":"completed","exit_code":0}}}),
        );
    }

    fn tool(&self, event: &str, id: &str, command: &str) {
        let mut row = json!({"hook_event_name":event,"session_id":"s","tool_name":"Bash",
            "tool_use_id":id,"tool_input":{"command":command}});
        if event == "PostToolUse" {
            row["tool_response"] = json!("done\n");
        }
        self.hook(row);
    }

    fn simple(&self, event: &str) {
        self.hook(json!({"hook_event_name":event,"session_id":"s","prompt":"go"}));
    }

    fn commit(&self, text: &str) {
        let dir = self.scene.dir("a");
        self.scene.write("a", FILE, text);
        self.scene.git(&dir, &["commit", "-qam", text.trim()]);
    }

    fn landed(&self, text: &str) -> bool {
        self.scene.settle();
        self.scene.on_main(FILE).as_deref() == Some(text)
    }
}

#[test]
fn commits_and_turn_end_land_after_unpolled_commands_finished() {
    let scene = Scene::new("codex-unpolled", &["a"]);
    let codex = Codex::new(&scene);
    let mut commits = 0;
    for mut row in rows() {
        if row["kind"] == "rollout" {
            codex.record(row["record"].take());
            continue;
        }
        let event = row["hook_event_name"].as_str().unwrap().to_string();
        let commit = row["tool_input"]["command"] == "git commit";
        if event == "PostToolUse" && commit {
            commits += 1;
            codex.commit(&format!("commit {commits}\n"));
        }
        if event == "Stop" {
            scene.write("a", FILE, "left at turn end\n");
        }
        codex.hook(row);
        if event == "PostToolUse" && commit {
            assert!(
                codex.landed(&format!("commit {commits}\n")),
                "commit {commits} must land, holds: {:?}",
                hold_keys(&scene, "a")
            );
        }
        if event == "Stop" {
            assert!(codex.landed("left at turn end\n"), "turn end must land");
            assert!(!held(&scene, "a"));
        }
    }
    assert_eq!(commits, 2);
}

#[test]
fn a_command_still_running_keeps_its_hold_until_the_rollout_records_its_end() {
    let scene = Scene::new("codex-unpolled-running", &["a"]);
    let codex = Codex::new(&scene);
    codex.simple("SessionStart");
    codex.simple("UserPromptSubmit");
    codex.tool("PreToolUse", "done", "cargo test");
    codex.tool("PreToolUse", "running", "cargo test");
    codex.ended("done");
    codex.simple("Stop");
    assert_eq!(hold_keys(&scene, "a").len(), 1, "only the running one");

    // It ends after the turn did, so the next turn's start frees the directory.
    codex.ended("running");
    codex.simple("UserPromptSubmit");
    assert!(!held(&scene, "a"));
}

/// A dev server never ends: every commit and turn end still lands, including
/// after others landed, and the server's hold stays in place.
#[test]
fn commits_and_turn_end_land_while_a_command_keeps_running() {
    let scene = Scene::new("codex-dev-server", &["a", "b"]);
    let codex = Codex::new(&scene);
    codex.simple("SessionStart");
    codex.simple("UserPromptSubmit");
    codex.tool("PreToolUse", "server", "npm run dev");
    let hold = hold_keys(&scene, "a");
    assert_eq!(hold.len(), 1);

    for (id, text) in [("c1", "one\n"), ("c2", "two\n"), ("c3", "three\n")] {
        codex.tool("PreToolUse", id, "git commit");
        codex.commit(text);
        codex.tool("PostToolUse", id, "git commit");
        assert!(codex.landed(text), "{id} must land");
        assert_eq!(hold_keys(&scene, "a"), hold, "{id} keeps the hold");
        if id == "c2" {
            scene.edit("b", "sb", "g.txt", "from b\n");
            assert!(scene.stop("b", "sb", Some(0), false).is_null());
            scene.settle();
            assert_eq!(scene.on_main("g.txt").as_deref(), Some("from b\n"));
        }
    }
    scene.write("a", FILE, "left at turn end\n");
    codex.simple("Stop");
    assert!(codex.landed("left at turn end\n"));
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("from b\n"));
    assert_eq!(hold_keys(&scene, "a"), hold);
}
