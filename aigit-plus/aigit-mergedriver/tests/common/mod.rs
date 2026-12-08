//! 在临时仓库里用真的 `aigit` 和 `aigit-mergedriver` 跑场景。
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const DRIVER: &str = env!("CARGO_BIN_EXE_aigit-mergedriver");
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-mergedriver` 同一个构建目录里的 `aigit`；单独跑这个包的测试时先编出来。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(DRIVER).parent().expect("bin dir");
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
    /// 一个 `aigit init` 过的仓库，PATH 上有 `aigit-mergedriver`，还没装上。
    /// 主干上有 `file`，内容是 `content`。
    pub fn new(name: &str, file: &str, content: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "aigit-mergedriver-it-{}-{n}-{name}",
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
            .join(format!("aigit-mergedriver{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(DRIVER, &dst).is_err() {
            fs::copy(DRIVER, &dst).unwrap();
        }
        let lab = Self { root };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(&repo, file, content);
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit(&repo, &["--json", "init"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    fn command(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        // 外面 PATH 上的 aigit 和插件不带进来。
        let mut path = vec![self.bin()];
        path.extend(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).filter(|d| {
                !d.join("aigit-agent").exists()
                    && !d.join("aigit").exists()
                    && !d.join("aigit-mergedriver").exists()
            }),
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

    /// `git <args>`，要成功。
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let r = self.git_try(dir, args);
        assert_eq!(r.code, 0, "git {args:?}: {} {}", r.out, r.err);
        r.out.trim_end().to_string()
    }

    pub fn git_try(&self, dir: &Path, args: &[&str]) -> Out {
        self.exec(Path::new("git"), dir, args)
    }

    fn exec(&self, program: &Path, dir: &Path, args: &[&str]) -> Out {
        let out = self
            .command(program, dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        Out {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
            out: stdout,
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn run(&self, dir: &Path, args: &[&str]) -> Out {
        self.exec(aigit_bin(), dir, args)
    }

    /// `aigit <args>`，要成功。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        let r = self.run(dir, args);
        assert_eq!(r.code, 0, "aigit {args:?}: {} {}", r.out, r.err);
        r.json
    }

    /// `aigit mergedriver <args>`，在仓库顶层。
    pub fn driver(&self, args: &[&str]) -> Out {
        let mut full = vec!["mergedriver"];
        full.extend_from_slice(args);
        self.run(&self.repo(), &full)
    }

    pub fn install(&self) {
        let r = self.driver(&["install", "--json"]);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
    }

    pub fn status(&self) -> Value {
        let r = self.driver(&["status", "--json"]);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
        r.json
    }

    pub fn config(&self, key: &str, value: &str) {
        self.git(&self.repo(), &["config", key, value]);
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

    pub fn read(&self, dir: &Path, file: &str) -> String {
        fs::read_to_string(dir.join(file)).unwrap()
    }

    /// 写文件、记一个版本。
    pub fn publish(&self, dir: &Path, file: &str, content: &str) {
        self.write(dir, file, content);
        self.aigit(dir, &["--json", "publish"]);
    }

    /// 这个目录现在和谁撞上了，撞在哪些文件（`aigit status --json` 的冲突）。
    pub fn conflicts(&self, dir: &Path) -> Vec<String> {
        let st = self.aigit(dir, &["--json", "status"]);
        let mut paths: Vec<String> = st["status"]["conflicts"]
            .as_array()
            .unwrap_or_else(|| panic!("没有 status.conflicts：{st}"))
            .iter()
            .flat_map(|c| c["paths"].as_array().cloned().unwrap_or_default())
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// 落地这个目录现在的内容，要落成。
    pub fn land(&self, dir: &Path) -> Value {
        let r = self.aigit(dir, &["--json", "land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        r
    }

    /// 主干上的文件。
    pub fn on_main(&self, file: &str) -> String {
        self.git(&self.repo(), &["show", &format!("refs/aigit/main:{file}")])
    }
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
            if locks.iter().all(|l| free(data.join(l))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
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
