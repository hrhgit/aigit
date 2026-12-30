//! 用真实的 `aigit` 和 `aigit-graph` 在临时仓库里跑场景测试。
#![allow(dead_code, unused_imports)]

use aigit_graph::Repo;
pub use aigit_test_kit::{MAIN_REF as MAIN, TestRepo, expensive};
use serde_json::Value;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub fn graph_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-graph")
}

/// 和 `aigit-graph` 在同一输出目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(graph_bin())
}

pub struct Lab {
    inner: TestRepo,
}

impl Deref for Lab {
    type Target = TestRepo;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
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
        lab.init_aigit();
        lab
    }

    /// 创建一个只跑了 `git init`、尚未提交的空临时仓库（供自定义测试或大规模压测用）。
    pub fn bare_repo(name: &str) -> Self {
        let inner = TestRepo::new("aigit-graph-it", name, graph_bin());
        inner.link_bin(graph_bin(), "aigit-graph");
        Self { inner }
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    /// 在进程里建图用的仓库：数据目录明确给成这个临时仓库的，不受外面 `AIGIT_DIR` 影响。
    pub fn graph_repo(&self) -> Repo {
        Repo::open(&self.repo(), &self.data_dir()).expect("open graph repo")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir().join("graph")
    }

    pub fn cmd(&self, program: &Path, dir: &Path) -> Command {
        self.inner.command(program, dir)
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

    /// 发布工作目录当前版本，返回 `(change_id, version_commit)`。
    pub fn publish(&self, dir: &Path) -> (String, String) {
        self.aigit(dir, &["publish"]);
        let st = self.aigit(dir, &["status"]);
        let change = st["status"]["change"]["id"].as_str().unwrap().to_string();
        let show = self.aigit(&self.repo(), &["show", &change]);
        let ver = show["version"]["commit"].as_str().unwrap().to_string();
        (change, ver)
    }

    /// 在工作目录落地，等后台 runner 结束，返回落地后的主干提交号。
    pub fn land(&self, dir: &Path) -> String {
        let r = self.aigit(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.settle();
        self.main_commit()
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
        } else if p.file_name().and_then(|n| n.to_str()) != Some(".gc-stamp") {
            out.push(p);
        }
    }
}
