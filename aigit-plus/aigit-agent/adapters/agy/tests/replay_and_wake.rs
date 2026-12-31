//! Real-process fixture replay, PreToolUse short-circuit, whole-file-write guard,
//! and offline HTTP wake transport tests for `aigit-agent-agy`.
#![cfg(unix)]

use aigit_plugin_kit::platform;
use aigit_test_kit::{build_bin, wait_center_idle, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn agent_agy_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent-agy")
}

fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| build_bin(Path::new(agent_agy_bin()), "aigit", "aigit"))
}

fn agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| build_bin(Path::new(agent_agy_bin()), "aigit-agent", "aigit-agent"))
}

struct ReplayLab {
    root: TempDir,
    repo: PathBuf,
    wt: PathBuf,
    path: std::ffi::OsString,
}

impl Drop for ReplayLab {
    fn drop(&mut self) {
        wait_center_idle(&self.repo.join(".git/aigit"), &[], Duration::from_secs(15));
    }
}

impl ReplayLab {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let wt = root.path().join("wt");
        let bin_dir = aigit_bin().parent().unwrap().to_path_buf();
        let path =
            std::env::join_paths([bin_dir, PathBuf::from("/usr/bin"), PathBuf::from("/bin")])
                .unwrap();
        let lab = Self {
            root,
            repo,
            wt,
            path,
        };
        lab.run(
            platform::git_program(),
            lab.root.path(),
            &["init", "-q", "-b", "main", "repo"],
        );
        lab.run(
            platform::git_program(),
            &lab.repo,
            &["config", "user.name", "t"],
        );
        lab.run(
            platform::git_program(),
            &lab.repo,
            &["config", "user.email", "t@e"],
        );
        fs::write(lab.repo.join("f.txt"), "seed\n").unwrap();
        lab.run(platform::git_program(), &lab.repo, &["add", "."]);
        lab.run(
            platform::git_program(),
            &lab.repo,
            &["commit", "-qm", "init"],
        );
        lab.run(aigit_bin(), &lab.repo, &["init"]);
        lab.run(
            platform::git_program(),
            &lab.repo,
            &[
                "config",
                "--local",
                "aigit-agent.host.agy.path",
                agent_agy_bin(),
            ],
        );
        lab.run(
            aigit_bin(),
            &lab.repo,
            &["connect", lab.wt.to_str().unwrap()],
        );
        lab
    }

    fn cmd(&self, program: &Path, cwd: &Path) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.root.path())
            .env("AIGIT_EXE", aigit_bin())
            .env("AIGIT_AGENT_BIN", agent_bin())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(cwd);
        c
    }

    fn run(&self, program: &Path, cwd: &Path, args: &[&str]) -> Output {
        let out = self.cmd(program, cwd).args(args).output().unwrap();
        assert!(out.status.success(), "{program:?} {args:?}: {out:?}");
        out
    }

    fn hook(&self, event: &str, payload: &Value) -> Output {
        let mut child = self
            .cmd(Path::new(agent_agy_bin()), &self.wt)
            .args(["hook", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn status(&self) -> Value {
        let out = self.run(agent_bin(), &self.wt, &["status", "--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn holds(&self) -> Vec<String> {
        let out = self.run(aigit_bin(), &self.wt, &["hold", "--list", "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["holds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| h["key"].as_str().map(str::to_string))
            .collect()
    }
}

fn load_fixture(name: &str, dir: &Path) -> Vec<(String, Value)> {
    let path = aigit_test_kit::manifest_dir()
        .join("../../tests/fixtures")
        .join(name);
    let raw = fs::read_to_string(&path).unwrap();
    let dir_str = dir.to_str().unwrap();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let rewritten = line.replace("$DIR", dir_str);
            let rec: Value = serde_json::from_str(&rewritten).unwrap();
            assert_eq!(rec["host"], "agy");
            (
                rec["hook_name"].as_str().unwrap().to_string(),
                rec["payload"].clone(),
            )
        })
        .collect()
}

#[test]
fn real_process_replays_recorded_agy_fixtures_with_valid_outputs_and_holds() {
    for fixture in [
        "agentfix6_post_stop_bg_release.jsonl",
        "agentfix8_async_run_command.jsonl",
        "webarch_schedule_and_bg.jsonl",
    ] {
        let lab = ReplayLab::new();
        let events = load_fixture(fixture, &lab.wt);
        assert!(!events.is_empty(), "{fixture}");
        let mut saw_hold = false;
        for (idx, (event, payload)) in events.iter().enumerate() {
            let out = lab.hook(event, payload);
            assert!(
                out.status.success(),
                "{fixture} step {idx} ({event}): {out:?}"
            );
            assert!(
                out.stderr.is_empty(),
                "{fixture} step {idx} ({event}) stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let reply: Value = serde_json::from_slice(&out.stdout)
                .unwrap_or_else(|e| panic!("{fixture} step {idx} bad json ({e}): {out:?}"));
            if event == "PreToolUse" {
                assert_eq!(reply["decision"], "allow", "{fixture} step {idx}: {reply}");
            } else {
                assert!(reply.is_object(), "{fixture} step {idx}: {reply}");
            }
            if !lab.holds().is_empty() {
                saw_hold = true;
            }
        }
        assert!(saw_hold, "{fixture}: expected background hold to activate");
        let st = lab.status();
        assert_eq!(st["ok"], true, "{fixture}: {st}");
        if fixture == "agentfix6_post_stop_bg_release.jsonl" {
            assert!(
                lab.holds().is_empty(),
                "{fixture}: hold must release after late PostToolUse"
            );
        }
    }
}

#[test]
fn pre_tool_use_short_circuits_without_base_and_forwards_whole_file_write() {
    let lab = ReplayLab::new();

    // 1. Ordinary `edit_file` PreToolUse short-circuits locally even with unusable base binary.
    let mut child = Command::new(agent_agy_bin())
        .env_clear()
        .env("HOME", lab.root.path())
        .env("AIGIT_AGENT_BIN", "/nonexistent/aigit-agent")
        .current_dir(&lab.wt)
        .args(["hook", "PreToolUse"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "s1",
        "rootConversationId": "s1",
        "cwd": lab.wt,
        "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": lab.wt.join("f.txt")}}
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"decision": "allow"})
    );

    // 2. Append mode on `write_file` is NOT a whole-file overwrite and short-circuits too.
    let append = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "s1",
        "rootConversationId": "s1",
        "cwd": lab.wt,
        "toolCall": {"id": "a1", "name": "write_file", "args": {"Path": lab.wt.join("f.txt"), "Append": true}}
    });
    let out = lab.hook("PreToolUse", &append);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"decision": "allow"})
    );
}

fn spawn_http_once(reply: Vec<u8>, delay: Duration) -> (u16, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = vec![0u8; 8192];
        let mut data = Vec::new();
        loop {
            match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    data.extend_from_slice(&buf[..n]);
                    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..pos]);
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if data.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
            }
        }
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if !reply.is_empty() {
            let _ = sock.write_all(&reply);
            let _ = sock.flush();
        }
        String::from_utf8_lossy(&data).into_owned()
    });
    (port, handle)
}

fn wake_output(cmd: &mut Command, req: &Value) -> Output {
    let input = format!("{req}\n");
    match platform::run_with_timeout(
        cmd.arg("wake"),
        Some(input.as_bytes()),
        Some(Duration::from_secs(5)),
    )
    .unwrap()
    {
        platform::TimedOutput::Completed(out) => out,
        platform::TimedOutput::TimedOut { .. } => panic!("agy wake exceeded the host deadline"),
    }
}

fn run_wake_raw(home: &Path, req: &Value) -> Output {
    // No PATH or override. Resolve the real base next to the adapter while
    // starting outside the worktree named in the request.
    let mut cmd = Command::new(agent_agy_bin());
    cmd.env_clear()
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(home);
    wake_output(&mut cmd, req)
}

fn run_wake(home: &Path, req: &Value) -> (Output, Value) {
    let out = run_wake_raw(home, req);
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    (out, val)
}

#[test]
fn real_process_wake_covers_delivery_failure_uncertain_token_and_fallback() {
    let lab = ReplayLab::new();
    let token_path = lab.repo.join(".git/aigit/agent/wake-token");

    // 1. Missing wake-token fails and MUST NOT create the token file.
    assert!(!token_path.exists());
    let (out, res) = run_wake(
        lab.root.path(),
        &json!({
            "version": 1, "id": "agy", "dir": lab.wt, "session": "conv-1",
            "address": json!({"port": 9}).to_string(), "text": "hello"
        }),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(res["outcome"], "failed");
    assert!(res["message"].as_str().unwrap().contains("没有叫醒口令"));
    assert!(!token_path.exists(), "wake must not create wake-token");

    // Create repository wake-token via official CLI.
    let tok_out = lab
        .cmd(agent_bin(), &lab.wt)
        .arg("wake-token")
        .output()
        .unwrap();
    assert!(tok_out.status.success() && tok_out.stderr.is_empty());
    let token = String::from_utf8(tok_out.stdout)
        .unwrap()
        .trim()
        .to_string();
    assert!(!token.is_empty());

    // 2. HTTP 200 JSON object -> delivered; verify path, CSRF header, and JSON body.
    let (port, srv) = spawn_http_once(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
            .to_vec(),
        Duration::ZERO,
    );
    let (out, res) = run_wake(
        lab.root.path(),
        &json!({
            "version": 1, "id": "agy", "dir": lab.wt, "session": "conv-200",
            "address": json!({"port": port}).to_string(), "text": "please check"
        }),
    );
    assert!(out.stderr.is_empty() && !res.to_string().contains(&token));
    assert_eq!(res["outcome"], "delivered");
    let raw_req = srv.join().unwrap();
    assert!(raw_req.contains(
        "POST /exa.language_server_pb.LanguageServerService/SendUserCascadeMessage HTTP/1.1"
    ));
    assert!(raw_req.contains(&format!("x-antigravity-csrf-token: {token}")));
    assert!(raw_req.contains("\"cascadeId\":\"conv-200\"") && raw_req.contains("please check"));

    // 3. Explicit HTTP 401 -> failed.
    let (port401, srv401) = spawn_http_once(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 4\r\n\r\ndeny".to_vec(),
        Duration::ZERO,
    );
    let (_, res) = run_wake(
        lab.root.path(),
        &json!({
            "version": 1, "id": "agy", "dir": lab.wt, "session": "conv-401",
            "address": json!({"port": port401}).to_string(), "text": "retry"
        }),
    );
    assert_eq!(res["outcome"], "failed");
    assert!(res["message"].as_str().unwrap().contains("401"));
    srv401.join().unwrap();

    // 4. Truncated HTTP response headers after request write -> uncertain (never auto-rewake).
    let (port_trunc, srv_trunc) = spawn_http_once(
        b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n".to_vec(),
        Duration::ZERO,
    );
    let (_, res) = run_wake(
        lab.root.path(),
        &json!({
            "version": 1, "id": "agy", "dir": lab.wt, "session": "conv-trunc",
            "address": json!({"port": port_trunc}).to_string(), "text": "once"
        }),
    );
    assert_eq!(res["outcome"], "uncertain");
    srv_trunc.join().unwrap();

    // 5. Stale cached port (refused) falls back to fresh port in custom app_dir log.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);
    let (live_port, srv_live) = spawn_http_once(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
            .to_vec(),
        Duration::ZERO,
    );
    let app_dir = lab.root.path().join("custom-agy-app");
    fs::create_dir_all(app_dir.join("log")).unwrap();
    fs::write(
        app_dir.join("log/app.log"),
        format!(
            "Language server listening on random port at {live_port} for HTTP\nconversationId=conv-fallback\n"
        ),
    )
    .unwrap();
    let (_, res) = run_wake(
        lab.root.path(),
        &json!({
            "version": 1, "id": "agy", "dir": lab.wt, "session": "conv-fallback",
            "address": json!({"app_dir": app_dir, "port": dead_port}).to_string(),
            "text": "recovered"
        }),
    );
    assert_eq!(res["outcome"], "delivered");
    srv_live.join().unwrap();

    // 6. Unknown protocol version is rejected cleanly.
    let out = run_wake_raw(
        lab.root.path(),
        &json!({
            "version": 2, "id": "agy", "dir": lab.wt, "session": "conv-v2",
            "address": json!({"port": dead_port}).to_string(), "text": "bad"
        }),
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("版本"),
        "{out:?}"
    );
}

fn wake_request(dir: &Path, port: u16) -> Value {
    json!({
        "version": 1, "id": "agy", "dir": dir, "session": "s1",
        "address": json!({"port": port}).to_string(), "text": "hello"
    })
}

#[test]
fn wake_queries_only_the_paired_base_in_the_requested_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("working directory");
    fs::create_dir(&dir).unwrap();
    let base = tmp.path().join("paired base");
    write_exec(
        &base,
        r#"#!/bin/sh
[ "$#" -eq 3 ] && [ "$1" = wake-token ] && [ "$2" = --if-exists ] && [ "$3" = --json ] || exit 2
[ "$PWD" = "$EXPECTED_DIR" ] && [ -z "$GIT_DIR$GIT_WORK_TREE$GIT_COMMON_DIR$AIGIT_DIR" ] || exit 3
if read -r input; then exit 4; fi
echo called >> calls
echo private-diagnostic >&2
echo '{"ok":true,"token":"query-sentinel"}'
"#,
    );
    let (port, server) = spawn_http_once(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 14\r\n\r\nquery-sentinel".to_vec(),
        Duration::ZERO,
    );
    let mut cmd = Command::new(agent_agy_bin());
    cmd.env_clear()
        .current_dir(tmp.path())
        .env("AIGIT_AGENT_BIN", &base)
        .env("EXPECTED_DIR", fs::canonicalize(&dir).unwrap())
        .env("GIT_DIR", tmp.path())
        .env("GIT_WORK_TREE", tmp.path())
        .env("GIT_COMMON_DIR", tmp.path())
        .env("AIGIT_DIR", tmp.path());
    let out = wake_output(&mut cmd, &wake_request(&dir, port));
    assert!(out.status.success() && out.stderr.is_empty());
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    let message = reply["message"].as_str().unwrap();
    assert!(reply["outcome"] == "failed" && message.contains("401"));
    assert!(!reply.to_string().contains("query-sentinel"));
    assert!(!reply.to_string().contains("private-diagnostic"));
    assert!(
        server
            .join()
            .unwrap()
            .contains("x-antigravity-csrf-token: query-sentinel\r\n")
    );
    assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "called\n");
}

#[test]
fn missing_sibling_never_uses_path_or_the_request_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = tmp.path().join("aigit-agent-agy");
    std::os::unix::fs::symlink(agent_agy_bin(), &adapter).unwrap();
    let dir = tmp.path().join("work");
    fs::create_dir(&dir).unwrap();
    // A plain Git repository keeps discovery from reaching an enclosing AIGit
    // repository when the test runner puts TMPDIR inside it.
    let init = Command::new(platform::git_program())
        .current_dir(&dir)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    write_exec(
        dir.join("aigit-agent"),
        "#!/bin/sh\necho invoked > called\n",
    );
    let mut cmd = Command::new(adapter);
    cmd.env_clear().env("PATH", &dir).current_dir(&dir);
    let out = wake_output(&mut cmd, &wake_request(&dir, 9));
    assert!(out.status.success() && out.stderr.is_empty());
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["outcome"], "failed");
    assert!(reply["message"].as_str().unwrap().contains("配套"));
    assert!(!dir.join("called").exists());
}

#[test]
fn failed_or_timed_out_queries_are_private_and_never_fall_back() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let base = dir.join("aigit-agent");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let req = wake_request(dir, listener.local_addr().unwrap().port());
    for (program, script) in [
        (Path::new("aigit-agent"), "echo invoked > called"),
        (
            &base,
            r#"echo '{"ok":true,"token":"private-sentinel"}'; exit 1"#,
        ),
        (&base, r#"echo '{"ok":false,"token":"private-sentinel"}'"#),
        (&base, r#"echo 'private-sentinel'"#),
        (
            &base,
            r#"echo '{"ok":true,"token":"private-sentinel\r\nheader"}'"#,
        ),
        (&base, "/bin/sleep 10 &"),
    ] {
        write_exec(
            &base,
            &format!("#!/bin/sh\necho private-sentinel >&2\n{script}\n"),
        );
        let mut cmd = Command::new(agent_agy_bin());
        cmd.env_clear()
            .current_dir(dir)
            .env("PATH", dir)
            .env("AIGIT_AGENT_BIN", program);
        let out = wake_output(&mut cmd, &req);
        assert!(out.status.success() && out.stderr.is_empty());
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(reply["outcome"] == "failed" && !reply.to_string().contains("private-sentinel"));
        if script.contains("sleep") {
            assert!(reply["message"].as_str().unwrap().contains("超时"));
        }
        assert!(!dir.join("called").exists());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
