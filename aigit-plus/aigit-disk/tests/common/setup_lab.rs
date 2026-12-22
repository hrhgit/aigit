//! `aigit setup` + `aigit disk` 联动测试使用隔离的 `HOME`/`PATH`、真实的安装程序、底座和 Claude、Codex 适配器、
//! 假的 `claude`、`agy` 和可发现但项目操作不得调用的 `codex`，宿主插件包放在 `<root>/hosts/`。

use super::DISK;
use super::set_worktree_age;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, link_python3, write_exec};
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const HOST_BINS: [&str; 4] = ["claude", "codex", "agy", "dsh"];

/// 假 claude：项目级安装往 `.claude/settings.json` 里加自己的键（已有用户内容时保留），
/// 卸载只去掉自己的键、留下 `{"enabledPlugins":{}}`（和真宿主一样）。
pub const FAKE_CLAUDE: &str = r#"#!/bin/sh
set -eu
f=".claude/settings.json"
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f "$f" ] && grep -q '"aigit-agent@aigit":true' "$f"; then
    printf '[{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}]\n' "$PWD"
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "install" ]; then
  mkdir -p ".claude"
  if [ -f "$f" ] && [ "$(cat "$f")" != "{}" ]; then
    if ! grep -q '"aigit-agent@aigit":true' "$f"; then
      rest=$(cat "$f"); rest=${rest#\{}
      printf '{"enabledPlugins":{"aigit-agent@aigit":true},%s\n' "$rest" > "$f"
    fi
  else
    printf '{"enabledPlugins":{"aigit-agent@aigit":true}}\n' > "$f"
  fi
  printf '{"outcome":"ok"}\n'
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "uninstall" ]; then
  if [ -f "$f" ]; then
    sed 's/"aigit-agent@aigit":true//' "$f" > "$f.tmp" && mv "$f.tmp" "$f"
  fi
  printf '{"outcome":"ok"}\n'
  exit 0
fi
exit 1
"#;

/// 假 agy：没有全局安装（项目级由 `aigit setup` 自己复制插件包）。
pub const FAKE_AGY: &str = "#!/bin/sh\necho '[]'\n";

fn cached_bins() -> &'static [(&'static str, PathBuf)] {
    static BINS: OnceLock<Vec<(&str, PathBuf)>> = OnceLock::new();
    BINS.get_or_init(|| {
        [
            ("aigit-setup", "aigit-setup"),
            ("aigit-agent", "aigit-agent"),
            ("aigit-host-agy", "aigit-agent-agy"),
            ("aigit-host-claude", "aigit-agent-claude"),
            ("aigit-host-codex", "aigit-agent-codex"),
        ]
        .into_iter()
        .map(|(package, bin)| (bin, build_bin(Path::new(DISK), package, bin)))
        .collect()
    })
}

fn source_hosts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent")
        .join("hosts")
}

pub fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn isolated_path(own: &Path) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let suffix = std::env::consts::EXE_SUFFIX;
    let kept: Vec<PathBuf> = std::env::split_paths(&inherited)
        .filter(|dir| {
            let Ok(entries) = fs::read_dir(dir) else {
                return true;
            };
            !entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                let stem = match name.strip_suffix(suffix) {
                    Some(s) if !suffix.is_empty() => s,
                    _ => &name,
                };
                let is_aigit = stem == "aigit" || stem.starts_with("aigit-");
                (is_aigit || HOST_BINS.contains(&stem)) && e.path().is_file()
            })
        })
        .collect();
    std::env::join_paths(std::iter::once(own.to_path_buf()).chain(kept)).unwrap()
}

/// 建一个已 `aigit init`、带 `.gitignore`（`.env`、`target/`）、PATH 上有真实
/// `aigit`/`aigit-disk`/`aigit-setup`/`aigit-agent` 与假 `claude`/`codex`/`agy` 的临时仓库。
pub fn setup_lab(name: &str) -> TestRepo {
    let mut repo = TestRepo::new("aigit-disk-setup-it", name, DISK);
    repo.set_env("AIGIT_PLATFORM_NO_ADMIN_PROMPT", "1");
    repo.link_bin(&repo.aigit, "aigit");
    repo.link_bin(DISK, "aigit-disk");
    for (name, path) in cached_bins() {
        repo.link_bin(path, name);
    }
    let _ = link_python3(&repo.bin_dir);
    let path_env = isolated_path(&repo.bin_dir);
    repo.set_env("PATH", path_env.to_string_lossy().into_owned());
    repo.set_env(
        "CLAUDE_CONFIG_DIR",
        repo.root
            .join(".claude-home")
            .to_string_lossy()
            .into_owned(),
    );
    repo.set_env(
        "CODEX_HOME",
        repo.root
            .canonicalize()
            .unwrap()
            .join(".codex")
            .display()
            .to_string(),
    );
    repo.set_env("DSH_HOME", repo.root.join(".dsh").display().to_string());
    for host in ["claude", "codex", "agy"] {
        copy_tree(
            &source_hosts_dir().join(host),
            &repo.root.join("hosts").join(host),
        );
    }
    write_exec(repo.bin_dir.join("claude"), FAKE_CLAUDE);
    write_exec(
        repo.bin_dir.join("codex"),
        "#!/bin/sh\necho \"$*\" >> \"$HOME/codex.calls\"\nexit 1\n",
    );
    write_exec(repo.bin_dir.join("agy"), FAKE_AGY);
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.write(&repo.repo, ".gitignore", ".env\ntarget/\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-qm", "init"]);
    repo.init_aigit();
    repo
}

/// 显式选择项目级宿主配置，覆盖安装、检查、预演和卸载。
pub fn setup_project(repo: &TestRepo, dir: &Path, args: &[&str]) -> RunOut {
    let mut full = Vec::with_capacity(args.len() + 2);
    full.extend(["setup", "--project"]);
    full.extend_from_slice(args);
    repo.aigit_raw(dir, &full, &[], None)
}

/// 运行 `aigit setup --project --only agent`，断言成功。
pub fn run_setup(repo: &TestRepo) -> RunOut {
    let out = setup_project(repo, &repo.repo, &["--only", "agent"]);
    assert_eq!(out.code, 0, "aigit setup failed: {} {}", out.out, out.err);
    assert!(
        !repo.root.join("codex.calls").exists(),
        "项目 setup 调用了 Codex CLI"
    );
    assert!(
        !repo.root.join(".codex").exists(),
        "项目 setup 写入了 CODEX_HOME"
    );
    out
}

pub fn prune_expire(candidates: &[&Path]) -> &'static str {
    if platform::complete_process_table().is_ok() {
        "now"
    } else {
        for wt in candidates {
            if wt.is_dir() {
                set_worktree_age(wt, 7_200);
            }
        }
        "1h"
    }
}

/// 运行 `aigit disk prune`，只将显式候选目录视为已过期。
pub fn prune(repo: &TestRepo, candidates: &[&Path], dry_run: bool) -> RunOut {
    let expire = prune_expire(candidates);
    let mut args = vec!["disk", "prune", "--expire", expire, "--json"];
    if dry_run {
        args.push("-n");
    }
    let out = repo.aigit_plain(&repo.repo, &args, &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    out
}

pub fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}
