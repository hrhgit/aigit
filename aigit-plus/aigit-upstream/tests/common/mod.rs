//! 测试场地：一台机器上用几个仓库扮服务器（裸仓库加 aigit）和几台机器（各自
//! 一个克隆、一个本机中心、一个工作目录）。程序都是刚编出来的 `aigit` 和
//! `aigit-upstream`，另有一个数次数的小插件 `aigit-count`。
#![allow(dead_code, unused_imports)]

pub use aigit_plugin_kit::testing::{
    MAIN_REF as MAIN, RunOut, TestRepo, WAIT_LIMIT, expensive, link_bin, test_path,
    wait_center_idle, wait_for, wait_for_ok, wait_until, wait_until_ok, write_exec,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const UPSTREAM: &str = env!("CARGO_BIN_EXE_aigit-upstream");
pub const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
/// 服务器的检查不放行时说的话。
pub const DENY_TEXT: &str = "服务器上的检查不放行：测试要它不放行";

/// 和 `aigit-upstream` 在同一个目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_plugin_kit::testing::aigit_bin(UPSTREAM)
}

/// 一台机器：克隆出来的仓库（检出 main）和一个工作目录。
#[derive(Clone)]
pub struct Mach {
    pub name: String,
    pub repo: PathBuf,
    pub wt: PathBuf,
}

pub struct World {
    _scratch: TestRepo,
    pub root: PathBuf,
    pub server: PathBuf,
    pub env: Vec<(String, String)>,
}

impl World {
    /// 服务器：一个裸仓库加 aigit，里面有 `f0.txt`…`f3.txt` 各十行。
    pub fn new(name: &str) -> Self {
        let scratch = TestRepo::scratch("aigit-up", name);
        let root = scratch.root.clone();
        let bin = scratch.bin_dir.clone();
        let aigit = aigit_bin();
        link_bin(&bin, aigit, "aigit");
        link_bin(&bin, Path::new(UPSTREAM), "aigit-upstream");
        let count = root.join("count.log");
        write_exec(
            bin.join("aigit-count"),
            &format!("#!/bin/sh\necho \"$1 $(pwd)\" >> '{}'\n", count.display()),
        );
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n[aigit]\n\thookTimeout = 120\n";
        fs::write(&scratch.gitconfig, config).unwrap();
        let env = vec![
            ("HOME".into(), root.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".into(),
                root.join(".config").to_string_lossy().into_owned(),
            ),
            (
                "GIT_CONFIG_GLOBAL".into(),
                scratch.gitconfig.to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "PATH".into(),
                test_path([bin]).to_string_lossy().into_owned(),
            ),
            ("AIGIT_EXE".into(), aigit.to_string_lossy().into_owned()),
            ("AIGIT_NO_RUNNER".into(), "1".into()),
            ("AIGIT_UPSTREAM_NO_DAEMON".into(), "1".into()),
        ];
        let server = root.join("server.git");
        let w = Self {
            _scratch: scratch,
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
            hooks.join("pre-land"),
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

    /// 供进程内 `Machine`/`Server` 复用的隔离 `Runner`（指向本次编出的 `aigit` 并带齐测试环境变量）。
    pub fn runner(&self, dir: &Path) -> aigit_upstream::run::Runner {
        let mut run = aigit_upstream::run::Runner::new(dir);
        run.exe = Some(aigit_bin().into());
        run.envs = self.env.clone();
        run
    }

    /// 进程内打开一台客户端机器的 `Machine`，确保不会逃逸到宿主机 `PATH`/git 配置或私起后台守护。
    pub fn open_machine(&self, m: &Mach) -> aigit_upstream::machine::Machine {
        let git = aigit_plugin_kit::git::Git::discover(&m.repo, false).unwrap();
        let mut mach = aigit_upstream::machine::Machine::from_git(git).unwrap();
        mach.run = self.runner(&mach.git.common_dir);
        mach
    }

    /// 进程内打开本测试场的裸仓 `Server`，绑定隔离 `Runner`。
    pub fn open_server(&self) -> aigit_upstream::server::Server {
        aigit_upstream::server::Server::open_with(&self.server, self.runner(&self.server)).unwrap()
    }

    /// 在测试场已设好的隔离 `PATH` 前面拼上 `extra`（保留本工作区编出的 `aigit`/`aigit-upstream`）。
    pub fn path_with(&self, extra: &Path) -> std::ffi::OsString {
        let base = self
            .env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        std::env::join_paths(
            std::iter::once(extra.to_path_buf()).chain(std::env::split_paths(base)),
        )
        .unwrap()
    }

    pub fn cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir);
        aigit_plugin_kit::aigit::clear_detached_env(&mut c);
        c.env_remove("AIGIT_EXE");
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self
            .cmd(aigit_plugin_kit::platform::git_program(), dir)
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
            aigit_plugin_kit::testing::write_stdin(child.stdin.take().unwrap(), text.as_bytes());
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
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        wait_center_idle(&self.server.join("aigit"), &[], Duration::from_secs(5));
    }
}
