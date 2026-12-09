//! aigit-readfs 测试共用：临时目录、跑命令、看能不能挂。
#![allow(dead_code)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

/// 用完删掉的临时目录。
pub struct Scratch {
    pub root: PathBuf,
}

impl Scratch {
    pub fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "aigit-readfs-test-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, text: &str) {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 这台机器能不能挂；不能时打印原因，测试就此跳过（不算失败）。
pub fn fuse_or_skip(test: &str) -> bool {
    match aigit_readfs::check() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("跳过 {test}：{}", e.message);
            false
        }
    }
}

pub fn readfs() -> Command {
    Command::new(env!("CARGO_BIN_EXE_aigit-readfs"))
}

/// `aigit-readfs run --dir <dir> --out <out> -- <args>`，返回退出码和 JSON。
pub fn run_in(dir: &Path, args: &[&str]) -> (i32, Value, Output) {
    let out = dir.with_extension("json");
    let output = readfs()
        .arg("run")
        .arg("--dir")
        .arg(dir)
        .arg("--out")
        .arg(&out)
        .arg("--")
        .args(args)
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), json, output)
}

/// JSON 里某一组的路径。
pub fn set(json: &Value, kind: &str) -> Vec<String> {
    json[kind]
        .as_array()
        .unwrap_or_else(|| panic!("没有 {kind}：{json}"))
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// `AIGIT_TEST_LONG` 设了：跑重度的（见 `docs/core/testing.md`）。
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG")
        .is_ok_and(|v| !v.is_empty() && !matches!(v.as_str(), "0" | "false" | "no"))
}

/// `/proc/self/mountinfo` 里挂在 `root`（含子目录）下的所有挂载点。
pub fn mounts_under(root: &Path) -> Vec<PathBuf> {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    info.lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|f| PathBuf::from(f.replace("\\040", " ")))
        .filter(|p| p.starts_with(&canon))
        .collect()
}

/// `/proc/self/mountinfo` 里有没有这个挂载点。
pub fn mounted(mountpoint: &Path) -> bool {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let want = mountpoint.to_string_lossy().replace(' ', "\\040");
    info.lines()
        .any(|l| l.split(' ').nth(4) == Some(want.as_str()))
}

/// 隔离 git 全局/系统配置并把 `AIGIT_EXE` 指到本工作区编出的 `aigit`。
pub fn git_env<'a>(lab: &Scratch, cmd: &'a mut Command) -> &'a mut Command {
    let config = lab.path("gitconfig");
    if !config.exists() {
        lab.write(
            "gitconfig",
            "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n",
        );
    }
    let aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    cmd.env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", aigit)
        .env_remove("GIT_DIR")
        .env_remove("AIGIT_DIR")
}

pub fn git(lab: &Scratch, dir: &Path, args: &[&str]) -> String {
    let out = git_env(lab, Command::new("git").current_dir(dir).args(args))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn parse_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "not json (code={:?}): stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

pub fn aigit(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    let bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let mut cmd = Command::new(bin);
    let out = git_env(lab, cmd.current_dir(dir).arg("--json").args(args))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit {args:?}: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&out)
}
