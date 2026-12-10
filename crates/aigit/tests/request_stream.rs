//! `aigit request --stream` parity with single commands: stamped center/config/main/worktree
//! caching and unified per-line finish (`docs/core/commands.md`, W16).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn git_stdin(lab: &Lab, args: &[&str], input: &str) -> String {
    let mut child = Command::new("git")
        .current_dir(lab.repo())
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn helper_version(lab: &Lab, change: &str, base: &str, file: &str, content: &str) -> String {
    let blob = git_stdin(lab, &["hash-object", "-w", "--stdin"], content);
    let tree = git_stdin(lab, &["mktree"], &format!("100644 blob {blob}\t{file}\n"));
    let msg = format!("helper\n\nAigit-Change: {change}\nAigit-Base: {base}\n");
    git_stdin(lab, &["commit-tree", &tree, "-p", base], &msg)
}

fn stream_path(bin: std::path::PathBuf) -> std::ffi::OsString {
    let mut dirs = vec![bin];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).unwrap()
}

struct StreamProc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_rx: mpsc::Receiver<String>,
}

impl StreamProc {
    fn spawn(lab: &Lab, envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit"));
        cmd.current_dir(lab.repo())
            .args(["request", "--stream"])
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", stream_path(lab.root.join("bin")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for k in [
            "AIGIT_AGENT",
            "AIGIT_FAILPOINT",
            "AIGIT_HOOK",
            "AIGIT_LOCKS",
            "AIGIT_NESTED",
            "AIGIT_NO_RUNNER",
            "AIGIT_TEST_ERRORPOINT",
            "AIGIT_TEST_PAUSE",
            "GIT_DIR",
            "GIT_INDEX_FILE",
        ] {
            cmd.env_remove(k);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            stderr_rx: rx,
        }
    }

    fn send(&mut self, mut req: Value) -> Value {
        if let Some(map) = req.as_object_mut() {
            map.entry("protocol").or_insert_with(|| json!(2));
        }
        let stdin = self.stdin.as_mut().expect("stdin still open");
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "stream closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad json `{line}`: {e}"))
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "stream exited with {status}");
    }
}

impl Drop for StreamProc {
    fn drop(&mut self) {
        if self.stdin.take().is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn install_keeper(lab: &Lab, name: &str) {
    let file = lab.root.join(name);
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\ncat >> '{}'",
        file.display()
    );
    lab.plugin(name, &script);
    lab.ok(&lab.repo(), &["plugin", "add", name, "--on-event"]);
}

fn kept(lab: &Lab, name: &str) -> Vec<Value> {
    fs::read_to_string(lab.root.join(name))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[test]
fn stream_sees_rebuilt_center_on_next_line() {
    let lab = Lab::new("stream-rebuild");
    let mut stream = StreamProc::spawn(&lab, &[("AIGIT_NO_RUNNER", "1")]);

    let first = stream.send(json!({"op": "main"}));
    assert_eq!(first["ok"], true, "{first}");
    let machine1 = first["machine"].as_str().unwrap().to_string();

    // Rebuild the center completely while the stream process stays open.
    fs::remove_dir_all(lab.data()).unwrap();
    lab.quiet(&lab.repo(), &["init"]);
    let fresh = lab.request(json!({"op": "main"})).json;
    let machine_fresh = fresh["machine"].as_str().unwrap().to_string();
    assert_ne!(machine_fresh, machine1);

    let second = stream.send(json!({"op": "main"}));
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(
        second["machine"].as_str().unwrap(),
        machine_fresh.as_str(),
        "next stream line must see rebuilt center: {second}"
    );
    stream.finish();
}

#[test]
fn stream_delivers_events_to_on_event_plugin_added_mid_stream() {
    let lab = Lab::new("stream-plugin-add");
    let mut stream = StreamProc::spawn(&lab, &[]);

    let first = stream.send(json!({"op": "main"}));
    assert_eq!(first["ok"], true, "{first}");

    // Register a new --on-event plugin while the stream is already running.
    install_keeper(&lab, "watch");

    let change = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let main = lab.main();
    let ver = helper_version(&lab, change, &main, "mid.txt", "mid\n");
    let pub_ans = stream.send(json!({
        "op": "publish",
        "change": change,
        "commit": ver,
    }));
    assert_eq!(pub_ans["ok"], true, "{pub_ans}");

    // Plugin must receive the event before the stream closes.
    lab.wait_until("mid-stream plugin receives version event", || {
        kept(&lab, "watch")
            .iter()
            .any(|e| e["kind"] == "version" && e["change"] == change)
    });
    stream.finish();
}

#[test]
fn stream_read_op_emitting_main_advanced_delivers_before_eof() {
    let lab = Lab::new("stream-read-event");
    // Turn follow off so no background `queue run` masks a missing `plugin::kick`.
    lab.git(&lab.repo(), &["config", "aigit.follow", "false"]);
    install_keeper(&lab, "watch");
    let mut stream = StreamProc::spawn(&lab, &[]);

    let first = stream.send(json!({"op": "main"}));
    assert_eq!(first["ok"], true, "{first}");
    let m1 = lab.main();

    // Advance refs/aigit/main externally without running any other aigit command.
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{m1}^{{tree}}")]);
    let m2 = lab.git(&lab.repo(), &["commit-tree", &tree, "-p", &m1, "-m", "ext"]);
    lab.git(&lab.repo(), &["update-ref", "refs/aigit/main", &m2, &m1]);

    // A pure read request reconciles main and emits `main_advanced`; plugin must get it before EOF.
    let second = stream.send(json!({"op": "main"}));
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["main"], m2.as_str(), "{second}");

    lab.wait_until("watch receives main_advanced before EOF", || {
        kept(&lab, "watch")
            .iter()
            .any(|e| e["kind"] == "main_advanced" && e["data"]["to"] == m2.as_str())
    });
    stream.finish();
}

#[test]
fn stream_first_line_error_does_not_lose_owed_spread() {
    let lab = Lab::new("stream-err-spread");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_eq!(lab.git(&w2, &["rev-parse", "HEAD"]), m0);

    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let mut stream = StreamProc::spawn(&lab, &[]);

    // Line 1 fails inside `answer()` (`not_found`) after center is opened; owed spread must still be kicked.
    let err = stream.send(json!({"op": "queue", "entry": 999999}));
    assert_eq!(err["ok"], false, "{err}");
    assert_eq!(err["error"], "not_found", "{err}");

    lab.wait_until("w2 catches up even though line 1 errored", || {
        lab.git(&w2, &["rev-parse", "HEAD"]) == m1
    });
    stream.finish();
    lab.settle();
}

#[test]
fn stream_flushes_refresh_errors_per_line_before_eof() {
    let lab = Lab::new("stream-refresh-err");
    let main = lab.main();
    let c1 = "11111111111111111111111111111111";
    let c2 = "22222222222222222222222222222222";
    let v1 = helper_version(&lab, c1, &main, "a.txt", "a\n");
    let v2 = helper_version(&lab, c2, &main, "b.txt", "b\n");

    let mut stream = StreamProc::spawn(
        &lab,
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_TEST_ERRORPOINT", "conflict_refresh"),
        ],
    );

    let r1 = stream.send(json!({"op": "publish", "change": c1, "commit": v1}));
    assert_eq!(r1["ok"], true, "{r1}");
    let err1 = stream
        .stderr_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("refresh error must flush on line 1 before EOF");
    assert!(err1.contains("没能重算冲突"), "{err1}");

    let r2 = stream.send(json!({"op": "publish", "change": c2, "commit": v2}));
    assert_eq!(r2["ok"], true, "{r2}");
    let err2 = stream
        .stderr_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("refresh error must flush on line 2 before EOF");
    assert!(err2.contains("没能重算冲突"), "{err2}");

    stream.finish();
}

#[test]
fn stream_closes_gone_worktree_change_on_next_line() {
    let lab = Lab::new("stream-close-gone");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);

    let mut stream = StreamProc::spawn(&lab, &[("AIGIT_NO_RUNNER", "1")]);
    let s1 = stream.send(json!({"op": "changes", "ids": [&change]}));
    assert_eq!(s1["changes"][0]["state"], "open", "{s1}");

    // Remove the worktree mid-stream; the next line must detect the worktree change and close it.
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );
    let s2 = stream.send(json!({"op": "changes", "ids": [&change]}));
    assert_eq!(
        s2["changes"][0]["state"], "closed",
        "worktree removed mid-stream must close its change on next line: {s2}"
    );
    assert_eq!(s2["changes"][0]["close_reason"], "gone", "{s2}");
    stream.finish();
}

#[test]
fn stream_queue_line_does_not_reconcile_and_defers_close_gone_to_changes() {
    let lab = Lab::new("stream-defer-gone");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);

    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );
    let mut stream = StreamProc::spawn(&lab, &[("AIGIT_NO_RUNNER", "1")]);
    let q = stream.send(json!({"op": "queue"}));
    assert_eq!(q["ok"], true, "{q}");

    // `op: "queue"` must not have stamped worktrees as checked; the following
    // `op: "changes"` still detects and closes the gone worktree.
    let s = stream.send(json!({"op": "changes", "ids": [&change]}));
    assert_eq!(s["changes"][0]["state"], "closed", "{s}");
    assert_eq!(s["changes"][0]["close_reason"], "gone", "{s}");
    stream.finish();
}
