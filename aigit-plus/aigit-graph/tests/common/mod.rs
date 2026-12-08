//! 用真实的 `aigit` 和 `aigit-graph` 在临时仓库里跑场景测试。
#![allow(dead_code)]

use aigit_graph::Repo;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const GRAPH_BIN: &str = env!("CARGO_BIN_EXE_aigit-graph");
pub const MAIN: &str = "refs/aigit/main";
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-graph` 在同一输出目录里的 `aigit`；单独跑本包测试时现编一个。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(GRAPH_BIN).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut args = vec!["build", "-p", "aigit", "--bin", "aigit"];
            if dir.file_name().is_some_and(|n| n == "release") {
                args.push("--release");
            }
            let ok = Command::new(cargo)
                .args(&args)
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
    /// 创建一个带 Rust、Python、TypeScript 和不支持语言文件的临时仓库，并 `aigit init`。
    pub fn new(name: &str) -> Self {
        let lab = Self::bare_repo(name);
        let repo = lab.repo();
        lab.write(
            &repo,
            "src/api.rs",
            "pub struct Config {\n    pub retries: usize,\n}\n\npub fn compute(a: i32) -> i32 {\n    a + 1\n}\n",
        );
        lab.write(
            &repo,
            "src/app.rs",
            "use crate::api::{Config, compute};\n\npub fn run(cfg: &Config) -> i32 {\n    // compute(999) in comment\n    let _ = \"compute in string\";\n    compute(cfg.retries as i32)\n}\n",
        );
        lab.write(
            &repo,
            "py/calc.py",
            "def calc(x: int) -> int:\n    return x * 2\n",
        );
        lab.write(
            &repo,
            "py/main.py",
            "from calc import calc\n\ndef entry() -> int:\n    return calc(21)\n",
        );
        lab.write(
            &repo,
            "web/fmt.ts",
            "export function formatLabel(v: string): string {\n    return v.trim();\n}\n",
        );
        lab.write(
            &repo,
            "web/app.tsx",
            "import { formatLabel } from \"./fmt\";\n\nexport function Card(text: string): string {\n    return formatLabel(text);\n}\n",
        );
        lab.write(&repo, "README.md", "# demo repo\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit(&repo, &["init"]);
        lab
    }

    /// 创建一个只跑了 `git init`、尚未提交的空临时仓库（供自定义测试或大规模压测用）。
    pub fn bare_repo(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-graph-it-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("gitconfig"),
            "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let dst = root
            .join("bin")
            .join(format!("aigit-graph{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(GRAPH_BIN, &dst).is_err() {
            fs::copy(GRAPH_BIN, &dst).unwrap();
        }
        let lab = Self { root };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    /// 在进程里建图用的仓库：数据目录明确给成这个临时仓库的，不受外面 `AIGIT_DIR` 影响。
    pub fn graph_repo(&self) -> Repo {
        Repo::open(&self.repo(), &self.repo().join(".git/aigit")).expect("open graph repo")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.repo().join(".git/aigit/graph")
    }

    pub fn cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        let mut path = vec![self.root.join("bin")];
        let keep = |dir: &Path| {
            !["aigit", "aigit-graph"].iter().any(|name| {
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

    /// 经 `aigit graph <args>` 调用外部插件命令（要求成功并返回 JSON）。
    pub fn graph_cli(&self, args: &[&str]) -> Value {
        let out = self.graph_cli_raw(&self.repo(), args);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "aigit graph {args:?}: stdout={text} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(text.trim()).expect("valid json from aigit graph")
    }

    /// 经 `aigit graph <args>` 调用，返回原始退出码和输出（用于测报错路径）。
    pub fn graph_cli_raw(&self, dir: &Path, args: &[&str]) -> Output {
        let mut full = vec!["graph"];
        full.extend_from_slice(args);
        self.cmd(aigit_bin(), dir).args(&full).output().unwrap()
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.aigit(&self.repo(), &["connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        self.write_bytes(dir, file, content.as_bytes());
    }

    pub fn write_bytes(&self, dir: &Path, file: &str, content: &[u8]) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// 发布工作目录当前版本，返回 `(change_id, version_commit)`。
    pub fn publish(&self, dir: &Path) -> (String, String) {
        self.aigit(dir, &["publish"]);
        let st = self.aigit(dir, &["status"]);
        let change = st["status"]["change"]["id"].as_str().unwrap().to_string();
        let show = self.aigit(&self.repo(), &["show", &change]);
        let ver = show["version"]["commit"].as_str().unwrap().to_string();
        (change, ver)
    }

    /// 在工作目录落地，返回落地后的主干提交号。
    pub fn land(&self, dir: &Path) -> String {
        let r = self.aigit(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.git(&self.repo(), &["rev-parse", MAIN])
    }

    /// 递归列出缓存目录下所有文件。
    pub fn cache_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        collect_files(&self.cache_dir(), &mut out);
        out.sort();
        out
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, out);
        } else {
            out.push(p);
        }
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

/// 是否开启全量/重度测试（`AIGIT_TEST_LONG=1`）。
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG").is_ok_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        !v.is_empty() && v != "0" && v != "false" && v != "no"
    })
}
