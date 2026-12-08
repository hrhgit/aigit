//! 在临时仓库里用真的 `aigit` 和 `aigit-bigfile` 跑场景。`aigit-agent` 是一个假的脚本，
//! 把每次 `aigit agent …` 的参数记进 `agent.log`，回答 `{"ok":true}`。
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const BIGFILE: &str = env!("CARGO_BIN_EXE_aigit-bigfile");
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-bigfile` 同一个构建目录里的 `aigit`；单独跑这个包的测试时先编出来。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(BIGFILE).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let ok = Command::new(cargo)
                .args(["build", "-p", "aigit", "--bin", "aigit"])
                .status()
                .expect("cargo build");
            assert!(ok.success(), "cargo build -p aigit --bin aigit failed");
        }
        exe
    })
}

pub struct Out {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub json: Value,
}

pub struct Lab {
    pub root: PathBuf,
}

impl Lab {
    /// 一个 `aigit init` 过的仓库，PATH 上有 `aigit-bigfile`，登记好了。
    pub fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "aigit-bigfile-it-{}-{n}-{name}",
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
            .join(format!("aigit-bigfile{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(BIGFILE, &dst).is_err() {
            fs::copy(BIGFILE, &dst).unwrap();
        }
        let lab = Self { root };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(&repo, "README.md", "# demo\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit(&repo, &["--json", "init"]);
        let r = lab.bigfile(&["install", "--json"]);
        assert_eq!(r.json["changed"], true, "{} {}", r.out, r.err);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn command(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        // 外面 PATH 上的 aigit 插件（协作用的那一份 aigit-agent 这类）不带进来。
        let mut path = vec![self.root.join("bin")];
        path.extend(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|d| !d.join("aigit-agent").exists() && !d.join("aigit").exists()),
        );
        c.env("PATH", std::env::join_paths(path).unwrap());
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
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .command(Path::new("git"), dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    pub fn run(&self, dir: &Path, args: &[&str], stdin: Option<&str>) -> Out {
        let mut c = self.command(aigit_bin(), dir);
        c.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = c.spawn().unwrap();
        if let Some(text) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        Out {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
            out: stdout,
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// `aigit <args>`，要成功。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        let r = self.run(dir, args, None);
        assert_eq!(r.code, 0, "aigit {args:?}: {} {}", r.out, r.err);
        r.json
    }

    /// `aigit bigfile <args>`，在仓库顶层。
    pub fn bigfile(&self, args: &[&str]) -> Out {
        let mut full = vec!["bigfile"];
        full.extend_from_slice(args);
        self.run(&self.repo(), &full, None)
    }

    pub fn status(&self) -> Value {
        self.deliver();
        let r = self.bigfile(&["status", "--json"]);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
        r.json
    }

    pub fn config(&self, key: &str, value: &str) {
        self.git(&self.repo(), &["config", "--add", key, value]);
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.aigit(&self.repo(), &["--json", "connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// 写文件、记一个版本，等事件都送到。
    pub fn publish(&self, dir: &Path, file: &str, content: &str) {
        self.write(dir, file, content);
        self.aigit(dir, &["--json", "publish"]);
        self.deliver();
    }

    /// 落地这个目录现在的内容，等事件都送到。
    pub fn land(&self, dir: &Path) {
        let r = self.aigit(dir, &["--json", "land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.deliver();
    }

    /// 把欠着 `aigit-bigfile` 的事件都送完。
    pub fn deliver(&self) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            self.aigit(&self.repo(), &["--json", "plugin", "run"]);
            let ls = self.aigit(&self.repo(), &["--json", "plugin", "ls"]);
            let row = ls["plugins"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == "bigfile")
                .cloned()
                .unwrap();
            assert!(row["failed"].is_null(), "bigfile 没接住：{row}");
            if row["behind"] == 0 {
                return;
            }
            assert!(Instant::now() < until, "事件送不完：{row}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 直接叫 `aigit-bigfile on-event`，标准输入是这些事件，和 aigit 叫它时一样。
    pub fn on_event(&self, events: &[Value]) {
        let input: String = events.iter().map(|e| format!("{e}\n")).collect();
        let mut c = self.command(Path::new(BIGFILE), &self.repo().join(".git"));
        c.arg("on-event")
            .env("AIGIT_EXE", aigit_bin())
            .env("AIGIT_DIR", self.repo().join(".git").join("aigit"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "on-event: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// 装上假的 `aigit-agent`。
    pub fn mock_agent(&self) {
        let path = self.root.join("bin").join("aigit-agent");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" >> '{}'\n{{ for a in \"$@\"; do printf '%s\\037' \"$a\"; done; printf '\\036\\n'; }} >> '{}'\necho '{{\"ok\":true}}'\n",
            self.root.join("agent.cwd").display(),
            self.root.join("agent.log").display()
        );
        fs::write(&path, script).unwrap();
        Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    }

    /// 假的 `aigit-agent` 每次被调用时的工作目录。
    pub fn agent_cwds(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("agent.cwd"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// 假的 `aigit-agent` 收到的每次调用，参数按顺序。
    pub fn agent_calls(&self) -> Vec<Vec<String>> {
        let log = fs::read_to_string(self.root.join("agent.log")).unwrap_or_default();
        log.split("\u{1e}\n")
            .filter(|c| !c.is_empty())
            .map(|c| {
                c.split('\u{1f}')
                    .filter(|a| !a.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }

    /// 某个键上的 `tell` 调用。
    pub fn tells(&self, key: &str) -> Vec<Vec<String>> {
        self.agent_calls()
            .into_iter()
            .filter(|c| c.iter().any(|a| a == key))
            .collect()
    }
}

/// `n` 行的文件内容。
pub fn lines(prefix: &str, n: usize) -> String {
    (0..n).map(|i| format!("{prefix} {i}\n")).collect()
}

/// 一次 `tell` 调用里 `--text` 后面的话；`--clear` 是 `None`。
pub fn text_of(call: &[String]) -> Option<&str> {
    let i = call.iter().position(|a| a == "--text")?;
    call.get(i + 1).map(String::as_str)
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

impl Drop for Lab {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let data = self.repo().join(".git").join("aigit");
        let free = |p: PathBuf| fs::File::open(p).map_or(true, |f| f.try_lock().is_ok());
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            let locks = [
                "runner.lock",
                "queue.lock",
                "spread.lock",
                "event.lock",
                "branch.lock",
            ];
            if locks.iter().all(|l| free(data.join(l))) && free(data.join("bigfile/state.lock")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
