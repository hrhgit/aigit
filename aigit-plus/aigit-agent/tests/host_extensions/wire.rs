//! Shared external-host wire fixture and pipe helpers for `host_wire`,
//! `host_wire_io`, and `host_wake_external`.
#![allow(dead_code)]

use crate::common::{Scene, tell, undelivered};
use crate::fixture::{adapter, script};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Host<'a> {
    pub scene: &'a Scene,
    pub dir: &'a str,
    pub id: &'a str,
    pub program: PathBuf,
}

impl<'a> Host<'a> {
    pub fn new(scene: &'a Scene, dir: &'a str, id: &'a str) -> Self {
        let program = adapter(&scene.root, id);
        Self::with_program(scene, dir, id, program)
    }

    pub fn with_program(scene: &'a Scene, dir: &'a str, id: &'a str, program: PathBuf) -> Self {
        scene.config(
            &format!("aigit-agent.host.{id}.path"),
            program.to_str().unwrap(),
        );
        Self {
            scene,
            dir,
            id,
            program,
        }
    }

    pub fn request(&self, moment: &str) -> Value {
        self.request_for(moment, "shared")
    }

    pub fn request_for(&self, moment: &str, session: &str) -> Value {
        let mut input = json!({
            "version": 1,
            "event": {"host": self.id, "moment": moment, "session": session},
            "wake": {"can_wake": true, "checks_idle": true},
            "replies": {"context": true, "continue": true}
        });
        if moment == "turn_end" {
            input["event"]["turn_end"] =
                json!({"outcome": "normal", "background": false, "can_continue": true});
        }
        if moment == "session_start" {
            input["wake_witness"] =
                json!({"kind": "address", "address": format!("endpoint/{}", self.id)});
        }
        input
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        self.scene.env(&mut cmd);
        cmd.current_dir(self.scene.dir(self.dir))
            .args(["host", "hook", self.id])
            .arg(&self.program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    pub fn start(&self, frame: &Value) -> Child {
        let mut child = self.command().spawn().unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "{frame}").unwrap();
        child
    }

    pub fn response(&self, frame: &Value, success: bool) -> Value {
        let output = self.start(frame).wait_with_output().unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["version"], 1, "{reply}");
        assert_eq!(reply["ok"], success, "{reply}");
        reply
    }

    pub fn idle_for(&self, session: &str) {
        for moment in ["session_start", "turn_end"] {
            let reply = self.response(&self.request_for(moment, session), true);
            assert_eq!(reply["ack"], false, "{reply}");
        }
        assert!(!self.scene.agent_status(self.dir)["idle"].is_null());
    }

    pub fn script_reply(&self, n: usize, mode: &str, outcome: &str, message: &str) {
        script(
            &self.program,
            n,
            mode,
            &json!({"version": 1, "id": self.id, "outcome": outcome, "message": message}),
        );
    }

    pub fn called(&self, n: usize) -> bool {
        self.program.with_extension(format!("{n}.in")).exists()
    }

    pub fn send(&self, key: &str, text: &str) {
        tell(
            self.scene,
            self.dir,
            &["--key", key, "--text", text, "--todo", "--to-responsible"],
        );
    }

    pub fn pending(&self, key: &str) -> Option<Value> {
        undelivered(self.scene, self.dir)
            .into_iter()
            .find(|v| v["key"] == key)
    }

    pub fn note_state(&self, key: &str) -> Option<Value> {
        self.scene.state(self.dir)["inbox"]["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|n| n["key"] == key)
            .cloned()
    }

    pub fn confirm_frame(&self, frame: &Value, expected: &str) -> Child {
        let mut child = self.start(frame);
        let msg = read_json(&mut child);
        assert_eq!(msg["ok"], true, "{msg}");
        assert_eq!(msg["ack"], true, "{msg}");
        let body = msg["reply"]["reason"]
            .as_str()
            .or_else(|| msg["reply"]["text"].as_str())
            .unwrap_or("");
        assert!(body.contains(expected), "{msg}");
        let done = send_ack(&mut child, 1, true);
        assert_eq!(done["confirmed"], true, "{done}");
        child
    }
}

pub fn read_line(reader: &mut impl Read) -> String {
    let mut buf = String::new();
    BufReader::new(reader).read_line(&mut buf).unwrap();
    buf
}

pub fn read_json(child: &mut Child) -> Value {
    let line = read_line(child.stdout.as_mut().unwrap());
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line ({e}): {line:?}"))
}

pub fn send_ack(child: &mut Child, version: u32, written: bool) -> Value {
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"version": version, "written": written})
    )
    .unwrap();
    read_json(child)
}

pub struct WirePipe(Child);

impl Drop for WirePipe {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl WirePipe {
    pub fn start(host: &Host<'_>, req: &Value) -> Self {
        Self(host.start(req))
    }

    pub fn pid(&self) -> u32 {
        self.0.id()
    }

    pub fn read(&mut self) -> Value {
        read_json(&mut self.0)
    }

    pub fn send_line(&mut self, msg: &Value) {
        let stdin = self.0.stdin.as_mut().expect("pipe stdin open");
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    pub fn confirm(&mut self, written: bool) -> Value {
        send_ack(&mut self.0, 1, written)
    }

    pub fn is_waiting(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    pub fn close_input(&mut self) {
        drop(self.0.stdin.take());
    }

    pub fn wait_exit(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.success();
            }
            if start.elapsed() > limit {
                let _ = self.0.kill();
                let _ = self.0.wait();
                panic!(
                    "host hook process {} did not exit within {limit:?}",
                    self.0.id()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
