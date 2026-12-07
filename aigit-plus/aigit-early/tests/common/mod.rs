//! 用真的 `aigit` 和 `aigit-early` 在临时仓库里跑场景。
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const EARLY: &str = env!("CARGO_BIN_EXE_aigit-early");
pub const MAIN: &str = "refs/aigit/main";
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-early` 在同一个目录里的 `aigit`；单独跑这个包的测试时现编一个。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(EARLY).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let ok = Command::new(cargo)
                .args(["build", "--bin", "aigit"])
                .status()
                .expect("cargo build --bin aigit");
            assert!(ok.success(), "cargo build --bin aigit failed");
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
            "aigit-early-it-{}-{n}-{name}",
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
            .join(format!("aigit-early{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(EARLY, &dst).is_err() {
            fs::copy(EARLY, &dst).unwrap();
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
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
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
        let out = self
            .cmd(aigit_bin(), dir)
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "aigit {args:?}: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).unwrap_or(Value::Null)
    }

    /// `aigit early <args> --json`，经 aigit 转给插件。
    pub fn early(&self, args: &[&str]) -> Value {
        let mut full = vec!["early"];
        full.extend_from_slice(args);
        let v = self.aigit(&self.repo(), &full);
        assert_eq!(v["ok"], true, "{v}");
        v
    }

    pub fn check(&self) -> Value {
        self.early(&["check"])
    }

    pub fn status(&self) -> Value {
        self.early(&["status"])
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

    pub fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < until, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// 假的 `aigit-agent`：把每次的参数记一行到 `<root>/agent.log`。
    pub fn install_mock_agent(&self) {
        let log = self.root.join("agent.log");
        let path = self.root.join("bin").join("aigit-agent");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        let _ = Command::new("chmod").arg("+x").arg(&path).status();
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
        // 后台送事件的程序可能还在跑，稍等再删。
        let lock = self.repo().join(".git/aigit/event.lock");
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            let free = fs::File::open(&lock).map_or(true, |f| f.try_lock().is_ok());
            if free {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
