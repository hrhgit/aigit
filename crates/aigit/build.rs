//! 编译期注入当前 git 提交号前 8 位与脏状态；没有 git（如从源码压缩包构建）时退回 `unknown`。

use std::path::{Path, PathBuf};
use std::process::Command;

const GIT_ENV_CLEAR: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AIGIT_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=AIGIT_BUILD_DIRTY");

    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    register_git_rerun(&manifest_dir);

    let env_commit = std::env::var("AIGIT_BUILD_COMMIT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_dirty = std::env::var("AIGIT_BUILD_DIRTY")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let (commit, dirty) = if let Some(c) = env_commit {
        let d = env_dirty
            .as_deref()
            .is_some_and(|v| matches!(v, "1" | "true" | "yes"));
        (truncate_commit(&c), d)
    } else {
        match git_commit(&manifest_dir) {
            Some(c) => {
                let d = match env_dirty.as_deref() {
                    Some(v) => matches!(v, "1" | "true" | "yes"),
                    None => git_dirty(&manifest_dir),
                };
                (c, d)
            }
            None => ("unknown".to_string(), false),
        }
    };

    println!("cargo:rustc-env=AIGIT_BUILD_COMMIT={commit}");
    println!(
        "cargo:rustc-env=AIGIT_BUILD_DIRTY={}",
        if dirty { "1" } else { "0" }
    );
    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=AIGIT_BUILD_TARGET={target}");
    }
}

fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    for key in GIT_ENV_CLEAR {
        cmd.env_remove(key);
    }
    cmd
}

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git_cmd(dir).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn resolve_git_path(base: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { base.join(p) }
}

fn register_git_rerun(dir: &Path) {
    let Some(git_dir_raw) = git_output(dir, &["rev-parse", "--git-dir"]) else {
        return;
    };
    let git_dir = resolve_git_path(dir, &git_dir_raw);
    let common_dir = git_output(dir, &["rev-parse", "--git-common-dir"])
        .map(|s| resolve_git_path(dir, &s))
        .unwrap_or_else(|| git_dir.clone());

    let head = git_dir.join("HEAD");
    if head.exists() {
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(content) = std::fs::read_to_string(&head)
            && let Some(r) = content.trim().strip_prefix("ref:")
        {
            let ref_path = common_dir.join(r.trim());
            if ref_path.exists() {
                println!("cargo:rerun-if-changed={}", ref_path.display());
            }
        }
    }
    let packed = common_dir.join("packed-refs");
    if packed.exists() {
        println!("cargo:rerun-if-changed={}", packed.display());
    }
    let index = git_dir.join("index");
    if index.exists() {
        println!("cargo:rerun-if-changed={}", index.display());
    }
}

fn git_commit(dir: &Path) -> Option<String> {
    let full = git_output(dir, &["rev-parse", "HEAD"])?;
    if full.is_empty() {
        return None;
    }
    Some(truncate_commit(&full))
}

fn git_dirty(dir: &Path) -> bool {
    git_output(dir, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.is_empty())
}

fn truncate_commit(raw: &str) -> String {
    if raw == "unknown" {
        return "unknown".to_string();
    }
    raw.chars().take(8).collect()
}
