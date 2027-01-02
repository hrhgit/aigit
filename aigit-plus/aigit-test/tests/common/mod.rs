//! Integration test harness driving the real `aigit` and `aigit-test` binaries
//! in isolated temporary git repositories.
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{
    MAIN_REF as MAIN, RunOut, TestRepo, WAIT_LIMIT, expensive, test_path, wait_center_idle,
};
use serde_json::Value;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub fn test_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-test")
}

/// Locate the real `aigit` binary in the same target directory as `aigit-test`,
/// rebuilding it once per test process when sources change.
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(test_bin())
}

/// The `aigit-run` that every command goes through, rebuilt once per test process.
pub fn run_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| aigit_test_kit::build_bin(Path::new(test_bin()), "aigit-run", "aigit-run"))
}

/// The `aigit-readfs` binary next to `aigit-test`, rebuilt once per test process.
pub fn readfs_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_test_kit::build_bin(Path::new(test_bin()), "aigit-readfs", "aigit-readfs")
    })
}

/// The `aigit-agent` binary next to `aigit-test`, rebuilt once per test process.
pub fn agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_test_kit::build_bin(Path::new(test_bin()), "aigit-agent", "aigit-agent")
    })
}

pub struct Lab {
    inner: TestRepo,
    pub env: Vec<(String, String)>,
}

impl Deref for Lab {
    type Target = TestRepo;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Lab {
    /// Create a fresh repository initialized with `aigit init` and `aigit-test` on PATH.
    pub fn new(name: &str) -> Self {
        let mut inner = TestRepo::new("aigit-test-it", name, test_bin());
        inner.append_gitconfig("[aigit]\n\thookTimeout = 120\n");
        // Put ONLY these into `<root>/bin` so `aigit-agent` is absent unless installed explicitly.
        inner.link_bin(test_bin(), "aigit-test");
        static FIX: OnceLock<PathBuf> = OnceLock::new();
        inner.link_bin(
            FIX.get_or_init(|| {
                aigit_test_kit::build_bin(Path::new(test_bin()), "aigit-fix", "aigit-fix")
            }),
            "aigit-fix",
        );
        inner.link_bin(run_bin(), "aigit-run");
        let worker_lock = inner.data_dir().join("test").join("worker.lock");
        inner.add_extra_lock(worker_lock);

        let lab = Self { inner, env: vec![] };
        let repo = lab.repo();
        lab.write(&repo, "a/file.txt", "ok\n");
        lab.write(&repo, "b/file.txt", "ok\n");
        lab.write(&repo, "global.cfg", "v1\n");
        lab.write(&repo, "other.txt", "v1\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab.config("aigit-fix.recheck.test", "v1");
        lab.aigit_ok(&repo, &["fix", "install"]);
        lab.config("aigit-run.before.test", "v1");
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    pub fn data(&self) -> PathBuf {
        self.inner.data_dir()
    }

    pub fn test_state_dir(&self) -> PathBuf {
        self.data().join("test")
    }

    pub fn start_session(&self, dir: &Path, host: &str, id: &str) -> PathBuf {
        let adapter = self.register_host(host);
        let payload = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": "startup",
            "cwd": dir,
            "session_id": id
        });
        let out = self.run_program(&adapter, dir, &[host], &[], Some(&payload.to_string()));
        assert_eq!(out.code, 0, "{out:?}");
        let prompt = serde_json::json!({"hook_event_name":"UserPromptSubmit", "session_id":id, "cwd":dir, "prompt":"edit"});
        let out = self.run_program(&adapter, dir, &[host], &[], Some(&prompt.to_string()));
        assert_eq!(out.code, 0, "{out:?}");
        adapter
    }

    pub fn register_host(&self, host: &str) -> PathBuf {
        let bin = "aigit-agent-hook".to_owned();
        let program = aigit_test_kit::build_bin(Path::new(test_bin()), "aigit-agent-hook", &bin);
        self.link_bin(aigit_bin(), "aigit");
        let adapter = self.link_bin(program, &bin);
        self.git(
            &self.repo(),
            &[
                "config",
                "--local",
                &format!("aigit-agent.host.{host}.path"),
                adapter.to_str().unwrap(),
            ],
        );
        adapter
    }

    fn base_cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = self.inner.command(program, dir);
        c.env_remove("AIGIT_NO_RUNNER")
            .env("AIGIT_INSTALL_ROOT", self.root.join("install"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env_remove("AIGIT_AGENT_BIN");
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .base_cmd(aigit_plugin_kit::platform::git_program(), dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    pub fn git_code(&self, dir: &Path, args: &[&str]) -> (i32, String) {
        let out = self
            .base_cmd(aigit_plugin_kit::platform::git_program(), dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = if out.status.success() {
            &out.stdout
        } else {
            &out.stderr
        };
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(text).trim_end().to_string(),
        )
    }

    /// Run `aigit --json <args>` in `dir` and assert exit 0.
    pub fn aigit_ok(&self, dir: &Path, args: &[&str]) -> Value {
        self.aigit_ok_env(dir, args, &[])
    }

    /// Run `aigit --json <args>` in `dir` with extra env vars and assert exit 0.
    pub fn aigit_ok_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let r = self.aigit_raw(dir, &full, envs, None);
        assert_eq!(r.code, 0, "aigit {args:?} failed: {} {}", r.out, r.err);
        r.json
    }

    /// Run `aigit <args>` verbatim (for external plugin commands like `aigit test status --json`).
    pub fn aigit_raw(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> RunOut {
        self.run_program(aigit_bin(), dir, args, envs, stdin)
    }

    pub fn run_program(
        &self,
        program: &Path,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> RunOut {
        let mut c = self.base_cmd(program, dir);
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        for (k, v) in envs {
            c.env(k, v);
        }
        let mut child = c.spawn().unwrap();
        if let Some(text) = stdin {
            aigit_test_kit::write_stdin(child.stdin.take().unwrap(), text.as_bytes());
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        RunOut {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
            out: stdout,
            err: stderr,
        }
    }

    /// Run `aigit test <args>` via `aigit` external subcommand dispatch.
    pub fn test_cmd(&self, args: &[&str]) -> RunOut {
        let mut full = vec!["test"];
        full.extend_from_slice(args);
        self.aigit_raw(&self.repo(), &full, &[], None)
    }

    /// `aigit run <options> -- <command>` in the repository. This test may itself
    /// run under `aigit run`, so say that these are not part of it.
    pub fn aigit_run(&self, options: &[&str], command: &[&str]) -> RunOut {
        self.aigit_run_in(&self.repo(), options, command)
    }

    pub fn aigit_run_in(&self, dir: &Path, options: &[&str], command: &[&str]) -> RunOut {
        let args = [&["run"], options, &["--"], command].concat();
        self.aigit_raw(dir, &args, &[("AIGIT_RUN_PARENT", "")], None)
    }

    /// Run `aigit test status --json` and return parsed JSON.
    pub fn test_status(&self) -> Value {
        let r = self.test_cmd(&["status", "--json"]);
        assert_eq!(r.code, 0, "test status failed: {} {}", r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    /// Run `aigit test run [--all] --json` and return parsed JSON.
    pub fn test_run(&self, all: bool) -> Value {
        let args: &[&str] = if all {
            &["run", "--all", "--json"]
        } else {
            &["run", "--json"]
        };
        let r = self.test_cmd(args);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
        assert_eq!(
            r.code,
            expected_run_code(&r.json),
            "test run exit code: {} {}",
            r.out,
            r.err
        );
        r.json
    }

    /// Run `aigit test <args>` (with `--json` among them) and check the exit code.
    pub fn test_run_args(&self, args: &[&str]) -> Value {
        let r = self.test_cmd(args);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
        assert_eq!(r.code, expected_run_code(&r.json), "{} {}", r.out, r.err);
        r.json
    }

    /// Invoke `aigit-test on-event` directly with JSONL `stdin` and measure return time.
    pub fn call_on_event(&self, stdin: &str) -> (RunOut, Duration) {
        let start = Instant::now();
        let mut c = self.base_cmd(Path::new(test_bin()), &self.repo().join(".git"));
        c.arg("on-event")
            .env("AIGIT_EXE", aigit_bin())
            .env("AIGIT_DIR", self.data())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        aigit_test_kit::write_stdin(child.stdin.take().unwrap(), stdin.as_bytes());
        let out = child.wait_with_output().unwrap();
        let elapsed = start.elapsed();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (
            RunOut {
                code: out.status.code().unwrap_or(-1),
                json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
                out: stdout,
                err: stderr,
            },
            elapsed,
        )
    }

    pub fn read(&self, dir: &Path, file: &str) -> String {
        fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    pub fn main(&self) -> String {
        self.main_commit()
    }

    /// Wait until background queue runner, branch alignment, and `spread` settle.
    pub fn settle(&self) {
        self.wait_until_ok("queue runner to settle", || {
            let r = self.aigit_ok_env(&self.repo(), &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")]);
            if r["running"] == false {
                Ok(())
            } else {
                Err(r)
            }
        });
        wait_center_idle(&self.data(), &[], WAIT_LIMIT);
    }

    /// Wait until all due `on-event` plugin deliveries finish and center locks clear.
    pub fn drain_plugins(&self) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        self.wait_until_ok("plugin run to finish", || {
            let r = self.aigit_ok_env(&self.repo(), &["plugin", "run"], &env);
            if r["running"] == false {
                Ok(())
            } else {
                Err(r)
            }
        });
        wait_center_idle(&self.data(), &[], WAIT_LIMIT);
    }

    /// Edit `file` in `dir`, land synchronously, settle background runner, and return the new main commit.
    pub fn land_file(&self, dir: &Path, file: &str, content: &str) -> String {
        self.write(dir, file, content);
        let r = self.aigit_ok(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.settle();
        self.main()
    }

    /// Drive the queue with `AIGIT_NO_RUNNER=1` until `entry_id` lands.
    /// Avoids racing a detached background runner that would make a single
    /// `queue run` return `running: true` before the commit reaches `main`.
    pub fn run_queue_until_landed(&self, entry_id: i64) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        self.wait_until(&format!("queue entry {entry_id} to land"), || {
            let run = self.aigit_ok_env(&self.repo(), &["queue", "run"], &env);
            let ls = self.aigit_ok_env(&self.repo(), &["queue", "ls", "--all"], &env);
            run["running"] == false
                && ls["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|e| e["entry"].as_i64() == Some(entry_id))
                    .is_some_and(|e| {
                        let state = e["state"].as_str().unwrap_or("");
                        assert!(
                            matches!(state, "queued" | "landed"),
                            "entry {entry_id} unexpected state: {e}"
                        );
                        state == "landed"
                    })
        });
        wait_center_idle(&self.data(), &[], WAIT_LIMIT);
    }

    /// Edit `file` in `dir`, request `--no-wait` landing with `AIGIT_NO_RUNNER=1`,
    /// and drive the queue until landed (keeping `state.change` visible in
    /// `aigit dirs --json`, like `aigit-agent`).
    pub fn land_keep_change(&self, dir: &Path, file: &str, content: &str) -> String {
        self.write(dir, file, content);
        let enq = self.aigit_ok_env(dir, &["land", "--no-wait"], &[("AIGIT_NO_RUNNER", "1")]);
        let id = enq["entry"]["entry"]
            .as_i64()
            .unwrap_or_else(|| panic!("missing entry id: {enq}"));
        self.run_queue_until_landed(id);
        // `AIGIT_NO_RUNNER=1` suppresses automatic `plugin::kick`, so deliver
        // pending events here for tests that installed `aigit-test` onEvent.
        self.wait_until("plugin events delivered", || {
            self.aigit_ok_env(
                &self.repo(),
                &["plugin", "run"],
                &[("AIGIT_NO_RUNNER", "1")],
            )["running"]
                == false
        });
        self.main()
    }

    /// Answer the scheduler's identity lookup separately from the log of
    /// notifications and other actions checked by the delivery tests.
    pub fn install_mock_agent(&self) {
        self.write_exec(self.bin_dir.join("aigit-agent"), r#"#!/bin/sh
case "$1" in
  whoami) echo '{"ok":true,"agent":"mock/session"}' ;;
  files) echo '{"ok":true,"files":[]}' ;;
  sessions) printf '{"ok":true,"sessions":[{"session":"mock/session","dir":"%s","phase":"idle","last":1}]}' "$PWD" ;;
  say|recall)
    if [ "$2" = --input ]; then
        input=$(cat)
        printf 'cwd=%s args=%s stdin=%s\n' "$PWD" "$1" "$input" >> "$HOME/agent.log"
        printf '{"ok":true,"protocol":1,"results":%s}' "$(printf %s "$input" | sed 's/^{"items"://; s/}$//; s/"key":/"ok":true,"key":/g')"
        exit 0
    fi
    printf 'cwd=%s args=%s\n' "$PWD" "$*" >> "$HOME/agent.log"
    printf '{"ok":true,"messages":[{"from":"fix","key":null,"state":"waiting","origin":{"dir":"%s"}}]}' "$PWD" ;;
  messages) echo '{"ok":true,"messages":[]}' ;;
  *) echo '{"ok":true}' ;;
esac"#);
    }

    pub fn fix_messages(&self, dir: &Path) -> Vec<Value> {
        let result = self.aigit_ok(dir, &["agent", "messages"]);
        let top = self.git(dir, &["rev-parse", "--show-toplevel"]);
        result["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["origin"]["dir"] == top && m["from"] == "fix" && m["state"] == "waiting")
            .cloned()
            .collect()
    }

    pub fn fix_job(&self, message: &Value) -> Value {
        let state: Value =
            serde_json::from_slice(&fs::read(self.data().join("fix/state.json")).unwrap()).unwrap();
        state["jobs"]
            .as_object()
            .unwrap()
            .values()
            .find(|job| {
                job["tell_dir"] == message["origin"]["dir"] && job["sent_key"] == message["key"]
            })
            .unwrap_or_else(|| panic!("missing sender for {message}: {state}"))
            .clone()
    }

    /// Put the real `aigit-readfs` on `PATH`. Whether it can mount here
    /// (`aigit-readfs check`); tests that need it return when it cannot.
    pub fn install_readfs(&self) -> bool {
        let dst = self.link_bin(readfs_bin(), "aigit-readfs");
        let ok = self
            .base_cmd(&dst, &self.repo())
            .arg("check")
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok {
            eprintln!("aigit-readfs cannot mount here: skipped");
        }
        ok
    }

    pub fn agent_log(&self) -> String {
        fs::read_to_string(self.root.join("agent.log")).unwrap_or_default()
    }

    pub fn wait_until(&self, what: &str, done: impl FnMut() -> bool) {
        aigit_test_kit::wait_for(what, done);
    }

    pub fn wait_until_ok<T, E: std::fmt::Display>(
        &self,
        what: &str,
        check: impl FnMut() -> Result<T, E>,
    ) -> T {
        aigit_test_kit::wait_for_ok(what, check)
    }

    /// Wait until background worker has tested `target` commit and finished running.
    pub fn wait_tested(&self, target: &str) {
        self.wait_until_ok(&format!("worker to finish testing {target}"), || {
            let st = self.test_status();
            if st["last_tested"].as_str() == Some(target) && st["running"].is_null() {
                Ok(())
            } else {
                Err(st)
            }
        });
    }
}

/// Exit code `aigit test run` should return for its JSON report:
/// 0 passed, 1 failed, 2 not tested (skipped or every failing unit timed out).
pub fn expected_run_code(r: &Value) -> i32 {
    if r["skipped"] == true {
        return 2;
    }
    if r["passed"] == true {
        return 0;
    }
    let units = r["units"].as_array().cloned().unwrap_or_default();
    let failed: Vec<&Value> = units.iter().filter(|u| u["state"] != "pass").collect();
    if !failed.is_empty()
        && failed
            .iter()
            .all(|u| u["timed_out"] == true || u["not_run"] == true)
    {
        2
    } else {
        1
    }
}
