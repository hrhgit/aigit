//! 测试场地：一台机器上用几个仓库扮服务器（裸仓库加 aigit）和几台机器（各自
//! 一个克隆、一个本机中心、一个工作目录）。程序都是刚编出来的 `aigit` 和
//! `aigit-upstream`，另有一个数次数的小插件 `aigit-count`。
#![allow(dead_code)]

mod path;
pub use path::test_path;

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const UPSTREAM: &str = env!("CARGO_BIN_EXE_aigit-upstream");
pub const MAIN: &str = "refs/aigit/main";
pub const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
/// 服务器的检查不放行时说的话。
pub const DENY_TEXT: &str = "服务器上的检查不放行：测试要它不放行";
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-upstream` 在同一个目录里的 `aigit`；没有就先编一个。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(UPSTREAM).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .args(["build", "-p", "aigit", "--bin", "aigit"])
                .status()
                .expect("cargo build -p aigit --bin aigit");
            assert!(status.success(), "cargo build --bin aigit failed");
        }
        exe
    })
}

/// `AIGIT_TEST_LONG` 设了：跑重度的。
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG")
        .is_ok_and(|v| !v.is_empty() && !matches!(v.as_str(), "0" | "false" | "no"))
}

pub struct RunOut {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub json: Value,
}

/// 一台机器：克隆出来的仓库（检出 main）和一个工作目录。
#[derive(Clone)]
pub struct Mach {
    pub name: String,
    pub repo: PathBuf,
    pub wt: PathBuf,
}

pub struct World {
    pub root: PathBuf,
    pub server: PathBuf,
    pub env: Vec<(String, String)>,
}

fn link_into(bin: &Path, from: &Path, name: &str) {
    let dst = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(from, &dst).is_err() {
        fs::copy(from, &dst).unwrap();
    }
}

pub fn write_exec(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

impl World {
    /// 服务器：一个裸仓库加 aigit，里面有 `f0.txt`…`f3.txt` 各十行。
    pub fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("aigit-up-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        link_into(&bin, aigit_bin(), "aigit");
        link_into(&bin, Path::new(UPSTREAM), "aigit-upstream");
        let count = root.join("count.log");
        write_exec(
            &bin.join("aigit-count"),
            &format!("#!/bin/sh\necho \"$1 $(pwd)\" >> '{}'\n", count.display()),
        );
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n[aigit]\n\thookTimeout = 120\n";
        fs::write(root.join("gitconfig"), config).unwrap();
        let env = vec![
            ("HOME".into(), root.to_string_lossy().into_owned()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                root.join("gitconfig").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "PATH".into(),
                test_path([bin.clone()]).to_string_lossy().into_owned(),
            ),
            ("AIGIT_NO_RUNNER".into(), "1".into()),
            ("AIGIT_UPSTREAM_NO_DAEMON".into(), "1".into()),
        ];
        let server = root.join("server.git");
        let w = Self {
            root: root.clone(),
            server: server.clone(),
            env,
        };
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        w.git(&src, &["init", "-q", "-b", "main"]);
        for i in 0..4 {
            fs::write(src.join(format!("f{i}.txt")), LINES).unwrap();
        }
        w.git(&src, &["add", "-A"]);
        w.git(&src, &["commit", "-q", "-m", "init"]);
        w.git(&root, &["clone", "-q", "--bare", "src", "server.git"]);
        w.ok(&server, &["init"]);
        // 服务器上的检查：有 `deny` 这个文件时不放行。
        let hooks = server.join("aigit").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let deny = root.join("deny");
        write_exec(
            &hooks.join("pre-land"),
            &format!(
                "#!/bin/sh\ncat >/dev/null\nif [ -f '{}' ]; then echo '{{\"decision\":\"deny\",\"reason\":\"{DENY_TEXT}\"}}'; fi\n",
                deny.display()
            ),
        );
        w
    }

    pub fn deny(&self, on: bool) {
        let path = self.root.join("deny");
        if on {
            fs::write(path, "").unwrap();
        } else {
            let _ = fs::remove_file(path);
        }
    }

    /// 一台机器：从服务器克隆，本机中心，装上 aigit-upstream，一个工作目录。
    pub fn machine(&self, name: &str) -> Mach {
        let repo = self.root.join(name);
        let url = self.server.to_string_lossy().into_owned();
        self.git(&self.root, &["clone", "-q", &url, name]);
        self.ok(&repo, &["init"]);
        self.git(&repo, &["config", "aigit-upstream.remote", "origin"]);
        self.git(&repo, &["config", "aigit.machineName", name]);
        self.git(&repo, &["config", "user.name", name]);
        let r = self.aigit(&repo, &["upstream", "install", "--json"]);
        assert_eq!(r.code, 0, "install: {} {}", r.out, r.err);
        let wt = self.root.join(format!("{name}-w1"));
        self.ok(&repo, &["connect", wt.to_str().unwrap()]);
        Mach {
            name: name.into(),
            repo,
            wt,
        }
    }

    pub fn cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir);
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
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .cmd(Path::new("git"), dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    pub fn aigit_in(&self, dir: &Path, args: &[&str], input: Option<&str>) -> RunOut {
        let mut c = self.cmd(aigit_bin(), dir);
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = c.spawn().unwrap();
        if let Some(text) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        RunOut {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
            out: stdout,
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn aigit(&self, dir: &Path, args: &[&str]) -> RunOut {
        self.aigit_in(dir, args, None)
    }

    /// `aigit --json <args>`，要成功。
    pub fn ok(&self, dir: &Path, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let r = self.aigit(dir, &full);
        assert_eq!(
            r.code,
            0,
            "aigit {args:?} in {}: {} {}",
            dir.display(),
            r.out,
            r.err
        );
        r.json
    }

    /// 前台同步一次（`aigit upstream --json`），要成功。
    pub fn sync(&self, m: &Mach) -> Value {
        let r = self.aigit(&m.repo, &["upstream", "--json"]);
        assert_eq!(
            r.code, 0,
            "aigit upstream on {}: {} {}",
            m.name, r.out, r.err
        );
        r.json
    }

    pub fn server_queue_run(&self) -> Value {
        self.ok(&self.server, &["queue", "run"])
    }

    pub fn local_queue_run(&self, m: &Mach) -> Value {
        self.ok(&m.repo, &["queue", "run"])
    }

    pub fn main_of(&self, dir: &Path) -> String {
        self.git(dir, &["rev-parse", MAIN])
    }

    /// 改工作目录里一个文件的第 `n` 行（从 1 数）并记一个版本。
    pub fn edit(&self, m: &Mach, file: &str, n: usize, text: &str) -> Value {
        let path = m.wt.join(file);
        let old = fs::read_to_string(&path).unwrap();
        let mut lines: Vec<&str> = old.lines().collect();
        lines[n - 1] = text;
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        self.ok(&m.wt, &["publish"])
    }

    pub fn change(&self, m: &Mach) -> String {
        let s = self.ok(&m.wt, &["status"]);
        s["status"]["change"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    pub fn count_log(&self) -> Vec<String> {
        let text = fs::read_to_string(self.root.join("count.log")).unwrap_or_default();
        text.lines().map(String::from).collect()
    }

    /// 服务器主干第一父提交线上每次落地的 `Aigit-Version`。
    pub fn server_landings(&self) -> Vec<String> {
        let log = self.git(
            &self.server,
            &[
                "log",
                "--first-parent",
                "--format=%(trailers:key=Aigit-Version,valueonly)%x00",
                MAIN,
            ],
        );
        log.split('\0')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }

    /// 本机队列里的请求（全部）。
    pub fn local_entries(&self, m: &Mach) -> Vec<Value> {
        let q = self.ok(&m.repo, &["queue", "ls", "--all"]);
        q["entries"].as_array().cloned().unwrap_or_default()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
