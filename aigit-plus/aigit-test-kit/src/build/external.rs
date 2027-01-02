//! 按 `release/plugins/*.json` 清单识别并按需构建非 Rust（Go）插件。

use super::{mtime, newest_in_tree};
use crate::workspace_root;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// 清单里声明的入口实现语言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BinSource {
    Cargo,
    Go(String),
}

pub(super) fn manifest_bin_source(workspace_root: &Path, bin: &str) -> BinSource {
    let dir = workspace_root.join("release").join("plugins");
    let Ok(entries) = fs::read_dir(&dir) else {
        return BinSource::Cargo;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(src) = manifest["go"][bin].as_str() {
            return BinSource::Go(src.to_owned());
        }
    }
    BinSource::Cargo
}

fn replace_built_exe(tmp: &Path, exe: &Path) {
    if fs::rename(tmp, exe).is_ok() {
        return;
    }
    #[cfg(windows)]
    {
        let _ = fs::remove_file(exe);
        if fs::rename(tmp, exe).is_ok() {
            return;
        }
    }
    let _ = fs::remove_file(tmp);
    panic!("没能把编译产物 {} 放到 {}", tmp.display(), exe.display());
}

pub(super) fn go_build(dir: &Path, exe: &Path, bin: &str, go_dir: &str) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ws = workspace_root();
    fs::create_dir_all(dir).unwrap();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "{bin}.{}.{seq}.tmp{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ));
    let kit = "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo";
    let flags = format!(
        "-X {kit}.Version={} -X {kit}.Commit={} -X {kit}.Dirty={}",
        env!("CARGO_PKG_VERSION"),
        aigit_plugin_kit::version::COMMIT,
        u8::from(aigit_plugin_kit::version::DIRTY)
    );
    let mut command = if !cfg!(windows) && ws.join(".aigit/warm").is_file() {
        let mut command = Command::new("sh");
        command.args([".aigit/warm", "go"]);
        command
    } else {
        Command::new("go")
    };
    let status = command
        .current_dir(ws)
        .args(["build", "-ldflags", &flags, "-o"])
        .arg(&tmp)
        .arg(format!("./{go_dir}"))
        .status()
        .unwrap_or_else(|e| panic!("没能启动 go build ./{go_dir}：{e}"));
    if !status.success() {
        let _ = fs::remove_file(&tmp);
        panic!("go build ./{go_dir} 失败");
    }
    replace_built_exe(&tmp, exe);
}

pub(super) fn is_go_bin_fresh(exe: &Path, workspace_root: &Path, go_dir: &str) -> bool {
    let Ok(exe_mtime) = fs::metadata(exe).and_then(|m| m.modified()) else {
        return false;
    };
    let Some(mut newest) = mtime(&workspace_root.join("go.mod")) else {
        return false;
    };
    for input in [
        "Cargo.toml",
        "aigit-plus/aigit-test-kit/src/build/external.rs",
    ] {
        let Some(t) = mtime(&workspace_root.join(input)) else {
            return false;
        };
        newest = newest.max(t);
    }
    if let Some(t) = mtime(&workspace_root.join("go.sum")) {
        newest = newest.max(t);
    }
    // 同一插件的多个入口还会引用旁边的包，例如 hook 读 wire，scripts 读 script。
    let source = if go_dir.starts_with("aigit-plus/aigit-agent/") {
        "aigit-plus/aigit-agent"
    } else {
        go_dir
    };
    let mut inputs = vec![
        workspace_root.join(source),
        workspace_root.join("aigit-plus/aigit-go-kit"),
    ];
    if go_dir.starts_with("aigit-pro/") {
        inputs.push(workspace_root.join("aigit-pro/aigit-multi-kit"));
    }
    if go_dir == "aigit-plus/aigit-web" || go_dir == "aigit-pro/aigit-site" {
        inputs.push(workspace_root.join("aigit-plus/aigit-web-kit"));
    }
    if go_dir == "aigit-pro/aigit-site" {
        inputs.push(workspace_root.join("aigit-pro/aigit-max/aigit-max-kit"));
    }
    for dir in inputs {
        if let Ok(meta) = fs::metadata(&dir)
            && meta.is_dir()
        {
            let Some(t) = meta
                .modified()
                .ok()
                .and_then(|t| newest_in_tree(&dir, newest.max(t)))
            else {
                return false;
            };
            newest = newest.max(t);
        }
    }
    exe_mtime > newest
}
