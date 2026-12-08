//! Integration test harness driving the real `aigit` and `aigit-test` binaries
//! in isolated temporary git repositories.
#![allow(dead_code)]

mod path;
pub use path::test_path;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const AIGIT_TEST: &str = env!("CARGO_BIN_EXE_aigit-test");
pub const MAIN: &str = "refs/aigit/main";
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Locate the real `aigit` binary in the same target directory as `aigit-test`,
/// rebuilding it once per test process when sources change.
pub fn aigit_bin() -> &'static Path {
    aigit_plugin_kit::testing::aigit_bin(AIGIT_TEST)
}

/// The `aigit-readfs` binary next to `aigit-test`, rebuilt once per test process.
pub fn readfs_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(Path::new(AIGIT_TEST), "aigit-readfs", "aigit-readfs")
    })
}

/// The `aigit-agent` binary next to `aigit-test`, rebuilt once per test process.
pub fn agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(Path::new(AIGIT_TEST), "aigit-agent", "aigit-agent")
    })
}

pub struct RunOut {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub json: Value,
}

pub struct Lab {
    pub root: PathBuf,
    pub env: Vec<(String, String)>,
}

impl Lab {
    /// Create a fresh repository initialized with `aigit init` and `aigit-test` on PATH.
    pub fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-test-it-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n[aigit]\n\thookTimeout = 120\n";
        fs::write(root.join("gitconfig"), config).unwrap();

        // Put ONLY `aigit-test` into `<root>/bin` so `aigit-agent` is absent unless installed explicitly.
        let dst = root
            .join("bin")
            .join(format!("aigit-test{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(AIGIT_TEST, &dst).is_err() {
            fs::copy(AIGIT_TEST, &dst).unwrap();
        }

        let lab = Self { root, env: vec![] };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(&repo, "a/file.txt", "ok\n");
        lab.write(&repo, "b/file.txt", "ok\n");
        lab.write(&repo, "global.cfg", "v1\n");
        lab.write(&repo, "other.txt", "v1\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit_ok(&repo, &["init"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    pub fn data(&self) -> PathBuf {
        self.repo().join(".git").join("aigit")
    }

    pub fn test_state_dir(&self) -> PathBuf {
        self.data().join("test")
    }

    fn base_cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c.env("PATH", test_path([self.root.join("bin")]));
        for k in [
            "AIGIT_DIR",
            "AIGIT_EXE",
            "AIGIT_HOOK",
            "AIGIT_NESTED",
            "AIGIT_NO_RUNNER",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            c.env_remove(k);
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .base_cmd(Path::new("git"), dir)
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
            .base_cmd(Path::new("git"), dir)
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
        let mut c = self.base_cmd(aigit_bin(), dir);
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
            aigit_plugin_kit::testing::write_stdin(child.stdin.take().unwrap(), text.as_bytes());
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
        let mut c = self.base_cmd(Path::new(AIGIT_TEST), &self.repo().join(".git"));
        c.arg("on-event")
            .env("AIGIT_EXE", aigit_bin())
            .env("AIGIT_DIR", self.data())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        aigit_plugin_kit::testing::write_stdin(child.stdin.take().unwrap(), stdin.as_bytes());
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

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.aigit_ok(&self.repo(), &["connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn read(&self, dir: &Path, file: &str) -> String {
        fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    pub fn main(&self) -> String {
        self.git(&self.repo(), &["rev-parse", MAIN])
    }

    /// Edit `file` in `dir`, land synchronously, and return the resulting main commit.
    pub fn land_file(&self, dir: &Path, file: &str, content: &str) -> String {
        self.write(dir, file, content);
        let r = self.aigit_ok(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.main()
    }

    /// Drive the queue with `AIGIT_NO_RUNNER=1` until `entry_id` lands.
    /// Avoids racing a detached background runner that would make a single
    /// `queue run` return `running: true` before the commit reaches `main`.
    pub fn run_queue_until_landed(&self, entry_id: i64) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        self.wait_until(&format!("queue entry {entry_id} to land"), || {
            let _ = self.aigit_ok_env(&self.repo(), &["queue", "run"], &env);
            let ls = self.aigit_ok_env(&self.repo(), &["queue", "ls", "--all"], &env);
            ls["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| e["entry"].as_i64() == Some(entry_id))
                .is_some_and(|e| {
                    let state = e["state"].as_str().unwrap_or("");
                    assert!(
                        matches!(state, "queued" | "asking" | "landing" | "landed"),
                        "entry {entry_id} unexpected state: {e}"
                    );
                    state == "landed"
                })
        });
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

    /// Install a mock `aigit-agent` script into `<root>/bin/aigit-agent` that logs
    /// every invocation's cwd, arguments, and stdin into `<root>/agent.log`.
    pub fn install_mock_agent(&self) {
        let log = self.root.join("agent.log");
        let path = self.root.join("bin").join("aigit-agent");
        let script = format!(
            "#!/bin/sh\nstdin_data=$(cat | tr '\\n' ',')\nprintf 'cwd=%s args=%s stdin=%s\\n' \"$PWD\" \"$*\" \"$stdin_data\" >> '{}'\nexit 0\n",
            log.display()
        );
        fs::write(&path, script).unwrap();
        make_executable(&path);
    }

    /// Put the real `aigit-readfs` on `PATH`. Whether it can mount here
    /// (`aigit-readfs check`); tests that need it return when it cannot.
    pub fn install_readfs(&self) -> bool {
        let dst = self.root.join("bin").join("aigit-readfs");
        if fs::hard_link(readfs_bin(), &dst).is_err() {
            fs::copy(readfs_bin(), &dst).unwrap();
        }
        let ok = Command::new(&dst)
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
        aigit_plugin_kit::testing::wait_until(what, Duration::from_secs(30), done);
    }

    /// Wait until background worker has tested `target` commit and finished running.
    pub fn wait_tested(&self, target: &str) {
        self.wait_until(&format!("worker to finish testing {target}"), || {
            let st = self.test_status();
            st["last_tested"].as_str() == Some(target) && st["running"].is_null()
        });
    }
}

fn make_executable(path: &Path) {
    let _ = Command::new("chmod").args(["+x"]).arg(path).status();
}

impl Drop for Lab {
    fn drop(&mut self) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        let free = |path: PathBuf| fs::File::open(path).map_or(true, |f| f.try_lock().is_ok());
        let until = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0;
        while quiet < 2 && Instant::now() < until {
            let locks = [
                self.data().join("runner.lock"),
                self.data().join("queue.lock"),
                self.data().join("branch.lock"),
                self.data().join("spread.lock"),
                self.data().join("event.lock"),
                self.test_state_dir().join("worker.lock"),
            ];
            let all_free = locks.into_iter().all(free);
            quiet = if all_free { quiet + 1 } else { 0 };
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Whether expensive / long-running tests are enabled (`AIGIT_TEST_LONG=1`).
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG").is_ok_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        !v.is_empty() && v != "0" && v != "false" && v != "no"
    })
}

/// Proptest configuration scaled by test tier (`AIGIT_TEST_LONG=1` / `PROPTEST_CASES`).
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
    if !failed.is_empty() && failed.iter().all(|u| u["timed_out"] == true) {
        2
    } else {
        1
    }
}
