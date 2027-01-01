//! Scenes for the core: a temporary repository with an aigit center and
//! work directories, the real binaries and native hook payloads.
#![allow(dead_code, unused_imports)]

mod helpers;
mod native;
pub mod replay;
mod subagent;
pub mod wake;
pub use aigit_test_kit::{
    WAIT_LIMIT, expensive, test_path, wait_center_idle, wait_for_ok, write_exec,
};
pub use helpers::*;
pub use native::*;
pub use subagent::Sub;

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The directory holding both programs.
pub fn bin_dir() -> PathBuf {
    let agent = PathBuf::from(aigit_test_kit::cargo_bin!("aigit-agent"));
    agent.parent().expect("bin dir").to_path_buf()
}

/// Log each operation when it is sent, including later requests on the same stream.
pub fn make_aigit_logger(dir: &Path, log_file: &Path) -> PathBuf {
    let wrapper = dir.join("aigit-log-wrap");
    write_exec(
        &wrapper,
        &format!(
            r#"#!/bin/sh
if [ "$1" = request ]; then
    while IFS= read -r body || [ -n "$body" ]; do
        printf 'request %s\n' "$body" >> '{log}'
        printf '%s\n' "$body"
    done | exec '{real}' "$@"
else
    printf '%s\n' "$*" >> '{log}'
    exec '{real}' "$@"
fi
"#,
            log = log_file.display(),
            real = bin_dir().join("aigit").display(),
        ),
    );
    wrapper
}

/// `aigit` is another package's program: let cargo rebuild it if its sources changed,
/// at most once per test process.
fn ensure_aigit() {
    aigit_test_kit::aigit_bin(aigit_test_kit::cargo_bin!("aigit-agent"));
}

pub struct Scene {
    pub root: PathBuf,
    pub home: PathBuf,
    pub repo: PathBuf,
}

impl Drop for Scene {
    /// Landings run in the background: let them finish first, so that
    /// nothing writes into the scene after it is removed.
    fn drop(&mut self) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        wait_center_idle(&self.data(), &[], Duration::from_secs(30));
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Scene {
    /// A repository with `f.txt`, `g.txt`, `src/lib.rs`, an aigit center,
    /// and work directories for `dirs`.
    pub fn new(label: &str, dirs: &[&str]) -> Scene {
        ensure_aigit();
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "aigit-agent-core-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        let scene = Scene { root, home, repo };
        scene.git(&scene.repo, &["init", "-q", "-b", "main"]);
        scene.git(&scene.repo, &["config", "user.name", "tester"]);
        scene.git(&scene.repo, &["config", "user.email", "t@example.com"]);
        fs::write(scene.repo.join("f.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(scene.repo.join("g.txt"), "g\n").unwrap();
        fs::write(scene.repo.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        scene.git(&scene.repo, &["add", "."]);
        scene.git(&scene.repo, &["commit", "-qm", "init"]);
        scene.aigit_quiet(&scene.repo, &["init"]);
        for (host, program) in adapters() {
            scene.config(
                &format!("aigit-agent.host.{host}.path"),
                program.to_str().unwrap(),
            );
        }
        for dir in dirs {
            scene.aigit_quiet(&scene.repo, &["connect", &format!("../{dir}")]);
        }
        scene.aigit_quiet(&scene.repo, &["queue", "run"]);
        scene.config("aigit-agent.turnEndWait", &WAIT_LIMIT.as_secs().to_string());
        scene
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn data(&self) -> PathBuf {
        self.repo.join(".git").join("aigit")
    }

    /// The scene's environment for any program a test starts in it.
    pub fn env(&self, cmd: &mut Command) {
        aigit_test_kit::test_cwd(cmd, &self.root);
        aigit_plugin_kit::aigit::clear_detached_env(cmd);
        cmd.env("PATH", test_path([bin_dir()]))
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("AIGIT_EXE")
            .env_remove("AIGIT_AGENT")
            .env_remove("AIGIT_AGENT_BIN")
            .env_remove("AIGIT_AGENT_REPLY")
            .env_remove("AIGIT_AGENT_LOG");
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(dir).args(args);
        self.env(&mut cmd);
        let out = cmd.output().expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn config(&self, key: &str, value: &str) {
        self.git(&self.repo, &["config", key, value]);
    }

    /// `aigit -C dir args… --json` with `AIGIT_NO_RUNNER=1`, parsed.
    pub fn aigit_quiet(&self, dir: &Path, args: &[&str]) -> Value {
        self.aigit_as(dir, args, &[])
    }

    pub fn aigit_as(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        cmd.arg("-C").arg(dir).args(args).arg("--json");
        self.env(&mut cmd);
        cmd.env("AIGIT_NO_RUNNER", "1").envs(env.iter().copied());
        let out = cmd.output().expect("run aigit");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "aigit {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// `aigit -C dir args… --json`, parsed.
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        cmd.arg("-C").arg(dir).args(args).arg("--json");
        self.env(&mut cmd);
        let out = cmd.output().expect("run aigit");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "aigit {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// `aigit agent args…` run in `dir`: through aigit, as other plugins do.
    pub fn agent(&self, dir: &Path, args: &[&str]) -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        cmd.arg("agent").args(args).current_dir(dir);
        self.env(&mut cmd);
        let out = cmd.output().expect("run aigit agent");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "aigit agent {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// Run the Claude hook with `payload`; the raw output.
    pub fn hook_raw(&self, payload: &Value) -> Output {
        let name = payload["hook_event_name"].as_str().unwrap_or("");
        self.host_hook("claude", name, payload)
    }

    /// Run the host adapter hook named `name` with `payload`; the raw output.
    pub fn host_hook(&self, host: &str, name: &str, payload: &Value) -> Output {
        let mut cmd = hook_command(host, name);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.env(&mut cmd);
        let mut child = cmd.spawn().expect("spawn host adapter");
        // `BeforeTool` hooks short-circuit without reading stdin unless test overrides are active.
        let may_close_early = matches!(name, "PreToolUse" | "tools/pre-execute");
        write_stdin(&mut child, payload.to_string().as_bytes(), may_close_early);
        child.wait_with_output().expect("wait host adapter")
    }

    /// Run the Claude hook; its JSON answer (`Null` when it said nothing).
    pub fn hook(&self, payload: &Value) -> Value {
        self.host_reply("claude", payload)
    }

    /// Run a native hook named by the payload and parse its optional JSON reply.
    pub fn host_reply(&self, host: &str, payload: &Value) -> Value {
        let name = payload["hook_event_name"].as_str().unwrap_or("");
        let out = self.host_hook(host, name, payload);
        assert!(out.status.success(), "{host} {name} failed: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(text.trim()).expect("hook output is JSON")
        }
    }

    /// The text of the additionalContext / block reason.
    pub fn said(answer: &Value) -> String {
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .or(answer["reason"].as_str())
            .unwrap_or("")
            .to_string()
    }

    pub fn write(&self, dir: &str, file: &str, text: &str) -> PathBuf {
        let path = self.dir(dir).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// The directory's agent wrote `file` with the Edit tool: the file is
    /// written, then PostToolUse runs. The hook's answer.
    pub fn edit(&self, dir: &str, session: &str, file: &str, text: &str) -> Value {
        let path = self.write(dir, file, text);
        self.hook(&post_tool(
            &self.dir(dir),
            session,
            "Edit",
            json!({"file_path": path}),
        ))
    }

    /// A tool that only reads (f.txt).
    pub fn read(&self, dir: &str, session: &str) -> Value {
        self.read_file(dir, session, "f.txt")
    }

    /// The Read tool read `file`.
    pub fn read_file(&self, dir: &str, session: &str, file: &str) -> Value {
        let input = json!({"file_path": self.dir(dir).join(file)});
        self.hook(&post_tool(&self.dir(dir), session, "Read", input))
    }

    /// The Bash tool ran `command` (the test has done what it does).
    pub fn bash(&self, dir: &str, session: &str, command: &str) -> Value {
        let mut payload = post_tool(&self.dir(dir), session, "Bash", json!({"command": command}));
        payload["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
        self.hook(&payload)
    }

    /// `PreToolUse` for a foreground `Bash` command with an explicit `tool_use_id`.
    pub fn pre_bash(&self, dir: &str, session: &str, tool_id: &str, command: &str) -> Value {
        let mut payload = base(&self.dir(dir), session, "PreToolUse");
        payload["tool_name"] = json!("Bash");
        payload["tool_use_id"] = json!(tool_id);
        payload["tool_input"] = json!({"command": command});
        self.hook(&payload)
    }

    /// Foreground `Bash` tool with matching `PreToolUse` + `PostToolUse` so check
    /// verification snapshots the pre-command version as a real host does.
    pub fn checked_bash(&self, dir: &str, session: &str, command: &str) -> Value {
        static CALL_SEQ: AtomicU64 = AtomicU64::new(0);
        let id = format!("chk-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed));
        self.pre_bash(dir, session, &id, command);
        let mut payload = post_tool(&self.dir(dir), session, "Bash", json!({"command": command}));
        payload["tool_use_id"] = json!(id);
        payload["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
        self.hook(&payload)
    }

    /// Stop. `background`: `None` leaves `background_tasks` out (unknown).
    pub fn stop(&self, dir: &str, session: &str, background: Option<usize>, active: bool) -> Value {
        let mut payload = base(&self.dir(dir), session, "Stop");
        payload["stop_hook_active"] = json!(active);
        if let Some(n) = background {
            let tasks: Vec<Value> = (0..n).map(|i| json!({"id": format!("t{i}")})).collect();
            payload["background_tasks"] = json!(tasks);
        }
        self.hook(&payload)
    }

    pub fn pre_edit(&self, dir: &str, session: &str, file: &str) -> Value {
        let input = json!({"file_path": self.dir(dir).join(file)});
        let mut payload = base(&self.dir(dir), session, "PreToolUse");
        payload["tool_name"] = json!("Edit");
        payload["tool_input"] = input;
        self.hook(&payload)
    }

    pub fn pre_read(&self, dir: &str, session: &str) -> Value {
        let mut payload = base(&self.dir(dir), session, "PreToolUse");
        payload["tool_name"] = json!("Read");
        payload["tool_input"] = json!({"file_path": self.dir(dir).join("f.txt")});
        self.hook(&payload)
    }

    pub fn session_start(&self, dir: &str, session: &str) -> Value {
        let mut payload = base(&self.dir(dir), session, "SessionStart");
        payload["source"] = json!("startup");
        self.hook(&payload)
    }

    pub fn prompt(&self, dir: &str, session: &str) -> Value {
        let mut payload = base(&self.dir(dir), session, "UserPromptSubmit");
        payload["prompt"] = json!("go on");
        self.hook(&payload)
    }

    pub fn session_end(&self, dir: &str, session: &str) -> Value {
        let mut payload = base(&self.dir(dir), session, "SessionEnd");
        payload["reason"] = json!("exit");
        self.hook(&payload)
    }

    /// The directory's `aigit status --json`.
    pub fn status(&self, dir: &str) -> Value {
        self.aigit(&self.dir(dir), &["status"])
    }

    /// The content of `file` on main.
    pub fn on_main(&self, file: &str) -> Option<String> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.repo)
            .args(["show", &format!("refs/aigit/main:{file}")]);
        self.env(&mut cmd);
        let out = cmd.output().unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Landing requests, newest first.
    pub fn queue(&self) -> Vec<Value> {
        let mut entries = self.aigit(&self.repo, &["queue", "ls", "--all"])["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        entries.sort_by_key(|e| -e["entry"].as_i64().unwrap_or(0));
        entries
    }

    /// Snapshot `queue ls --all --json` for polling/diagnostics without kicking runners.
    fn queue_snapshot(&self) -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        cmd.arg("-C")
            .arg(&self.repo)
            .args(["queue", "ls", "--all", "--json"]);
        self.env(&mut cmd);
        cmd.env("AIGIT_NO_RUNNER", "1");
        let Ok(out) = cmd.output() else {
            return Value::Null;
        };
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }

    /// Run `aigit -C repo queue run --json` and return its parsed answer.
    fn queue_run_snapshot(&self) -> Value {
        let mut cmd = Command::new(bin_dir().join("aigit"));
        cmd.arg("-C")
            .arg(&self.repo)
            .args(["queue", "run", "--json"]);
        self.env(&mut cmd);
        let Ok(out) = cmd.output() else {
            return Value::Null;
        };
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }

    /// Wait (up to [`WAIT_LIMIT`]) until no landing request is still open,
    /// `spread` has caught up idle work directories, and background center
    /// runners have released their locks.
    pub fn settle(&self) {
        wait_for_ok("queue to settle", || {
            let run = self.queue_run_snapshot();
            if run["running"] != false {
                return Err(format!("queue run={run}"));
            }
            let value = self.queue_snapshot();
            let busy = value["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|e| e["state"].as_str() == Some("queued"));
            if !busy {
                Ok(())
            } else {
                Err(format!("queue={value}"))
            }
        });
        wait_center_idle(&self.data(), &[], WAIT_LIMIT);
    }

    /// Wait until all due `on-event` plugin deliveries finish and center locks clear.
    pub fn drain_plugins(&self) {
        wait_for_ok("plugin run to finish", || {
            let out = self.aigit(&self.repo, &["plugin", "run"]);
            if out["running"] == false {
                Ok(())
            } else {
                Err(format!("plugin run={out}"))
            }
        });
        wait_center_idle(&self.data(), &[], WAIT_LIMIT);
    }

    /// The newest version of the directory's change.
    pub fn version(&self, dir: &str) -> String {
        self.status(dir)["status"]["version"]["commit"]
            .as_str()
            .expect("a version")
            .to_string()
    }

    /// The agent state file of a directory, as JSON.
    pub fn state_file(&self, dir: &str) -> PathBuf {
        let root = self.git(&self.dir(dir), &["rev-parse", "--show-toplevel"]);
        let key = aigit_agent::core::state::key(&root);
        self.data()
            .join("agent")
            .join("dirs")
            .join(format!("{key}.json"))
    }

    pub fn state(&self, dir: &str) -> Value {
        serde_json::from_slice(&fs::read(self.state_file(dir)).unwrap()).unwrap()
    }

    /// `aigit agent status --json`, the entry for `dir`.
    pub fn agent_status(&self, dir: &str) -> Value {
        let all = self.agent(&self.repo, &["status", "--json"]);
        let root = self.git(&self.dir(dir), &["rev-parse", "--show-toplevel"]);
        all["dirs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["dir"] == root.as_str())
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// A pre-land hook in the data directory: a shell script body.
    pub fn pre_land(&self, body: &str) {
        let path = self.data().join("hooks").join("pre-land");
        write_exec(path, &format!("#!/bin/sh\n{body}\n"));
    }
}

/// 检查程序明确答了不放行，原因是它自己的环境坏了。
pub const ENV_FAULT: &str =
    r#"cat > /dev/null; echo '{"decision":"deny","infra":true,"reason":"环境坏了"}'"#;

pub fn base(cwd: &Path, session: &str, event: &str) -> Value {
    json!({
        "session_id": session,
        "transcript_path": "/dev/null",
        "cwd": cwd,
        "hook_event_name": event,
    })
}

pub fn post_tool(cwd: &Path, session: &str, tool: &str, input: Value) -> Value {
    let mut payload = base(cwd, session, "PostToolUse");
    payload["tool_name"] = json!(tool);
    payload["tool_input"] = input;
    payload["tool_response"] = json!({"success": true});
    payload
}

/// Write `bytes` to a child process's piped stdin. When `may_close_early` is
/// true (e.g. a `BeforeTool` hook that short-circuits without reading stdin),
/// `BrokenPipe` is expected and ignored; otherwise any write error panics.
pub fn write_stdin(child: &mut std::process::Child, bytes: &[u8], may_close_early: bool) {
    let mut stdin = child.stdin.take().expect("child stdin");
    match stdin.write_all(bytes) {
        Ok(()) => {}
        Err(e) if may_close_early && e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => panic!("write child stdin failed: {e}"),
    }
}

/// Poll until `ok`, up to [`WAIT_LIMIT`] (120 seconds).
pub fn wait_for(what: &str, ok: impl FnMut() -> bool) {
    aigit_test_kit::wait_for(what, ok);
}

/// Proptest configuration scaled by test tier: uses `default_cases` normally,
/// `long_cases` when `AIGIT_TEST_LONG=1`, and honors explicit `PROPTEST_CASES`.
pub fn proptest_config(default_cases: u32, long_cases: u32) -> proptest::test_runner::Config {
    let mut c = proptest::test_runner::Config {
        failure_persistence: None,
        ..proptest::test_runner::Config::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        c.cases = if expensive() {
            long_cases
        } else {
            default_cases
        };
    }
    c
}
