//! 按 `release/plugins/*.json` 清单识别并按需构建非 Rust（TypeScript / Go）插件。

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
    Ts(String),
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
        if let Some(src) = manifest["ts"][bin].as_str() {
            return BinSource::Ts(src.to_owned());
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

fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 8);
    if raw.starts_with('/') {
        encoded.push_str("file://");
    } else {
        encoded.push_str("file:///");
    }
    for byte in raw.as_bytes() {
        match byte {
            b'%' => encoded.push_str("%25"),
            b' ' => encoded.push_str("%20"),
            b'#' => encoded.push_str("%23"),
            b'?' => encoded.push_str("%3F"),
            _ => encoded.push(*byte as char),
        }
    }
    encoded
}

pub(super) fn ts_build(dir: &Path, exe: &Path, bin: &str, ts_dir: &str) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ws = workspace_root();
    fs::create_dir_all(dir).unwrap();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "{bin}.{}.{seq}.tmp{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ));
    let entry_dir = tempfile::tempdir().expect("ts entry tempdir");
    let entry = entry_dir.path().join(format!("{bin}.entry.ts"));
    let main_path = fs::canonicalize(ws.join(ts_dir).join("src").join("main.ts"))
        .unwrap_or_else(|_| ws.join(ts_dir).join("src").join("main.ts"));
    let main_url = serde_json::to_string(&path_to_file_url(&main_path)).unwrap();
    let meta = serde_json::json!({
        "name": bin,
        "version": env!("CARGO_PKG_VERSION"),
        "commit": "unknown",
        "dirty": false,
    });
    fs::write(
        &entry,
        format!(
            "import {{ setBuildInfo }} from \"@aigit/web-kit/kit/version.ts\";\n\
             import {{ runMain }} from {main_url};\n\
             setBuildInfo({meta});\n\
             await runMain();\n"
        ),
    )
    .unwrap();
    let status = Command::new("deno")
        .current_dir(ws)
        .args(["compile", "--config"])
        .arg(ws.join("deno.json"))
        .args(["--allow-all", "--no-prompt", "--output"])
        .arg(&tmp)
        .arg(&entry)
        .status()
        .unwrap_or_else(|e| panic!("没能启动 deno compile {ts_dir}：{e}"));
    if !status.success() {
        let _ = fs::remove_file(&tmp);
        panic!("deno compile {ts_dir} 失败");
    }
    replace_built_exe(&tmp, exe);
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
    let kit = "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit";
    let flags = format!(
        "-X {kit}.Version={} -X {kit}.Commit={} -X {kit}.Dirty={}",
        env!("CARGO_PKG_VERSION"),
        aigit_plugin_kit::version::COMMIT,
        u8::from(aigit_plugin_kit::version::DIRTY)
    );
    let status = Command::new("go")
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

pub(super) fn is_ts_bin_fresh(exe: &Path, workspace_root: &Path, ts_dir: &str) -> bool {
    let Ok(exe_mtime) = fs::metadata(exe).and_then(|m| m.modified()) else {
        return false;
    };
    let Some(mut newest) = mtime(&workspace_root.join("deno.json")) else {
        return false;
    };
    for file in [
        workspace_root.join(".deno-version"),
        workspace_root.join("Cargo.toml"),
    ] {
        if let Some(t) = mtime(&file) {
            newest = newest.max(t);
        }
    }
    for dir in [
        workspace_root.join(ts_dir).join("src"),
        workspace_root.join("aigit-plus/aigit-web-kit/ts"),
        workspace_root.join("aigit-plus/aigit-web-kit/page"),
    ] {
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
    let mut inputs = vec![
        workspace_root.join(go_dir),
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
