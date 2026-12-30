//! 在临时仓库里用真的 `aigit` 和 `aigit-mergedriver` 跑场景。
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{RunOut as Out, TestRepo, expensive};
use serde_json::Value;
use std::ops::Deref;
use std::path::{Path, PathBuf};

pub fn mergedriver_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-mergedriver")
}

/// 和 `aigit-mergedriver` 同一个构建目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(mergedriver_bin())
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
    /// 一个 `aigit init` 过的仓库，PATH 上有 `aigit-mergedriver`，还没装上。
    /// 主干上有 `file`，内容是 `content`。
    pub fn new(name: &str, file: &str, content: &str) -> Self {
        let inner = TestRepo::new("aigit-mergedriver-it", name, mergedriver_bin());
        inner.link_bin(mergedriver_bin(), "aigit-mergedriver");
        let lab = Self { inner };
        let repo = lab.repo();
        lab.write(&repo, file, content);
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    pub fn bin(&self) -> PathBuf {
        self.inner.bin_dir.clone()
    }

    pub fn run(&self, dir: &Path, args: &[&str]) -> Out {
        self.inner.aigit_plain(dir, args, &[], None)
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

    /// 落地这个目录现在的内容，等后台 runner 结束，要落成。
    pub fn land(&self, dir: &Path) -> Value {
        let r = self.aigit(dir, &["--json", "land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.settle();
        r
    }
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
