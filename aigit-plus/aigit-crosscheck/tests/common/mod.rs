//! 用真的 `aigit` 和 `aigit-crosscheck` 在临时仓库里跑场景。
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const CROSSCHECK: &str = env!("CARGO_BIN_EXE_aigit-crosscheck");
pub const MAIN: &str = "refs/aigit/main";
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-crosscheck` 在同一个目录里的 `aigit`；单独跑这个包的测试时现编一个。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(CROSSCHECK).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let ok = Command::new(cargo)
                .args(["build", "-p", "aigit", "--bin", "aigit"])
                .status()
                .expect("cargo build -p aigit --bin aigit");
            assert!(ok.success(), "cargo build -p aigit --bin aigit failed");
        }
        exe
    })
}

pub struct Lab {
    pub root: PathBuf,
}

impl Lab {
    /// 新仓库：`src/lib.rs` 里有 `old_helper` 和 `keep_me`，一个迁移、一张错误码表。
    pub fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "aigit-crosscheck-it-{}-{n}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("gitconfig"),
            "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let dst = root
            .join("bin")
            .join(format!("aigit-crosscheck{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(CROSSCHECK, &dst).is_err() {
            fs::copy(CROSSCHECK, &dst).unwrap();
        }
        let lab = Self { root };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(
            &repo,
            "src/lib.rs",
            "pub fn old_helper() {}\npub fn keep_me() {}\n",
        );
        lab.write(&repo, "src/main.rs", "fn main() {\n    keep_me();\n}\n");
        lab.write(&repo, "migrations/0001_init.sql", "create table t;\n");
        lab.write(&repo, "errors.txt", "E100 not found\nE200 denied\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit(&repo, &["init"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        let mut path = vec![self.root.join("bin")];
        let keep = |dir: &Path| {
            !["aigit", "aigit-agent", "aigit-test"].iter().any(|name| {
                dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
                    .is_file()
            })
        };
        path.extend(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|d| keep(d)),
        );
        c.env("PATH", std::env::join_paths(path).unwrap());
        for k in [
            "AIGIT_DIR",
            "AIGIT_EXE",
            "AIGIT_HOOK",
            "AIGIT_NESTED",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            c.env_remove(k);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.cmd(Path::new("git"), dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// `aigit --json <args>`，要求成功。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        self.aigit_with_env(dir, args, &[])
    }

    /// `aigit --json <args>`，带额外环境变量，要求成功。
    pub fn aigit_with_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let mut c = self.cmd(aigit_bin(), dir);
        c.arg("--json").args(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "aigit {args:?}: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).unwrap_or(Value::Null)
    }

    /// `aigit crosscheck <args> --json`，经 aigit 转给插件。
    pub fn crosscheck(&self, args: &[&str]) -> Value {
        let mut full = vec!["crosscheck"];
        full.extend_from_slice(args);
        let v = self.aigit(&self.repo(), &full);
        assert_eq!(v["ok"], true, "{v}");
        v
    }

    /// Run `aigit-crosscheck` directly with isolated lab environment and return stdout text.
    pub fn crosscheck_text(&self, args: &[&str]) -> String {
        let out = self
            .cmd(Path::new(CROSSCHECK), &self.repo())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "aigit-crosscheck {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    pub fn check(&self) -> Value {
        self.crosscheck(&["check"])
    }

    pub fn status(&self) -> Value {
        self.crosscheck(&["status"])
    }

    /// 还在的命中。
    pub fn active(&self) -> Vec<Value> {
        self.status()["hits"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["active"] == true)
            .cloned()
            .collect()
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.aigit(&self.repo(), &["connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn remove(&self, dir: &Path, file: &str) {
        fs::remove_file(dir.join(file)).unwrap();
    }

    /// 记下目录现在的版本，给出改动号。
    pub fn publish(&self, dir: &Path) -> String {
        self.aigit(dir, &["publish"]);
        let st = self.aigit(dir, &["status"]);
        st["status"]["change"]["id"].as_str().unwrap().to_string()
    }

    /// 在目录里落地，给出新的主干提交。
    pub fn land(&self, dir: &Path) -> String {
        let r = self.aigit(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.git(&self.repo(), &["rev-parse", MAIN])
    }

    /// 落地当前这一版但不关闭该工作目录的改动（模拟中途落地、目录接着改的窗口）。
    /// 关闭后台队列进程（`AIGIT_NO_RUNNER=1`）并确认入队条目落到主干后才返回，
    /// 避免和后台 `queue run` 抢锁导致条目尚未落地就继续。
    pub fn land_keep_open(&self, dir: &Path) -> String {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let enq = self.aigit_with_env(dir, &["land", "--no-wait"], &env);
        let entry_id = enq["entry"]["entry"]
            .as_i64()
            .unwrap_or_else(|| panic!("missing entry id: {enq}"));
        self.wait_until("queue entry landed", || {
            let _ = self.aigit_with_env(&self.repo(), &["queue", "run"], &env);
            let ls = self.aigit_with_env(&self.repo(), &["queue", "ls", "--all"], &env);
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
        self.git(&self.repo(), &["rev-parse", MAIN])
    }

    pub fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < until, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// 假的 `aigit-agent`：把每次的工作目录和参数记一行到 `<root>/agent.log`。
    pub fn install_mock_agent(&self) {
        let log = self.root.join("agent.log");
        let path = self.root.join("bin").join("aigit-agent");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf 'cwd=%s args=%s\\n' \"$PWD\" \"$*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        let _ = Command::new("chmod").arg("+x").arg(&path).status();
    }

    /// 假的 `aigit-agent`：遇到 `--text` 时失败（模拟单次 tell 失败），遇到 `--clear` 时成功并记日志。
    pub fn install_failing_tell_mock_agent(&self) {
        let log = self.root.join("agent.log");
        let path = self.root.join("bin").join("aigit-agent");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf 'cwd=%s args=%s\\n' \"$PWD\" \"$*\" >> '{}'\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--text\" ]; then exit 1; fi\ndone\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        let _ = Command::new("chmod").arg("+x").arg(&path).status();
    }

    /// 假的 `aigit-test`：返回指定的 `status --json` 内容。
    pub fn install_mock_test(&self, json_body: &str) {
        let path = self.root.join("bin").join("aigit-test");
        let body_file = self.root.join("mock-test-status.json");
        fs::write(&body_file, json_body).unwrap();
        fs::write(
            &path,
            format!("#!/bin/sh\ncat '{}'\nexit 0\n", body_file.display()),
        )
        .unwrap();
        let _ = Command::new("chmod").arg("+x").arg(&path).status();
    }

    pub fn crosscheck_with_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let mut c = self.cmd(Path::new(CROSSCHECK), dir);
        c.args(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "aigit-crosscheck {args:?}: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).unwrap_or(Value::Null)
    }

    pub fn agent_log(&self) -> String {
        fs::read_to_string(self.root.join("agent.log")).unwrap_or_default()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        let data = self.repo().join(".git/aigit");
        let free =
            |name: &str| fs::File::open(data.join(name)).map_or(true, |f| f.try_lock().is_ok());
        let until = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0;
        while quiet < 2 && Instant::now() < until {
            let locks = [
                "runner.lock",
                "queue.lock",
                "branch.lock",
                "spread.lock",
                "event.lock",
            ];
            let all = locks.iter().all(|name| free(name));
            quiet = if all { quiet + 1 } else { 0 };
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Wait until the wall-clock Unix second advances.
pub fn next_second() {
    let now_sec = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let start = now_sec();
    while now_sec() == start {
        std::thread::sleep(Duration::from_millis(20));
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
