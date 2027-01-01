//! `aigit request` (single and `--stream`) raw passthrough contract:
//! stamped center/config reopening, no pre-request align/close_gone/notice,
//! by default stdout flushed before `finish()`, `done()` after `finish()`, and unified
//! event cursor registration (`docs/core/commands.md`).

use crate::common;
use crate::common::Lab;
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
        Self::start(lab, envs, &[])
    }

    fn start(lab: &Lab, envs: &[(&str, &str)], flags: &[&str]) -> Self {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit"));
        cmd.current_dir(lab.repo())
            .args(["request", "--stream"])
            .args(flags)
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

    fn send_raw(&mut self, raw: &str) -> Value {
        let stdin = self.stdin.as_mut().expect("stdin still open");
        writeln!(stdin, "{raw}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "stream closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad json `{line}`: {e}"))
    }

    fn send(&mut self, mut req: Value) -> Value {
        if let Some(map) = req.as_object_mut() {
            map.entry("protocol").or_insert_with(|| json!(2));
        }
        self.send_raw(&req.to_string())
    }

    fn finish(self) {
        let _ = self.finish_stderr();
    }

    fn finish_stderr(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "stream exited with {status}");
        self.stderr_rx.iter().collect()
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
fn finished_stream_rereads_included_branch() {
    let lab = Lab::new("stream-include");
    let config = lab.root.join("branch.config");
    fs::write(&config, "[aigit]\nmain = main\n").unwrap();
    lab.git(
        &lab.repo(),
        &["config", "include.path", config.to_str().unwrap()],
    );
    lab.git(&lab.repo(), &["branch", "other"]);
    let mut stream = StreamProc::start(&lab, &[("AIGIT_NO_RUNNER", "1")], &["--after-finish"]);
    let first = stream.send(json!({"op": "main"}));
    assert_eq!(first["mirror"]["branch"], "main", "{first}");
    fs::write(&config, "[aigit]\nmain = other\n").unwrap();
    let second = stream.send(json!({"op": "main"}));
    let fresh = lab.request(json!({"op": "main"})).json;
    assert_eq!(fresh["mirror"]["branch"], "other", "{fresh}");
    assert_eq!(second["mirror"], fresh["mirror"], "{second}");
    stream.finish();
}

#[test]
fn finished_stream_notices_subscriber_in_included_config() {
    let lab = Lab::new("stream-include-event");
    install_keeper(&lab, "watch");
    lab.git(&lab.repo(), &["config", "--unset-all", "aigit.onEvent"]);
    let config = lab.root.join("events.config");
    fs::write(&config, "").unwrap();
    lab.git(
        &lab.repo(),
        &["config", "include.path", config.to_str().unwrap()],
    );
    let mut stream = StreamProc::start(&lab, &[], &["--after-finish"]);
    let first = stream.send(json!({"op": "main"}));
    let main = first["main"].as_str().unwrap();
    let change = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let ver = helper_version(&lab, change, main, "mid.txt", "mid\n");
    fs::write(&config, "[aigit]\nonEvent = watch\n").unwrap();
    let reply = stream.send(json!({"op": "publish", "change": change, "commit": ver}));
    assert_eq!(reply["ok"], true, "{reply}");
    lab.wait_until("subscriber in included config receives version", || {
        kept(&lab, "watch")
            .iter()
            .any(|e| e["kind"] == "version" && e["change"] == change)
    });
    stream.finish();
}

#[test]
fn finished_stream_sees_history_after_deepening() {
    let lab = Lab::new("stream-deepen");
    let repo = lab.repo();
    let parent = lab.main();
    let tree = lab.git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let next = git_stdin(&lab, &["commit-tree", &tree, "-p", &parent], "next\n");
    lab.git(&repo, &["update-ref", common::MAIN, &next, &parent]);
    let shallow = repo.join(".git/shallow");
    fs::write(&shallow, format!("{next}\n")).unwrap();
    let mut stream = StreamProc::start(&lab, &[("AIGIT_NO_RUNNER", "1")], &["--after-finish"]);
    let first = stream.send(json!({"op": "main"}));
    assert_eq!(first["mirror"]["state"], "apart", "{first}");
    fs::remove_file(shallow).unwrap();
    let second = stream.send(json!({"op": "main"}));
    let fresh = lab.request(json!({"op": "main"})).json;
    assert_eq!(fresh["mirror"]["state"], "behind", "{fresh}");
    assert_eq!(second["mirror"], fresh["mirror"], "{second}");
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

fn cli_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key=?1", [key], |r| r.get(0))
        .ok()
}

#[test]
fn request_passthrough_does_not_align_main_close_gone_or_notice_hooks() {
    let lab = Lab::new("req-raw-passthrough");
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);
    let m0 = lab.main();

    // Advance refs/aigit/main externally so refs/heads/main is behind.
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1, &m0]);
    // Leave a bogus `mainhook.json` that only `align_prepare` recovers.
    let journal = lab.data().join("mainhook.json");
    fs::write(
        &journal,
        json!({"branch": "refs/heads/main", "from": m0, "to": m1}).to_string(),
    )
    .unwrap();
    // Install `hooks/on-event` without running any normal command.
    let hook = lab.data().join("hooks").join("on-event");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    common::write_exec(&hook, "#!/bin/sh\ncat > /dev/null\n");
    // Remove worktree w1.
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );

    // Single-shot `aigit request` (with AIGIT_NO_RUNNER=1) must not align main,
    // recover mainhook.json, close gone change, or notice hooks/on-event.
    let ask_one = |req: Value| {
        let mut req = req;
        req["protocol"] = json!(2);
        lab.run(
            &repo,
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(&req.to_string()),
        )
    };
    let r_main = ask_one(json!({"op": "main"}));
    assert_eq!(r_main.code, 0, "{}", r_main.out);
    assert_eq!(r_main.json["main"], m1.as_str(), "{}", r_main.out);
    assert_eq!(r_main.json["mirror"]["at"], m0.as_str(), "{}", r_main.out);
    assert_eq!(lab.branch_main(), m0, "request must not align main branch");
    assert!(journal.exists(), "request must not recover mainhook.json");
    assert_eq!(
        cli_val(&lab, "event_seen:"),
        None,
        "request must not register hooks/on-event cursor before forwarding"
    );

    let r_ch = ask_one(json!({"op": "changes", "ids": [&change], "with": ["dir"]}));
    assert_eq!(r_ch.code, 0, "{}", r_ch.out);
    assert_eq!(r_ch.json["changes"][0]["state"], "open", "{}", r_ch.out);
    assert_eq!(r_ch.json["changes"][0]["dir"]["gone"], true, "{}", r_ch.out);

    // Same under `--stream`.
    let mut stream = StreamProc::spawn(&lab, &[("AIGIT_NO_RUNNER", "1")]);
    let s_q = stream.send(json!({"op": "queue"}));
    assert_eq!(s_q["ok"], true, "{s_q}");
    let s_ch = stream.send(json!({"op": "changes", "ids": [&change], "with": ["dir"]}));
    assert_eq!(s_ch["changes"][0]["state"], "open", "{s_ch}");
    assert_eq!(s_ch["changes"][0]["dir"]["gone"], true, "{s_ch}");
    assert_eq!(lab.branch_main(), m0);
    assert!(journal.exists());
    stream.finish();

    // A normal command (`aigit ls`) aligns main, recovers journal, notices hook, and closes gone.
    let _ = fs::remove_file(&journal);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.branch_main(), m1);
    assert!(cli_val(&lab, "event_seen:").is_some());
    let after = ask_one(json!({"op": "changes", "ids": [&change]}));
    assert_eq!(after.json["changes"][0]["state"], "closed", "{}", after.out);
    assert_eq!(
        after.json["changes"][0]["close_reason"], "gone",
        "{}",
        after.out
    );
}

#[test]
fn stream_bad_line_skips_finish_and_warnings_print_once_per_line() {
    // 1. Malformed JSON and bad protocol lines must NOT trigger `finish()` (even after center is open).
    let lab = Lab::new("stream-bad-no-finish");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    let m0 = lab.main();
    install_keeper(&lab, "ready");

    let mut stream = StreamProc::spawn(&lab, &[]);
    // Line 1 opens the center and emits an event; waiting for `ready` to receive it
    // proves Line 1's `finish()` has completed and `stream` is idle at `read_line()`.
    let probe_change = "cccccccccccccccccccccccccccccccc";
    let probe_ver = helper_version(&lab, probe_change, &m0, "probe.txt", "p\n");
    assert_eq!(
        stream.send(json!({"op": "publish", "change": probe_change, "commit": probe_ver}))["ok"],
        true
    );
    lab.wait_until("line 1 finish() delivered event", || {
        kept(&lab, "ready")
            .iter()
            .any(|e| e["kind"] == "version" && e["change"] == probe_change)
    });
    lab.settle();
    assert_eq!(lab.git(&w2, &["rev-parse", "HEAD"]), m0);

    // Advance refs/aigit/main externally (no runner kicked) so spread to `w2` is now owed.
    let _ = fs::remove_file(lab.data().join("queue.log"));
    let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext-m1"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1, &m0]);

    // Send malformed JSON and bad-protocol lines; a third bad line synchronizes
    // the loop so the first two iterations are guaranteed finished.
    let bad_json = stream.send_raw("{not json");
    assert_eq!(bad_json["ok"], false, "{bad_json}");
    let bad_proto = stream.send_raw(r#"{"protocol":999,"op":"main"}"#);
    assert_eq!(bad_proto["ok"], false, "{bad_proto}");
    let bad_sync = stream.send_raw("still-not-json");
    assert_eq!(bad_sync["ok"], false, "{bad_sync}");
    assert!(
        !lab.data().join("queue.log").exists(),
        "malformed/bad-protocol lines must not spawn background queue run"
    );
    assert_eq!(
        lab.git(&w2, &["rev-parse", "HEAD"]),
        m0,
        "malformed/bad-protocol lines must not kick runner via finish()"
    );

    // Next valid line DOES run `finish()`, kicking spread so `w2` catches up.
    assert_eq!(stream.send(json!({"op": "main"}))["ok"], true);
    lab.wait_until("valid line kicks spread", || {
        lab.git(&w2, &["rev-parse", "HEAD"]) == m1
    });
    stream.finish();
    lab.settle();

    // 2. With runner/finish enabled (no AIGIT_NO_RUNNER), a line that triggers a kernel warning
    //    must print the warning ONCE (not twice), proving `center.done()` runs AFTER `finish()`.
    let lab2 = Lab::new("stream-warn-once");
    let main = lab2.main();
    let c1 = "33333333333333333333333333333333";
    let v1 = helper_version(&lab2, c1, &main, "a.txt", "a\n");
    let mut s2 = StreamProc::spawn(&lab2, &[("AIGIT_TEST_ERRORPOINT", "conflict_refresh")]);
    let ans = s2.send(json!({"op": "publish", "change": c1, "commit": v1}));
    assert_eq!(ans["ok"], true, "{ans}");
    let stderr_lines = s2.finish_stderr();
    lab2.settle();
    let warn_count = stderr_lines
        .iter()
        .filter(|l| l.contains("没能重算冲突"))
        .count();
    assert_eq!(
        warn_count, 1,
        "each stream line must reconcile/warn once, got {warn_count}: {stderr_lines:?}"
    );
}

#[test]
fn plugin_add_records_cursor_for_immediate_request_and_missing_cursor_recovers() {
    let lab = Lab::new("req-plugin-cursor");
    let repo = lab.repo();
    install_keeper(&lab, "watch");
    assert!(
        cli_val(&lab, "event_seen:watch").is_some(),
        "aigit plugin add --on-event must record initial event_seen immediately"
    );

    // Immediately send a raw `aigit request` publish without any intermediate normal command.
    let change = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let main = lab.main();
    let ver = helper_version(&lab, change, &main, "x.txt", "x\n");
    let req = json!({"protocol": 2, "op": "publish", "change": change, "commit": ver}).to_string();
    let r = lab.run(&repo, &["request"], &[], Some(&req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    lab.wait_until(
        "watch receives event published right after plugin add",
        || {
            kept(&lab, "watch")
                .iter()
                .any(|e| e["kind"] == "version" && e["change"] == change)
        },
    );
    lab.settle();

    // Delete cli/state.db, then run `aigit plugin run` via `tell` without running `prepare`:
    // missing `event_seen` must be initialized by `ensure_noticed` (not silently skipped).
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = fs::remove_file(lab.data().join("cli").join(name));
    }
    assert_eq!(cli_val(&lab, "event_seen:watch"), None);
    // A raw `request` (with finish enabled) initializes the missing cursor via `events_due_for`.
    let r2 = lab.run(
        &repo,
        &["request"],
        &[],
        Some(&json!({"protocol": 2, "op": "main"}).to_string()),
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert!(
        cli_val(&lab, "event_seen:watch").is_some(),
        "events_due_for must initialize missing cursor instead of skipping"
    );
}
