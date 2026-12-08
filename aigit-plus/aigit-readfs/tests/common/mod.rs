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

/// `/proc/self/mountinfo` 里有没有这个挂载点。
pub fn mounted(mountpoint: &Path) -> bool {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let want = mountpoint.to_string_lossy().replace(' ', "\\040");
    info.lines()
        .any(|l| l.split(' ').nth(4) == Some(want.as_str()))
}
